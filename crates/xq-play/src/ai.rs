//! AI 回合调度：后台线程思考、代际取消与对局联动。
//!
//! 设计要点：
//! - 搜索在独立线程中进行，调用方通过非阻塞的 [`AiWorker::poll`] 取结果，不会被计算阻塞。
//! - 每次 [`AiWorker::start`] / [`AiWorker::cancel`] 都会推进 `generation`。结果携带派发时的
//!   `generation`，与当前值不一致的事件会被丢弃，因此取消、悔棋、重开都不会让旧结果串入新局。
//! - 线程在发送端全部断开后退出；`AiWorker` 的 Drop 只关闭通道，不 join，避免阻塞调用方。
//! - AI 落子前会检查该手是否会让当前走子方在第三次重复时立即被判负（长将/长捉等）：
//!   存在既不犯规也不自毁的替代着法时改走替代；没有替代时仍照常落子，由裁判规则判负，
//!   不掩盖终局。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::Duration;

use xq_ai::{
    ChessAiEngine, Difficulty, Engine, EngineProfile, LadderConfig, SearchLimits, StrengthLevel,
};
use xq_core::{Color, Move, Position, Status};
use xq_session::{GameRecord, GameSession, SessionError};

/// 同一回合内允许的连续搜索失败次数；避免引擎持续报错时无界重试。
const MAX_CONSECUTIVE_FAILURES: u32 = 3;

/// 引擎空闲时健康检查的间隔；界面据此在约一秒内反映进程退出。
const ENGINE_HEALTH_INTERVAL: Duration = Duration::from_millis(500);

/// 一次后台搜索任务。
struct Job {
    /// 派发时的代际编号。
    generation: u64,
    /// 待搜索的局面。
    position: Position,
    /// 搜索限制。
    limits: SearchLimits,
}

/// 后台线程回传的搜索结果。
struct SearchResult {
    /// 任务派发时的代际编号。
    generation: u64,
    /// 成功返回着法，失败返回可读原因。
    outcome: Result<Move, String>,
}

/// AI 回合事件。
#[derive(Clone, Debug, PartialEq)]
pub enum AiEvent {
    /// 引擎给出的一步着法。
    Moved(Move),
    /// 本回合失败（引擎报错，或返回的着法无法落地）。
    Failed(String),
}

/// 后台思考的工作线程封装。
pub struct AiWorker {
    job_tx: Sender<Job>,
    result_rx: Receiver<SearchResult>,
    /// 当前代际；用于丢弃过期的搜索结果。
    generation: u64,
    /// 是否仍有本代搜索在途。
    thinking: bool,
    /// 棋力档位，决定搜索限制。
    strength: StrengthLevel,
    /// 本 Worker 实际使用的搜索限制；可被 [`LadderConfig::limits`] 覆盖。
    limits: SearchLimits,
    /// 引擎是否可用（专业引擎未连接时为 `false`）。
    engine_available: bool,
    /// 引擎进程当前是否存活；由工作线程周期性刷新，供界面实时显示连接状态。
    alive: Arc<AtomicBool>,
}

impl AiWorker {
    /// 使用默认 `chessai` 引擎创建 Worker（旧难度接口）。
    #[must_use]
    pub fn new(difficulty: Difficulty) -> Self {
        Self::new_strength(difficulty.strength())
    }

    /// 使用优先引擎创建 Worker（旧难度接口）。
    ///
    /// 通过 [`xq_ai::create_engine(true)`] 选择引擎：Pikafish 可用时使用 Pikafish；
    /// 不可用时返回不可用引擎与可读原因，绝不回退到内置弱引擎。
    #[must_use]
    pub fn new_preferred(difficulty: Difficulty) -> (Self, Option<String>) {
        Self::new_preferred_strength(difficulty.strength())
    }

    /// 使用注入的引擎创建 Worker（旧难度接口），便于测试替换为假引擎。
    #[must_use]
    pub fn with_engine(engine: Box<dyn Engine>, difficulty: Difficulty) -> Self {
        Self::with_engine_strength(engine, difficulty.strength())
    }

    /// 使用默认 `chessai` 引擎创建 Worker。
    #[must_use]
    pub fn new_strength(level: StrengthLevel) -> Self {
        Self::with_engine_strength(Box::new(ChessAiEngine::new()), level)
    }

    /// 按棋力阶梯选择引擎创建 Worker。
    ///
    /// 使用 [`xq_ai::create_ladder_engine_with`]：所有档位统一连接专业引擎，
    /// 只通过 Skill 与搜索预算区分强度；不可用时返回不可用引擎与可读原因。
    #[must_use]
    pub fn new_preferred_strength(level: StrengthLevel) -> (Self, Option<String>) {
        let (engine, reason) =
            xq_ai::create_ladder_engine_with(LadderConfig::new(EngineProfile::for_level(level)));
        (Self::with_engine_strength(engine, level), reason)
    }

    /// 按完整 [`LadderConfig`] 创建 Worker，使自定义搜索上限真正作用到对局。
    ///
    /// 先取配置中的生效限制与档位，再创建引擎；这样 [`LadderConfig::with_limits`]
    /// 的覆盖值（例如 L8 的深度/时间）不会在实际对局路径中被丢弃。
    #[must_use]
    pub fn new_preferred_config(config: LadderConfig) -> (Self, Option<String>) {
        let limits = config.limits();
        let level = config.profile.level;
        let (engine, reason) = xq_ai::create_ladder_engine_with(config);
        (
            Self::with_engine_strength_limits(engine, level, limits),
            reason,
        )
    }

    /// 使用注入的引擎与棋力档位创建 Worker，便于测试替换为假引擎。
    #[must_use]
    pub fn with_engine_strength(engine: Box<dyn Engine>, level: StrengthLevel) -> Self {
        Self::with_engine_strength_limits(engine, level, level.limits())
    }

    /// 使用注入的引擎、棋力档位与显式搜索限制创建 Worker。
    ///
    /// `limits` 会作为每次搜索的实际上限，用于让 [`LadderConfig::limits`] 的覆盖值
    /// 在对局路径中生效。
    #[must_use]
    pub fn with_engine_strength_limits(
        mut engine: Box<dyn Engine>,
        level: StrengthLevel,
        limits: SearchLimits,
    ) -> Self {
        let engine_available = engine.name() != "unavailable";
        // 创建时先量一次真实存活状态，避免不可用引擎在首次健康检查前被误报为已连接。
        let alive = Arc::new(AtomicBool::new(engine_available && engine.is_alive()));
        let alive_thread = Arc::clone(&alive);
        let (job_tx, job_rx) = mpsc::channel::<Job>();
        let (result_tx, result_rx) = mpsc::channel::<SearchResult>();

        // 工作线程持有引擎与两端通道；发送端全部断开后 `recv` 返回错误并退出循环。
        // 空闲时用带超时的接收，周期性查询引擎进程是否仍存活。
        let _worker = thread::spawn(move || {
            let mut engine = engine;
            loop {
                match job_rx.recv_timeout(ENGINE_HEALTH_INTERVAL) {
                    Ok(job) => {
                        let outcome = engine
                            .best_move(&job.position, job.limits)
                            .map_err(|err| err.to_string());
                        // 搜索后立即刷新：失败往往正因进程已经退出。
                        alive_thread.store(engine.is_alive(), Ordering::Relaxed);
                        if result_tx
                            .send(SearchResult {
                                generation: job.generation,
                                outcome,
                            })
                            .is_err()
                        {
                            // UI 端已关闭，无需继续。
                            break;
                        }
                    }
                    Err(RecvTimeoutError::Timeout) => {
                        alive_thread.store(engine.is_alive(), Ordering::Relaxed);
                    }
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            }
        });

        Self {
            job_tx,
            result_rx,
            generation: 0,
            thinking: false,
            strength: level,
            limits,
            engine_available,
            alive,
        }
    }

    /// 引擎是否可用；不可用时不得使用开局库代为落子。
    #[must_use]
    pub fn is_engine_available(&self) -> bool {
        self.engine_available
    }

    /// 引擎进程当前是否仍存活。
    ///
    /// 由工作线程每 [`ENGINE_HEALTH_INTERVAL`] 刷新一次，界面在空闲时也能
    /// 及时发现外部结束的引擎进程。
    #[must_use]
    pub fn is_engine_alive(&self) -> bool {
        self.engine_available && self.alive.load(Ordering::Relaxed)
    }

    /// 在当前局面派发一次后台搜索，返回新的代际编号。
    ///
    /// 调用不会等待计算完成；失败时（线程已结束）`is_thinking` 保持为 `false`。
    pub fn start(&mut self, position: Position) -> u64 {
        self.start_with_budget(position, None)
    }

    /// 按剩余时间预算派发搜索：预算只会收紧、不会放宽档位上限。
    pub fn start_with_budget(&mut self, position: Position, budget_ms: Option<u64>) -> u64 {
        let mut limits = self.limits;
        if let Some(budget) = budget_ms {
            limits.time_ms = limits.time_ms.min(budget).max(50);
        }
        self.generation = self.generation.wrapping_add(1);
        self.thinking = true;
        let job = Job {
            generation: self.generation,
            position,
            limits,
        };
        if self.job_tx.send(job).is_err() {
            self.thinking = false;
        }
        self.generation
    }

    /// 取消在途搜索：推进代际，使正在计算的结果作废。
    ///
    /// 后台线程可能仍会完成计算，但其结果代际已过期，[`AiWorker::poll`] 会将其丢弃。
    pub fn cancel(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.thinking = false;
    }

    /// 非阻塞取一次结果；过期代际的事件会被丢弃，直到取到当前代事件或通道为空。
    pub fn poll(&mut self) -> Option<AiEvent> {
        loop {
            match self.result_rx.try_recv() {
                Ok(result) => {
                    if let Some(event) = self.handle_result(result) {
                        return Some(event);
                    }
                }
                Err(mpsc::TryRecvError::Empty | mpsc::TryRecvError::Disconnected) => return None,
            }
        }
    }

    /// 当前是否有本代搜索在途。
    #[must_use]
    pub fn is_thinking(&self) -> bool {
        self.thinking
    }

    /// 当前档位的基准搜索上限。
    #[must_use]
    pub fn limits(&self) -> SearchLimits {
        self.limits
    }

    /// 当前棋力档位。
    #[must_use]
    pub fn strength(&self) -> StrengthLevel {
        self.strength
    }

    /// 处理一条搜索结果：过期代际返回 `None`，否则更新思考态并转换为事件。
    fn handle_result(&mut self, result: SearchResult) -> Option<AiEvent> {
        if result.generation != self.generation {
            return None;
        }
        self.thinking = false;
        Some(match result.outcome {
            Ok(mv) => AiEvent::Moved(mv),
            Err(reason) => AiEvent::Failed(reason),
        })
    }
}

/// 人机对局：在 [`GameSession`] 之上调度 AI 回合与取消语义。
pub struct AiGame {
    /// 重开时使用的初始局面。
    initial: Position,
    /// 当前对局会话。
    session: GameSession,
    /// AI 执方。
    ai_color: Color,
    /// AI 工作线程。
    worker: AiWorker,
    /// 本回合连续失败的搜索次数；成功落子、悔棋、重开与人类落子时清零。
    consecutive_failures: u32,
    /// 是否已退出对局；退出后为终态，直到新建对局。
    left: bool,
    /// 本步思考时间预算；由对局层按剩余时间设置。
    budget_ms: Option<u64>,
    /// 开局库选定的着法；在 [`AiGame::poll`] 中落地并作为事件上报，
    /// 保证每一步都伴随事件与正确的计时归属。
    book_pending: Option<Move>,
    /// 是否使用内置开局库；测试可关闭以直接驱动引擎。
    book_enabled: bool,
}

impl AiGame {
    /// 使用默认引擎创建人机对局（旧难度接口）。
    #[must_use]
    pub fn new(initial: Position, ai_color: Color, difficulty: Difficulty) -> Self {
        Self::new_with_strength(initial, ai_color, difficulty.strength())
    }

    /// 使用优先引擎创建人机对局（旧难度接口）。
    ///
    /// 引擎选择与回退原因由 [`AiWorker::new_preferred`] 决定；回退原因透传给调用方，
    /// 便于界面展示。
    #[must_use]
    pub fn new_preferred(
        initial: Position,
        ai_color: Color,
        difficulty: Difficulty,
    ) -> (Self, Option<String>) {
        Self::new_preferred_strength(initial, ai_color, difficulty.strength())
    }

    /// 使用默认引擎与棋力档位创建人机对局。
    #[must_use]
    pub fn new_with_strength(initial: Position, ai_color: Color, level: StrengthLevel) -> Self {
        Self::with_worker(initial, ai_color, AiWorker::new_strength(level))
    }

    /// 按棋力阶梯选择引擎创建人机对局，并透传回退原因。
    #[must_use]
    pub fn new_preferred_strength(
        initial: Position,
        ai_color: Color,
        level: StrengthLevel,
    ) -> (Self, Option<String>) {
        let (worker, reason) = AiWorker::new_preferred_strength(level);
        (Self::with_worker(initial, ai_color, worker), reason)
    }

    /// 按完整 [`LadderConfig`] 创建人机对局，并透传回退原因。
    ///
    /// 自定义搜索上限会随配置进入 [`AiWorker`]，对局中的每次搜索都使用该上限。
    #[must_use]
    pub fn new_preferred_config(
        initial: Position,
        ai_color: Color,
        config: LadderConfig,
    ) -> (Self, Option<String>) {
        let (worker, reason) = AiWorker::new_preferred_config(config);
        (Self::with_worker(initial, ai_color, worker), reason)
    }

    /// 使用注入的 Worker 创建人机对局，便于测试。
    #[must_use]
    pub fn with_worker(initial: Position, ai_color: Color, worker: AiWorker) -> Self {
        Self {
            initial,
            session: GameSession::new(initial),
            ai_color,
            worker,
            consecutive_failures: 0,
            left: false,
            budget_ms: None,
            book_pending: None,
            book_enabled: true,
        }
    }

    /// 关闭开局库（仅测试用，便于直接观察引擎行为）。
    #[cfg(test)]
    pub fn without_book(mut self) -> Self {
        self.book_enabled = false;
        self
    }

    /// 当前对局会话。
    #[must_use]
    pub fn session(&self) -> &GameSession {
        &self.session
    }

    /// AI 执方。
    #[must_use]
    pub fn ai_color(&self) -> Color {
        self.ai_color
    }

    /// 当前棋力档位。
    #[must_use]
    pub fn strength(&self) -> StrengthLevel {
        self.worker.strength()
    }

    /// 当前档位的基准搜索上限。
    #[must_use]
    pub fn limits(&self) -> SearchLimits {
        self.worker.limits()
    }

    /// 设置本步思考时间预算；`None` 表示使用档位默认上限。
    pub fn set_time_budget(&mut self, budget_ms: Option<u64>) {
        self.budget_ms = budget_ms;
    }

    /// AI 是否正在思考。
    #[must_use]
    pub fn is_thinking(&self) -> bool {
        self.worker.is_thinking()
    }

    /// 引擎进程当前是否仍存活。
    #[must_use]
    pub fn is_engine_alive(&self) -> bool {
        self.worker.is_engine_alive()
    }

    /// 非阻塞轮询：先落地开局库着法，否则取 AI 搜索结果并落地，
    /// 随后在需要时自动进入下一回合。
    ///
    /// 已退出对局时不再驱动 AI，返回 `None`。
    pub fn poll(&mut self) -> Option<AiEvent> {
        if self.left {
            return None;
        }
        if let Some(mv) = self.book_pending.take() {
            // 开局库着法在此处落地：与引擎结果一样，一着对应一个事件，
            // 让上层能按真实落子方计时，也不会在悔棋/重开后残留幻影着法。
            // 落地前避开会让本方立即被判负的重复着法。
            let mv = avoid_self_forfeit(&self.session, mv);
            if self.session.play(mv).is_ok() {
                self.consecutive_failures = 0;
                self.start_ai_if_needed();
                return Some(AiEvent::Moved(mv));
            }
        }
        let event = self.worker.poll();
        self.handle_event(event)
    }

    /// 人类落子。
    ///
    /// 已退出对局、思考中、非人类回合或对局已结束时拒绝；非法着法映射为
    /// [`AiError::Session`]。成功后若轮到 AI，则自动开始思考。
    pub fn play_human(&mut self, mv: Move) -> Result<(), AiError> {
        if self.left {
            return Err(AiError::Left);
        }
        if self.worker.is_thinking() {
            return Err(AiError::Thinking);
        }
        if self.session.position().side_to_move() == self.ai_color {
            return Err(AiError::NotYourTurn);
        }
        if self.session.status().is_over() {
            return Err(AiError::GameOver);
        }
        self.session.play(mv)?;
        self.consecutive_failures = 0;
        self.start_ai_if_needed();
        Ok(())
    }

    /// 取消在途搜索但不改变局面。
    ///
    /// 与悔棋、重开的区别在于局面保持不变，仅让当前思考结果作废。
    pub fn cancel(&mut self) {
        self.worker.cancel();
        self.consecutive_failures = 0;
        self.book_pending = None;
    }

    /// 退出对局：取消在途搜索、清零失败计数并进入终态。
    ///
    /// 退出后 [`AiGame::poll`] 不再驱动 AI，[`AiGame::play_human`] 返回
    /// [`AiError::Left`]；需新建对局才能继续。
    pub fn leave(&mut self) {
        self.worker.cancel();
        self.consecutive_failures = 0;
        self.book_pending = None;
        self.left = true;
    }

    /// 是否已退出对局。
    #[must_use]
    pub fn is_left(&self) -> bool {
        self.left
    }

    /// 是否处于复盘状态（游标不在棋谱末尾）。
    #[must_use]
    pub fn is_reviewing(&self) -> bool {
        self.session.cursor() < self.session.record().moves.len()
    }

    /// 复盘跳转到第 `ply` 手；会取消在途搜索。
    pub fn goto(&mut self, ply: usize) -> bool {
        self.navigate_with(|session| {
            let _ = session.goto(ply);
        })
    }

    /// 复盘到起点；会取消在途搜索。
    pub fn first(&mut self) -> bool {
        self.navigate_with(|session| {
            let _ = session.first();
        })
    }

    /// 复盘到末尾；到达末尾且轮到 AI 时会恢复思考。
    pub fn last(&mut self) -> bool {
        self.navigate_with(|session| {
            let _ = session.last();
        })
    }

    /// 复后退一手；会取消在途搜索。
    pub fn step_back(&mut self) -> bool {
        self.navigate_with(|session| {
            session.step_back();
        })
    }

    /// 复盘前进一手；到达末尾且轮到 AI 时会恢复思考。
    pub fn step_forward(&mut self) -> bool {
        self.navigate_with(|session| {
            session.step_forward();
        })
    }

    /// 取消在途搜索、执行一次复盘动作，并在回到末尾时按需恢复 AI。
    fn navigate_with(&mut self, action: impl FnOnce(&mut GameSession)) -> bool {
        let before = self.session.cursor();
        self.worker.cancel();
        self.consecutive_failures = 0;
        self.book_pending = None;
        action(&mut self.session);
        self.start_ai_if_needed();
        self.session.cursor() != before
    }

    /// 悔棋：先取消在途搜索，再回退一手或两手。
    ///
    /// 若最后一步是 AI 的着法，则连同之前的人类着法一起回退（两步，若存在），
    /// 使局面临回到人类可落子的位置；否则只回退一步。返回是否发生了变化。
    pub fn undo(&mut self) -> bool {
        self.worker.cancel();
        self.consecutive_failures = 0;
        self.book_pending = None;
        if self.session.cursor() == 0 {
            return false;
        }
        // 认输/超时/协议和棋属于“声明终局”；悔棋应撤销该声明并恢复可下状态，
        // 与显式退出（Leave）区分开。
        let declared = self.session.declared_outcome().is_some();
        // 当前走子方的对手即最后一手的落子方。
        let last_mover = self.session.position().side_to_move().opposite();
        let mut changed = self.session.undo();
        if last_mover == self.ai_color && self.session.cursor() > 0 {
            changed |= self.session.undo();
        }
        if declared && self.session.declared_outcome().is_none() {
            self.left = false;
        }
        changed
    }

    /// 用给定棋谱替换当前会话，保留 AI 执方与引擎配置。
    ///
    /// 取消在途搜索，重置失败计数与退出标记；调用方应在恢复计时后自行调用
    /// [`AiGame::start_ai_if_needed`] 决定是否继续思考。
    pub fn replace_session(&mut self, record: GameRecord) -> Result<(), SessionError> {
        let initial = record.initial_position()?;
        let session = GameSession::from_record(record)?;
        self.worker.cancel();
        self.initial = initial;
        self.session = session;
        self.consecutive_failures = 0;
        self.left = false;
        self.budget_ms = None;
        self.book_pending = None;
        Ok(())
    }

    /// 重开：取消在途搜索并用初始局面重建会话。
    ///
    /// 重开等同于开始新的一局，必须清除退出标记，否则认输/超时后重开仍会
    /// 停留在不可落子的终态。
    pub fn restart(&mut self) {
        self.worker.cancel();
        self.consecutive_failures = 0;
        self.book_pending = None;
        self.left = false;
        self.session = GameSession::new(self.initial);
    }

    /// 若轮到 AI、对局未结束、尚未退出、当前不在思考且未连续失败过多，则启动一次搜索。
    pub fn start_ai_if_needed(&mut self) {
        if !self.left
            && !self.is_reviewing()
            && self.session.position().side_to_move() == self.ai_color
            && !self.session.status().is_over()
            && !self.worker.is_thinking()
            && self.consecutive_failures < MAX_CONSECUTIVE_FAILURES
        {
            let width = if self.worker.strength().limits().depth <= 5 {
                1
            } else {
                2
            };
            // 只在本局面合法时才记为候选；真正落地与上报留给 [`AiGame::poll`]。
            if self.book_enabled
                && self.worker.is_engine_available()
                && let Some(mv) = crate::book::book_move(&self.session.position(), width)
                && self.session.position().legal_moves().contains(&mv)
            {
                self.book_pending = Some(mv);
                return;
            }
            self.worker
                .start_with_budget(self.session.position(), self.budget_ms);
        }
    }

    /// 更换底层引擎并恢复对局；保留棋谱、游标与棋力档位。
    ///
    /// 用于局中引擎崩溃后的重连：不会用弱引擎接管，失败时继续停留在暂停态。
    pub fn replace_worker(&mut self, worker: AiWorker) {
        self.worker.cancel();
        self.worker = worker;
        self.consecutive_failures = 0;
        self.book_pending = None;
        self.start_ai_if_needed();
    }

    /// 是否因连续失败而暂停（不再自动重试）。
    #[must_use]
    pub fn is_paused(&self) -> bool {
        self.consecutive_failures >= MAX_CONSECUTIVE_FAILURES
    }

    /// 开关开局库；测试用它隔离引擎行为与开局库行为。
    #[cfg(test)]
    pub fn set_book_enabled(&mut self, enabled: bool) {
        self.book_enabled = enabled;
    }

    /// `side` 认输：取消在途搜索并进入终态。
    pub fn resign(&mut self, side: Color) {
        self.worker.cancel();
        self.consecutive_failures = 0;
        self.book_pending = None;
        self.session.resign(side);
        self.left = true;
    }

    /// 记入协议和棋；对局已结束时返回 `false`。
    pub fn agree_draw(&mut self) -> bool {
        self.worker.cancel();
        self.consecutive_failures = 0;
        self.book_pending = None;
        let changed = self.session.agree_draw();
        self.left = true;
        changed
    }

    /// `side` 超时判负：取消在途搜索并进入终态。
    pub fn declare_timeout(&mut self, side: Color) -> bool {
        self.worker.cancel();
        self.consecutive_failures = 0;
        self.book_pending = None;
        let changed = self.session.declare_timeout(side);
        self.left = true;
        changed
    }

    /// 处理一次（可能是空的）AI 事件，并在需要时自动进入下一回合。
    fn handle_event(&mut self, event: Option<AiEvent>) -> Option<AiEvent> {
        let returned = match event {
            Some(AiEvent::Moved(mv)) => {
                // 安全护栏：任何档位都不得走出「立即被将杀或直接送大子」的着法；
                // 存在安全替代时替换，确保弱档也不会自毁。
                let chosen = safe_ai_move(&self.session.position(), mv);
                // 再避开会让本方立即被判负的重复着法；无安全替代时保留原着法。
                let chosen = avoid_self_forfeit(&self.session, chosen);
                match self.session.play(chosen) {
                    Ok(()) => {
                        self.consecutive_failures = 0;
                        Some(AiEvent::Moved(chosen))
                    }
                    Err(err) => {
                        self.consecutive_failures += 1;
                        Some(AiEvent::Failed(format!(
                            "AI 着法 `{chosen}` 无法落地：{err}"
                        )))
                    }
                }
            }
            Some(AiEvent::Failed(reason)) => {
                self.consecutive_failures += 1;
                Some(AiEvent::Failed(reason))
            }
            None => None,
        };
        self.start_ai_if_needed();
        returned
    }

    /// 本回合已连续失败的搜索次数。
    #[must_use]
    pub fn consecutive_failures(&self) -> u32 {
        self.consecutive_failures
    }
}

/// AI 有安全替代时不主动犯规；无替代时仍按规则判负，避免掩盖终局。
///
/// 若 `mv` 会让当前走子方在第三次重复时被判负，且存在不触犯规则且不自毁的替代，
/// 返回替代着法；否则原样返回（包括非法着法，交由上层按失败处理）。
fn avoid_self_forfeit(session: &GameSession, mv: Move) -> Move {
    if !is_self_forfeit(session, mv) {
        return mv;
    }
    let position = session.position();
    for candidate in position.legal_moves() {
        if is_self_forfeit(session, candidate) {
            continue;
        }
        if is_self_destructive(&position, candidate) {
            continue;
        }
        return candidate;
    }
    // 没有安全替代：保留原着法，让裁判规则正常判负，不吞掉终局。
    mv
}

/// 该着法走后是否立即形成「自己判负」的终局。
fn is_self_forfeit(session: &GameSession, mv: Move) -> bool {
    let mover = session.position().side_to_move();
    matches!(
        session.preview(mv),
        Ok(Status::Forfeit { winner, .. }) if winner == mover.opposite()
    )
}

/// 若引擎着法会立即送大子或允许一步将杀，则返回首个安全替代着法。
fn safe_ai_move(position: &Position, mv: Move) -> Move {
    // 非法着法仍按失败处理，不能用护栏掩盖引擎错误。
    if !position.legal_moves().contains(&mv) || !is_self_destructive(position, mv) {
        return mv;
    }
    position
        .legal_moves()
        .into_iter()
        .find(|candidate| !is_self_destructive(position, *candidate))
        .unwrap_or(mv)
}

/// 该着法之后是否立即被将杀或白送大子。
fn is_self_destructive(position: &Position, mv: Move) -> bool {
    let mut after = *position;
    if after.make_move(mv).is_err() {
        return true;
    }
    if after.status().is_over() {
        return false;
    }
    let opponent = after.side_to_move();
    let mated = after.legal_moves().iter().any(|reply| {
        let mut next = after;
        next.make_move(*reply).is_ok_and(
            |()| matches!(next.status(), Status::Checkmate { winner } if winner == opponent),
        )
    });
    if mated {
        return true;
    }
    matches!(
        crate::play::review_reason(&after),
        Some((_, crate::play::ReviewSeverity::Blunder))
    )
}

/// AI 回合相关错误。
#[derive(Debug)]
pub enum AiError {
    /// 落子失败，携带会话层错误。
    Session(SessionError),
    /// AI 正在思考，暂不接受人类落子。
    Thinking,
    /// 当前不是人类的回合。
    NotYourTurn,
    /// 对局已结束。
    GameOver,
    /// 已退出对局。
    Left,
}

impl std::fmt::Display for AiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Session(err) => write!(f, "会话错误：{err}"),
            Self::Thinking => write!(f, "AI 正在思考，请等待其落子"),
            Self::NotYourTurn => write!(f, "当前不是你的回合"),
            Self::GameOver => write!(f, "对局已结束"),
            Self::Left => write!(f, "已退出对局"),
        }
    }
}

impl std::error::Error for AiError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Session(err) => Some(err),
            Self::Thinking | Self::NotYourTurn | Self::GameOver | Self::Left => None,
        }
    }
}

impl From<SessionError> for AiError {
    fn from(err: SessionError) -> Self {
        Self::Session(err)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use xq_ai::{EngineError, PikafishConfig};
    use xq_core::{ForfeitReason, parse_xiangqi_fen};

    use super::*;

    /// 测试最长等待时间，防止通道异常时永久卡死。
    const WAIT: Duration = Duration::from_secs(2);

    /// 指向不存在路径的引擎配置，保证「不可用」分支与环境变量无关。
    fn missing_engine_config(level: StrengthLevel) -> LadderConfig {
        LadderConfig {
            profile: EngineProfile::for_level(level),
            pikafish: PikafishConfig {
                path: Some("Z:/missing/pikafish.exe".into()),
                skill: Some(level.skill()),
                ..PikafishConfig::default()
            },
            limits: None,
        }
    }

    /// 可注入的假引擎：每次搜索先通知「已开始」，再等待测试放行结果。
    struct FakeEngine {
        started: Sender<()>,
        permits: Receiver<Result<Move, EngineError>>,
    }

    impl Engine for FakeEngine {
        fn name(&self) -> &'static str {
            "fake"
        }

        fn best_move(
            &mut self,
            _position: &Position,
            _limits: SearchLimits,
        ) -> Result<Move, EngineError> {
            if self.started.send(()).is_err() {
                return Err(EngineError::Backend("测试已结束".to_string()));
            }
            match self.permits.recv() {
                Ok(result) => result,
                Err(_) => Err(EngineError::Backend("测试未放行".to_string())),
            }
        }
    }

    struct Fixture {
        worker: AiWorker,
        permit: Sender<Result<Move, EngineError>>,
        started: Receiver<()>,
    }

    fn fixture() -> Fixture {
        let (permit, permits) = mpsc::channel();
        let (started, started_rx) = mpsc::channel();
        Fixture {
            worker: AiWorker::with_engine_strength(
                Box::new(FakeEngine { started, permits }),
                StrengthLevel::L3,
            ),
            permit,
            started: started_rx,
        }
    }

    fn wait_started(started: &Receiver<()>) {
        started.recv_timeout(WAIT).expect("引擎应开始思考");
    }

    fn release(permit: &Sender<Result<Move, EngineError>>, result: Result<Move, EngineError>) {
        permit.send(result).expect("测试应能放行引擎");
    }

    /// 阻塞等待下一条后台结果，再走与 `poll` 相同的代际过滤。
    fn next_worker_event(worker: &mut AiWorker) -> Option<AiEvent> {
        let result = worker.result_rx.recv_timeout(WAIT).expect("应收到后台结果");
        worker.handle_result(result)
    }

    /// 阻塞等待下一条后台结果，再走 `AiGame` 的落地与续回合逻辑。
    fn next_game_event(game: &mut AiGame) -> Option<AiEvent> {
        let result = game
            .worker
            .result_rx
            .recv_timeout(WAIT)
            .expect("应收到后台结果");
        let event = game.worker.handle_result(result);
        game.handle_event(event)
    }

    fn first_legal(position: Position) -> Move {
        position.legal_moves()[0]
    }

    #[test]
    fn worker_reports_thinking_and_delivers_move() {
        let Fixture {
            mut worker,
            permit,
            started,
        } = fixture();
        let position = Position::startpos();

        assert_eq!(worker.start(position), 1);
        assert!(worker.is_thinking());
        wait_started(&started);

        let mv = first_legal(position);
        release(&permit, Ok(mv));

        assert_eq!(next_worker_event(&mut worker), Some(AiEvent::Moved(mv)));
        assert!(!worker.is_thinking());
    }

    #[test]
    fn worker_reports_engine_failure() {
        let Fixture {
            mut worker,
            permit,
            started,
        } = fixture();
        worker.start(Position::startpos());
        wait_started(&started);

        release(&permit, Err(EngineError::NoLegalMove));
        match next_worker_event(&mut worker) {
            Some(AiEvent::Failed(reason)) => assert!(!reason.is_empty()),
            other => panic!("应得到 Failed，实际为 {other:?}"),
        }
        assert!(!worker.is_thinking());
    }

    #[test]
    fn worker_cancel_discards_inflight_result() {
        let Fixture {
            mut worker,
            permit,
            started,
        } = fixture();
        let position = Position::startpos();

        assert_eq!(worker.start(position), 1);
        wait_started(&started);

        worker.cancel();
        assert!(!worker.is_thinking());

        // 放行旧任务，并立即派发新任务作为哨兵：线程按顺序先发出旧结果、
        // 再处理新任务，因此收到新任务的 started 即说明旧结果已进入结果通道。
        release(&permit, Ok(first_legal(position)));
        assert_eq!(worker.start(position), 3);
        assert!(worker.is_thinking());
        wait_started(&started);

        assert_eq!(worker.poll(), None, "旧代结果必须被丢弃");
        assert!(worker.is_thinking(), "新任务仍在思考");

        let mv = first_legal(position);
        release(&permit, Ok(mv));
        assert_eq!(next_worker_event(&mut worker), Some(AiEvent::Moved(mv)));
        assert!(!worker.is_thinking());
    }

    /// 存活状态可被测试翻转的引擎，用于验证空闲健康检查。
    struct DyingEngine {
        alive: Arc<AtomicBool>,
    }

    impl Engine for DyingEngine {
        fn name(&self) -> &'static str {
            "dying"
        }

        fn best_move(
            &mut self,
            position: &Position,
            _limits: SearchLimits,
        ) -> Result<Move, EngineError> {
            position
                .legal_moves()
                .first()
                .copied()
                .ok_or(EngineError::NoLegalMove)
        }

        fn is_alive(&mut self) -> bool {
            self.alive.load(Ordering::Relaxed)
        }
    }

    #[test]
    fn worker_reports_engine_death_while_idle() {
        let flag = Arc::new(AtomicBool::new(true));
        let worker = AiWorker::with_engine_strength(
            Box::new(DyingEngine {
                alive: Arc::clone(&flag),
            }),
            StrengthLevel::L3,
        );
        assert!(worker.is_engine_alive(), "创建时应报告存活");

        flag.store(false, Ordering::Relaxed);
        let deadline = Instant::now() + WAIT;
        while Instant::now() < deadline && worker.is_engine_alive() {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            !worker.is_engine_alive(),
            "空闲时也应在一个健康检查周期内发现进程退出"
        );
    }

    #[test]
    fn worker_reports_engine_dead_at_creation() {
        let flag = Arc::new(AtomicBool::new(false));
        let worker = AiWorker::with_engine_strength(
            Box::new(DyingEngine { alive: flag }),
            StrengthLevel::L3,
        );
        assert!(!worker.is_engine_alive(), "创建时已退出的引擎不得报告存活");
    }

    #[test]
    fn ai_game_plays_ai_reply_after_human_move() {
        let Fixture {
            worker,
            permit,
            started,
        } = fixture();
        let mut game = AiGame::with_worker(Position::startpos(), Color::Black, worker);

        let human_move = first_legal(game.session().position());
        game.play_human(human_move).expect("人类首手应被接受");
        assert!(game.is_thinking());
        wait_started(&started);

        let ai_move = first_legal(game.session().position());
        let mut expected = Position::startpos();
        expected.make_move(human_move).expect("人类着法合法");
        expected.make_move(ai_move).expect("AI 着法合法");

        release(&permit, Ok(ai_move));
        assert_eq!(next_game_event(&mut game), Some(AiEvent::Moved(ai_move)));
        assert_eq!(game.session().cursor(), 2);
        assert_eq!(game.session().position(), expected);
        assert_eq!(game.session().position().side_to_move(), Color::Red);
        assert!(!game.is_thinking());
    }

    #[test]
    fn ai_game_restart_while_thinking_ignores_old_result() {
        let Fixture {
            worker,
            permit,
            started,
        } = fixture();
        let mut game = AiGame::with_worker(Position::startpos(), Color::Black, worker);

        game.play_human(first_legal(game.session().position()))
            .expect("人类落子应被接受");
        assert!(game.is_thinking());
        wait_started(&started);

        game.restart();
        assert!(!game.is_thinking());
        assert_eq!(game.session().cursor(), 0);
        assert_eq!(game.session().position(), Position::startpos());

        release(&permit, Ok(first_legal(Position::startpos())));
        assert_eq!(next_game_event(&mut game), None, "旧结果不得落入新局");
        assert_eq!(game.session().cursor(), 0);
        assert_eq!(game.session().position(), Position::startpos());
        assert!(!game.is_thinking());
    }

    #[test]
    fn ai_game_undo_discards_pending_book_reply() {
        let Fixture { worker, .. } = fixture();
        let mut game = AiGame::with_worker(Position::startpos(), Color::Black, worker);
        // h2e2 是开局库着法，AI（黑方）随即有库着候选但尚未落地。
        game.play_human("h2e2".parse().expect("坐标着法"))
            .expect("人类落子");
        assert_eq!(game.session().cursor(), 1);
        assert!(!game.is_thinking(), "开局库不应启动搜索");

        assert!(game.undo(), "悔棋应成功");
        assert_eq!(game.session().cursor(), 0);
        assert_eq!(game.poll(), None, "悔棋后不得再落地已被撤销的开局库着法");
        assert_eq!(game.session().cursor(), 0);
    }

    #[test]
    fn ai_game_restart_after_resign_starts_fresh_game() {
        let Fixture { worker, .. } = fixture();
        let mut game =
            AiGame::with_worker(Position::startpos(), Color::Black, worker).without_book();

        game.resign(Color::Red);
        assert!(game.is_left(), "认输后应进入终态");
        assert!(game.session().status().is_over());

        game.restart();
        assert!(!game.is_left(), "重开必须清除认输终态");
        assert_eq!(game.session().cursor(), 0);
        assert_eq!(game.session().status(), Status::Ongoing);
        game.play_human(first_legal(Position::startpos()))
            .expect("重开后人类应能落子");
    }

    #[test]
    fn ai_game_undo_after_resign_revives_game() {
        let Fixture {
            worker,
            permit,
            started,
        } = fixture();
        let mut game =
            AiGame::with_worker(Position::startpos(), Color::Black, worker).without_book();

        game.play_human(first_legal(Position::startpos()))
            .expect("人类落子应被接受");
        wait_started(&started);
        game.resign(Color::Red);
        assert!(game.is_left());

        assert!(game.undo(), "认输后应能悔棋");
        assert!(!game.is_left(), "悔棋应撤销认输并恢复对局");
        assert_eq!(game.session().status(), Status::Ongoing);
        assert_eq!(game.session().cursor(), 0);

        release(&permit, Ok(first_legal(Position::startpos())));
        let _ = game.poll();
    }

    #[test]
    fn ai_game_cancel_while_thinking_keeps_position_and_discards_result() {
        let Fixture {
            worker,
            permit,
            started,
        } = fixture();
        let mut game = AiGame::with_worker(Position::startpos(), Color::Black, worker);

        game.play_human(first_legal(game.session().position()))
            .expect("人类落子应被接受");
        assert!(game.is_thinking());
        wait_started(&started);
        let after_human = game.session().position();

        game.cancel();
        assert!(!game.is_thinking());
        assert_eq!(game.session().cursor(), 1);
        assert_eq!(game.session().position(), after_human);

        release(&permit, Ok(first_legal(after_human)));
        assert_eq!(next_game_event(&mut game), None, "取消后的旧结果必须丢弃");
        assert_eq!(game.session().position(), after_human);
    }

    #[test]
    fn safety_guard_identifies_move_that_hangs_a_chariot() {
        // 黑车 e5 受 d5 黑车保护；走到 e4 会失去保护，被红车 e1 白吃。
        let position =
            xq_core::parse_xiangqi_fen("k8/9/9/9/3rr4/9/9/9/3RR4/4K4 b - - 0 1").expect("FEN 合法");
        let bad: Move = "e5e4".parse().expect("坐标合法");
        assert!(position.legal_moves().contains(&bad));
        assert!(
            is_self_destructive(&position, bad),
            "离开保护的送车着法必须被识别"
        );
        let quiet: Move = "e5f5".parse().expect("坐标合法");
        assert!(position.legal_moves().contains(&quiet));
        assert_eq!(
            safe_ai_move(&position, quiet),
            quiet,
            "护栏不得改写安全着法"
        );
    }

    #[test]
    fn ai_game_uses_opening_book_without_searching() {
        let Fixture {
            worker,
            permit,
            started,
            ..
        } = fixture();
        let mut game = AiGame::with_worker(Position::startpos(), Color::Red, worker);
        game.start_ai_if_needed();

        assert!(!game.is_thinking(), "开局库命中时不得启动引擎");
        assert_eq!(
            game.session().cursor(),
            0,
            "开局库着法必须在 poll 时才落地，保证一着一事件"
        );
        assert_eq!(
            game.poll().map(|event| match event {
                AiEvent::Moved(mv) => mv.to_string(),
                AiEvent::Failed(reason) => reason,
            }),
            Some("h2e2".to_string())
        );
        assert_eq!(game.session().cursor(), 1);
        assert!(started.try_recv().is_err(), "不得向引擎派发搜索");
        assert_eq!(game.poll(), None, "着法只能落地一次");
        drop(permit);
    }

    #[test]
    fn ai_game_leave_while_thinking_never_restarts() {
        let Fixture {
            worker,
            permit,
            started,
        } = fixture();
        // AI 执红：构造后手动开始思考。
        let mut game = AiGame::with_worker(Position::startpos(), Color::Red, worker).without_book();
        game.start_ai_if_needed();
        assert!(game.is_thinking());
        wait_started(&started);

        game.leave();
        assert!(!game.is_thinking(), "退出后不得保留思考态");
        assert!(game.is_left());

        release(&permit, Ok(first_legal(Position::startpos())));
        assert_eq!(game.poll(), None, "退出后不得落地任何 AI 结果");
        assert!(started.try_recv().is_err(), "退出后不得重新发起搜索");
        assert_eq!(game.session().cursor(), 0);
        assert!(game.poll().is_none(), "重复轮询仍应空闲");
    }

    #[test]
    fn ai_game_rejects_human_move_after_leave() {
        let Fixture { worker, .. } = fixture();
        let mut game = AiGame::with_worker(Position::startpos(), Color::Red, worker).without_book();
        game.leave();

        let any = first_legal(Position::startpos());
        assert!(matches!(game.play_human(any), Err(AiError::Left)));
        assert_eq!(game.session().cursor(), 0, "退出后不得落子");
    }

    #[test]
    fn ai_game_undo_while_thinking_discards_old_result() {
        let Fixture {
            worker,
            permit,
            started,
        } = fixture();
        let mut game = AiGame::with_worker(Position::startpos(), Color::Black, worker);

        game.play_human(first_legal(game.session().position()))
            .expect("人类落子应被接受");
        assert!(game.is_thinking());
        wait_started(&started);

        assert!(game.undo(), "应悔掉人类这一手");
        assert_eq!(game.session().cursor(), 0);
        assert_eq!(game.session().position(), Position::startpos());
        assert!(!game.is_thinking());

        release(&permit, Ok(first_legal(Position::startpos())));
        assert_eq!(next_game_event(&mut game), None, "取消后的旧结果必须丢弃");
        assert_eq!(game.session().cursor(), 0);
        assert_eq!(game.session().position(), Position::startpos());
    }

    #[test]
    fn ai_game_undo_after_ai_move_rewinds_two_plies() {
        let Fixture {
            worker,
            permit,
            started,
        } = fixture();
        let mut game = AiGame::with_worker(Position::startpos(), Color::Black, worker);

        game.play_human(first_legal(game.session().position()))
            .expect("人类落子应被接受");
        wait_started(&started);

        let ai_move = first_legal(game.session().position());
        release(&permit, Ok(ai_move));
        assert_eq!(next_game_event(&mut game), Some(AiEvent::Moved(ai_move)));
        assert_eq!(game.session().cursor(), 2);

        assert!(game.undo(), "应连悔 AI 与人类两手");
        assert_eq!(game.session().cursor(), 0);
        assert_eq!(game.session().position(), Position::startpos());
        assert!(!game.is_thinking());
    }

    #[test]
    fn ai_game_illegal_ai_move_reports_failure_without_changing_position() {
        let Fixture {
            worker,
            permit,
            started,
        } = fixture();
        let mut game = AiGame::with_worker(Position::startpos(), Color::Black, worker);

        game.play_human(first_legal(game.session().position()))
            .expect("人类落子应被接受");
        wait_started(&started);
        let after_human = game.session().position();

        // 起点即终点的着法一定非法（吃己方棋子）。
        let from = first_legal(after_human).from;
        let illegal = Move::new(from, from);
        release(&permit, Ok(illegal));

        match next_game_event(&mut game) {
            Some(AiEvent::Failed(reason)) => assert!(!reason.is_empty()),
            other => panic!("应得到 Failed，实际为 {other:?}"),
        }
        assert_eq!(game.session().cursor(), 1);
        assert_eq!(
            game.session().position(),
            after_human,
            "非法 AI 着法不得改变局面"
        );

        // 失败后仍轮到 AI，会自动重试；放行一个合法着法让线程正常收尾。
        wait_started(&started);
        let retry = first_legal(after_human);
        let mut expected = after_human;
        expected.make_move(retry).expect("重试着法合法");
        release(&permit, Ok(retry));
        assert_eq!(next_game_event(&mut game), Some(AiEvent::Moved(retry)));
        assert_eq!(game.session().position(), expected);
    }

    #[test]
    fn ai_game_rejects_human_move_while_thinking() {
        let Fixture {
            worker,
            permit,
            started,
        } = fixture();
        let mut game = AiGame::with_worker(Position::startpos(), Color::Black, worker);

        game.play_human(first_legal(game.session().position()))
            .expect("人类落子应被接受");
        wait_started(&started);

        let any = first_legal(Position::startpos());
        assert!(matches!(game.play_human(any), Err(AiError::Thinking)));

        let ai_move = first_legal(game.session().position());
        release(&permit, Ok(ai_move));
        assert_eq!(next_game_event(&mut game), Some(AiEvent::Moved(ai_move)));
    }

    #[test]
    fn ai_game_rejects_human_move_on_ai_turn() {
        let Fixture { worker, .. } = fixture();
        // AI 执红：构造后即轮到 AI，但尚未开始思考。
        let mut game = AiGame::with_worker(Position::startpos(), Color::Red, worker).without_book();
        assert!(!game.is_thinking());

        let any = first_legal(game.session().position());
        assert!(matches!(game.play_human(any), Err(AiError::NotYourTurn)));
    }

    #[test]
    fn ai_game_rejects_human_move_after_game_over() {
        let Fixture { worker, .. } = fixture();
        // 黑方被将死；AI 执红，故人类（黑方）已无路可走。
        let position =
            parse_xiangqi_fen("R3k3R/9/9/9/9/9/9/4R4/9/4K4 b - - 0 1").expect("将死 FEN 合法");
        assert!(position.status().is_over());

        let mut game = AiGame::with_worker(position, Color::Red, worker);
        let any = "a0b0".parse::<Move>().expect("坐标格式合法");
        assert!(matches!(game.play_human(any), Err(AiError::GameOver)));
    }

    #[test]
    fn ai_game_stops_retrying_after_repeated_failures() {
        let Fixture {
            worker,
            permit,
            started,
        } = fixture();
        // AI 执红：构造后立即思考。
        let mut game = AiGame::with_worker(Position::startpos(), Color::Red, worker).without_book();
        game.start_ai_if_needed();
        assert!(game.is_thinking());
        wait_started(&started);

        let from = first_legal(Position::startpos()).from;
        let illegal = Move::new(from, from);
        for failure in 1..=3 {
            release(&permit, Ok(illegal));
            match next_game_event(&mut game) {
                Some(AiEvent::Failed(reason)) => assert!(!reason.is_empty()),
                other => panic!("第 {failure} 次失败应得到 Failed，实际 {other:?}"),
            }
            assert_eq!(game.consecutive_failures(), failure);
            assert_eq!(game.session().cursor(), 0, "非法 AI 着法不得落地");
            if failure < 3 {
                assert!(game.is_thinking(), "未达上限时应自动重试");
                wait_started(&started);
            }
        }

        assert!(!game.is_thinking(), "达到上限后必须停止重试");
        assert!(game.is_paused(), "连续失败后应进入暂停态，等待重连或认输");
        assert_eq!(game.consecutive_failures(), 3);
        assert!(started.try_recv().is_err(), "达到上限后不得再派发搜索任务");
        assert!(game.poll().is_none());
    }

    #[test]
    fn successful_ai_move_resets_failure_budget() {
        let Fixture {
            worker,
            permit,
            started,
        } = fixture();
        let mut game = AiGame::with_worker(Position::startpos(), Color::Red, worker).without_book();
        game.start_ai_if_needed();
        wait_started(&started);

        let from = first_legal(game.session().position()).from;
        release(&permit, Ok(Move::new(from, from)));
        assert!(matches!(
            next_game_event(&mut game),
            Some(AiEvent::Failed(_))
        ));
        assert_eq!(game.consecutive_failures(), 1);
        wait_started(&started);

        let legal = first_legal(game.session().position());
        release(&permit, Ok(legal));
        assert_eq!(next_game_event(&mut game), Some(AiEvent::Moved(legal)));
        assert_eq!(game.consecutive_failures(), 0, "成功落子后应清零");
        assert_eq!(game.session().cursor(), 1);
    }

    #[test]
    fn undo_resets_failure_budget() {
        let Fixture {
            worker,
            permit,
            started,
        } = fixture();
        let mut game = AiGame::with_worker(Position::startpos(), Color::Black, worker);

        game.play_human(first_legal(game.session().position()))
            .expect("人类落子应被接受");
        wait_started(&started);

        let from = first_legal(game.session().position()).from;
        release(&permit, Ok(Move::new(from, from)));
        assert!(matches!(
            next_game_event(&mut game),
            Some(AiEvent::Failed(_))
        ));
        assert_eq!(game.consecutive_failures(), 1);

        // 悔棋会取消在途重试并清零失败计数。
        assert!(game.undo());
        assert_eq!(game.consecutive_failures(), 0);
        assert!(!game.is_thinking());
        assert_eq!(game.session().cursor(), 0);
    }

    #[test]
    fn worker_new_preferred_reports_unavailable_engine() {
        let (mut worker, reason) =
            AiWorker::new_preferred_config(missing_engine_config(StrengthLevel::L7));
        assert_eq!(worker.strength(), StrengthLevel::L7);
        let reason = reason.expect("未配置专业引擎时应返回不可用原因");
        assert!(
            reason.contains("不可用") || reason.contains("未启用") || reason.contains("未找到"),
            "不可用原因应可读：{reason}"
        );

        let position = Position::startpos();
        worker.start(position);
        assert!(worker.is_thinking());

        let deadline = Instant::now() + WAIT;
        let event = loop {
            if let Some(event) = worker.poll() {
                break event;
            }
            assert!(Instant::now() < deadline, "不可用引擎应在超时前返回错误");
            thread::sleep(Duration::from_millis(5));
        };
        match event {
            AiEvent::Moved(_) => panic!("不可用引擎不得返回着法"),
            AiEvent::Failed(message) => assert!(
                message.contains("不可用") || message.contains("Pikafish"),
                "失败原因应可读：{message}"
            ),
        }
        assert!(!worker.is_thinking());
    }

    /// 记录型假引擎：记下每次 `best_move` 收到的限制，并返回首个合法着法。
    struct RecordingEngine {
        limits: Arc<Mutex<Vec<SearchLimits>>>,
    }

    impl Engine for RecordingEngine {
        fn name(&self) -> &'static str {
            "recording"
        }

        fn best_move(
            &mut self,
            position: &Position,
            limits: SearchLimits,
        ) -> Result<Move, EngineError> {
            self.limits.lock().expect("限制记录锁不应中毒").push(limits);
            position
                .legal_moves()
                .first()
                .copied()
                .ok_or(EngineError::NoLegalMove)
        }
    }

    #[test]
    fn worker_uses_explicit_limits_for_search() {
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let mut worker = AiWorker::with_engine_strength_limits(
            Box::new(RecordingEngine {
                limits: Arc::clone(&recorded),
            }),
            StrengthLevel::L8,
            SearchLimits::new(7, 1_234),
        );
        worker.start(Position::startpos());

        let deadline = Instant::now() + WAIT;
        let event = loop {
            if let Some(event) = worker.poll() {
                break event;
            }
            assert!(Instant::now() < deadline, "假引擎应在超时前返回着法");
            thread::sleep(Duration::from_millis(5));
        };
        assert!(
            matches!(&event, AiEvent::Moved(_)),
            "应收到合法着法：{event:?}"
        );

        let limits = recorded.lock().expect("限制记录锁不应中毒");
        assert_eq!(limits.as_slice(), &[SearchLimits::new(7, 1_234)]);
    }

    #[test]
    fn new_preferred_config_keeps_custom_limits() {
        let config =
            missing_engine_config(StrengthLevel::L1).with_limits(SearchLimits::new(5, 777));
        let (worker, reason) = AiWorker::new_preferred_config(config);
        assert!(reason.is_some(), "未配置专业引擎时所有档位都应报告不可用");
        assert_eq!(worker.limits, SearchLimits::new(5, 777));
        assert_eq!(worker.strength(), StrengthLevel::L1);
    }

    #[test]
    fn ai_game_new_preferred_passes_reason_through() {
        let (mut game, reason) = AiGame::new_preferred_config(
            Position::startpos(),
            Color::Red,
            missing_engine_config(StrengthLevel::L7),
        );
        assert_eq!(game.strength(), StrengthLevel::L7);
        let reason = reason.expect("未配置专业引擎时应返回不可用原因");
        assert!(
            reason.contains("不可用") || reason.contains("未启用") || reason.contains("未找到"),
            "不可用原因应可读：{reason}"
        );
        assert_eq!(game.ai_color(), Color::Red);
        assert_eq!(game.session().cursor(), 0);

        // AI 执红：开局即轮到 AI；专业引擎不可用时必须失败而不是落子。
        game.start_ai_if_needed();
        assert!(game.is_thinking());
        let deadline = Instant::now() + WAIT;
        let mut failed = false;
        while !failed {
            match game.poll() {
                Some(AiEvent::Failed(_)) => failed = true,
                Some(AiEvent::Moved(mv)) => panic!("不可用引擎不得落子：{mv}"),
                None => {}
            }
            assert!(Instant::now() < deadline, "不可用引擎应在超时前报错");
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(game.session().cursor(), 0, "不可用引擎不得落子");
    }

    #[test]
    fn legacy_difficulty_constructors_map_to_strength() {
        assert_eq!(
            AiWorker::new(Difficulty::Beginner).strength(),
            StrengthLevel::L3
        );
        assert_eq!(
            AiWorker::new(Difficulty::Amateur).strength(),
            StrengthLevel::L5
        );
        assert_eq!(
            AiGame::new(Position::startpos(), Color::Black, Difficulty::Expert).strength(),
            StrengthLevel::L6
        );
    }

    #[test]
    fn ai_error_display_and_source() {
        let thinking = AiError::Thinking;
        assert!(thinking.to_string().contains("思考"));
        assert!(std::error::Error::source(&thinking).is_none());

        let session: AiError = GameSession::new(Position::startpos())
            .play("a0b0".parse::<Move>().expect("坐标格式合法"))
            .expect_err("非法着法应失败")
            .into();
        assert!(matches!(&session, AiError::Session(_)));
        assert!(std::error::Error::source(&session).is_some());
    }

    /// 构造长捉循环第 7 手后的会话：红方再走 `g4e4` 即第三次重复被判负。
    fn long_chase_session() -> GameSession {
        let position = parse_xiangqi_fen("3k5/9/9/4n4/9/4R4/9/9/9/K8 b - - 0 1").expect("FEN 合法");
        let mut session = GameSession::new(position);
        for mv in ["e6g7", "e4g4", "g7e6", "g4e4", "e6g7", "e4g4", "g7e6"] {
            session
                .play(mv.parse().expect("坐标合法"))
                .expect("循环内着法应合法");
        }
        session
    }

    #[test]
    fn avoid_self_forfeit_picks_safe_alternative() {
        let session = long_chase_session();
        assert_eq!(session.cursor(), 7);
        assert_eq!(session.position().side_to_move(), Color::Red);

        let trigger: Move = "g4e4".parse().expect("坐标合法");
        assert!(
            is_self_forfeit(&session, trigger),
            "第三次重复的长捉着法必须被识别为自陷判负"
        );

        let alternative = avoid_self_forfeit(&session, trigger);
        assert!(
            session.position().legal_moves().contains(&alternative),
            "替代着法必须合法"
        );
        assert_ne!(alternative, trigger, "应改走替代而非原自陷着法");
        assert!(
            !is_self_forfeit(&session, alternative),
            "替代着法不能再触发本方判负"
        );

        // 护栏只读取会话，不得改动原局面或写入终局。
        assert_eq!(session.cursor(), 7, "护栏不得改变原会话游标");
        assert!(!session.status().is_over(), "护栏不得把终局写入原会话");
    }

    #[test]
    fn avoid_self_forfeit_keeps_ordinary_move() {
        let session = GameSession::new(Position::startpos());
        let mv: Move = "a3a4".parse().expect("坐标合法");
        assert!(session.position().legal_moves().contains(&mv));
        assert!(!is_self_forfeit(&session, mv), "普通着法不应自陷判负");
        assert_eq!(
            avoid_self_forfeit(&session, mv),
            mv,
            "无自陷时护栏不得改写着法"
        );
    }

    /// 红方长杀循环第 7 手后的会话：红方再走 `h0g2` 即第三次重复被判负。
    ///
    /// 红马 h0↔g2 每手都不将军，但红车 e1 始终可吃 e8 黑马（由 e0 红车保护），
    /// 构成红方长杀、黑方每手为闲。
    fn perpetual_mate_threat_session() -> GameSession {
        let position =
            parse_xiangqi_fen("3nkn3/3nn4/9/9/n8/9/9/6N2/4R4/3KRR3 b - - 0 1").expect("FEN 合法");
        let mut session = GameSession::new(position);
        for mv in ["a5b7", "g2h0", "b7a5", "h0g2", "a5b7", "g2h0", "b7a5"] {
            session
                .play(mv.parse().expect("坐标合法"))
                .expect("循环内着法应合法");
        }
        session
    }

    #[test]
    fn avoid_self_forfeit_detects_perpetual_mate_threat() {
        let session = perpetual_mate_threat_session();
        assert_eq!(session.position().side_to_move(), Color::Red);
        assert_eq!(session.cursor(), 7);
        assert!(!session.status().is_over(), "第 7 手后对局应仍在进行");

        let trigger: Move = "h0g2".parse().expect("坐标合法");
        assert!(
            is_self_forfeit(&session, trigger),
            "第三次重复的长杀着法必须被识别为自陷判负"
        );

        let alternative = avoid_self_forfeit(&session, trigger);
        assert!(
            session.position().legal_moves().contains(&alternative),
            "替代着法必须合法"
        );
        assert_ne!(alternative, trigger, "应改走替代而非原自陷着法");
        assert!(
            !is_self_forfeit(&session, alternative),
            "替代着法不能再触发本方判负"
        );

        // 护栏只读取会话，不得改动原局面或写入终局。
        assert_eq!(session.cursor(), 7, "护栏不得改变原会话游标");
        assert!(!session.status().is_over(), "护栏不得把终局写入原会话");
    }

    #[test]
    fn human_perpetual_mate_threat_move_still_forfeits() {
        let mut session = perpetual_mate_threat_session();
        let trigger: Move = "h0g2".parse().expect("坐标合法");
        session.play(trigger).expect("人类该着法应合法落地");

        assert_eq!(
            session.status(),
            Status::Forfeit {
                winner: Color::Black,
                reason: ForfeitReason::PerpetualMateThreat,
            },
            "人类长杀着法应由裁判判红负，护栏不介入"
        );
    }
}
