//! 提示搜索：后台线程、代际取消、按 FEN 缓存与惰性引擎复用。
//!
//! 设计要点：
//! - 搜索在独立线程中进行，[`Play::dispatch`](crate::Play::dispatch) 请求提示后立即返回，
//!   不会阻塞界面。
//! - 每次 [`HintWorker::request`] / [`HintWorker::cancel`] 都会推进 `generation`，与当前值
//!   不一致的结果会被 [`HintWorker::poll`] 丢弃，因此取消、悔棋、重开都不会让旧提示串入。
//! - 引擎在工作线程内**惰性创建一次**并在后续提示间复用，避免重复加载 NNUE。
//! - 结果按局面 FEN 缓存，同一局面重复请求直接命中缓存；缓存条目数有上限。

use std::collections::{HashMap, VecDeque};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use xq_ai::{
    Engine, EngineProfile, LadderConfig, SearchLimits, StrengthLevel, create_ladder_engine_with,
};
use xq_core::{Color, Move, Position};

/// 提示搜索使用的棋力档位：使用最强档，与玩家选择的 AI 档位无关。
pub(crate) const HINT_LEVEL: StrengthLevel = StrengthLevel::L8;
/// 提示搜索的最大深度。
pub(crate) const HINT_DEPTH: u32 = 10;
/// 提示搜索的时间上限（毫秒）。
pub(crate) const HINT_TIME_MS: u64 = 400;
/// 提示缓存的最大条目数；超出后淘汰最旧的一条。
const HINT_CACHE_LIMIT: usize = 64;

/// 一条提示建议。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HintSuggestion {
    /// 建议着法。
    pub(crate) mv: Move,
    /// 标准中文记谱。
    pub(crate) notation: String,
    /// 中文理由。
    pub(crate) reason: String,
    /// 引擎给出的评估分（厘兵，走子方视角）；引擎不提供时为 `None`。
    pub(crate) score_cp: Option<i32>,
}

/// 静默评估的完整结果。
pub(crate) struct EvalResult {
    /// 提示建议，含最佳着法与分数。
    pub(crate) suggestion: HintSuggestion,
    /// 评估对应局面的 FEN。
    pub(crate) fen: String,
    /// 评估时的走子方；`score_cp` 以此方视角。
    pub(crate) side_to_move: Color,
}

/// 请求提示后的即时结果。
pub(crate) enum HintStart {
    /// 命中缓存，直接给出建议。
    Cached(HintSuggestion),
    /// 已派发后台搜索。
    Started,
}

/// 后台任务的用途：手动提示或静默评估。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HintKind {
    /// 用户手动请求的提示。
    Manual,
    /// 局面变化时自动发起的静默评估。
    Eval,
}

/// 一次后台提示任务。
struct HintJob {
    /// 派发时的代际编号。
    generation: u64,
    /// 任务局面的 FEN，作为缓存键。
    fen: String,
    /// 待搜索的局面。
    position: Position,
    /// 任务用途。
    kind: HintKind,
    /// 任务局面的走子方。
    side_to_move: Color,
}

/// 后台线程回传的提示结果。
struct HintOutcome {
    /// 任务派发时的代际编号。
    generation: u64,
    /// 任务局面的 FEN。
    fen: String,
    /// 成功返回建议，失败返回可读原因。
    outcome: Result<HintSuggestion, String>,
    /// 任务用途。
    kind: HintKind,
    /// 任务局面的走子方。
    side_to_move: Color,
}

/// 提示搜索的后台工作线程封装。
pub(crate) struct HintWorker {
    job_tx: Sender<HintJob>,
    result_rx: Receiver<HintOutcome>,
    /// 手动提示的当前代际；用于丢弃过期的搜索结果。
    generation: u64,
    /// 是否有本代手动提示在途。
    pending: bool,
    /// 静默评估的当前代际，与手动提示互不影响。
    eval_generation: u64,
    /// 是否有本代评估在途。
    eval_pending: bool,
    /// 已就绪、等待取走的手动提示结果。
    manual_ready: VecDeque<Result<HintSuggestion, String>>,
    /// 最近一次就绪的评估结果。
    eval_outcome: Option<EvalResult>,
    /// 按局面 FEN 缓存的提示建议。
    cache: HashMap<String, HintSuggestion>,
    /// 缓存插入顺序，用于淘汰最旧条目。
    order: Vec<String>,
}

impl HintWorker {
    /// 使用专业引擎创建 Worker；引擎在首次提示时惰性创建。
    pub(crate) fn new() -> Self {
        Self::spawn(None)
    }

    /// 使用注入的引擎创建 Worker，便于测试或嵌入方替换引擎。
    pub(crate) fn with_engine(engine: Box<dyn Engine>) -> Self {
        Self::spawn(Some(engine))
    }

    fn spawn(ready: Option<Box<dyn Engine>>) -> Self {
        let (job_tx, job_rx) = mpsc::channel::<HintJob>();
        let (result_tx, result_rx) = mpsc::channel::<HintOutcome>();

        // 工作线程持有引擎与两端通道；发送端全部断开后 `recv` 返回错误并退出循环。
        let _worker = thread::spawn(move || {
            let mut engine = ready;
            while let Ok(job) = job_rx.recv() {
                let engine = engine.get_or_insert_with(create_hint_engine);
                let outcome = engine
                    .best_move(&job.position, hint_limits())
                    .map(|mv| HintSuggestion {
                        mv,
                        notation: xq_session::notation::chinese_move(&job.position, mv),
                        reason: crate::play::describe_hint(&job.position, mv),
                        score_cp: engine.last_score().map(xq_ai::Score::centipawns),
                    })
                    .map_err(|err| format!("暂时没有可用提示：{err}"));
                if result_tx
                    .send(HintOutcome {
                        generation: job.generation,
                        fen: job.fen,
                        outcome,
                        kind: job.kind,
                        side_to_move: job.side_to_move,
                    })
                    .is_err()
                {
                    // UI 端已关闭，无需继续。
                    break;
                }
            }
        });

        Self {
            job_tx,
            result_rx,
            generation: 0,
            pending: false,
            eval_generation: 0,
            eval_pending: false,
            manual_ready: VecDeque::new(),
            eval_outcome: None,
            cache: HashMap::new(),
            order: Vec::new(),
        }
    }

    /// 请求当前局面的提示：命中缓存时同步返回，否则派发一次后台搜索。
    pub(crate) fn request(&mut self, position: &Position) -> HintStart {
        let fen = position.to_fen();
        if let Some(suggestion) = self.cache.get(&fen) {
            return HintStart::Cached(suggestion.clone());
        }
        self.generation = self.generation.wrapping_add(1);
        self.pending = true;
        let job = HintJob {
            generation: self.generation,
            fen,
            position: *position,
            kind: HintKind::Manual,
            side_to_move: position.side_to_move(),
        };
        if self.job_tx.send(job).is_err() {
            self.pending = false;
        }
        HintStart::Started
    }

    /// 静默评估当前局面：复用同一引擎与缓存，不改变手动提示的在途状态。
    pub(crate) fn request_eval(&mut self, position: &Position) -> HintStart {
        let fen = position.to_fen();
        if let Some(suggestion) = self.cache.get(&fen) {
            return HintStart::Cached(suggestion.clone());
        }
        self.eval_generation = self.eval_generation.wrapping_add(1);
        self.eval_pending = true;
        self.eval_outcome = None;
        let job = HintJob {
            generation: self.eval_generation,
            fen,
            position: *position,
            kind: HintKind::Eval,
            side_to_move: position.side_to_move(),
        };
        if self.job_tx.send(job).is_err() {
            self.eval_pending = false;
        }
        HintStart::Started
    }

    /// 取消在途提示：推进代际，使正在计算的结果作废。
    pub(crate) fn cancel(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.pending = false;
    }

    /// 取消在途评估：推进评估代际，旧结果不会写入评估字段。
    pub(crate) fn cancel_eval(&mut self) {
        self.eval_generation = self.eval_generation.wrapping_add(1);
        self.eval_pending = false;
        self.eval_outcome = None;
    }

    /// 非阻塞取一次手动提示结果；过期代际的结果会被丢弃。
    pub(crate) fn poll(&mut self) -> Option<Result<HintSuggestion, String>> {
        self.drain();
        self.manual_ready.pop_front()
    }

    /// 非阻塞取一次静默评估结果；过期代际的结果会被丢弃。
    pub(crate) fn poll_eval(&mut self) -> Option<EvalResult> {
        self.drain();
        self.eval_outcome.take()
    }

    /// 当前是否有本代手动提示在途。
    pub(crate) fn is_pending(&self) -> bool {
        self.pending
    }

    /// 当前是否有本代静默评估在途。
    pub(crate) fn is_eval_pending(&self) -> bool {
        self.eval_pending
    }

    /// 排空后台通道：按代际过滤，并把结果分派到各自的就绪队列。
    fn drain(&mut self) {
        loop {
            let result = match self.result_rx.try_recv() {
                Ok(result) => result,
                Err(mpsc::TryRecvError::Empty | mpsc::TryRecvError::Disconnected) => return,
            };
            let current = match result.kind {
                HintKind::Manual => self.generation,
                HintKind::Eval => self.eval_generation,
            };
            if result.generation != current {
                continue;
            }
            match result.kind {
                HintKind::Manual => {
                    self.pending = false;
                    if let Ok(suggestion) = &result.outcome {
                        self.insert_cache(result.fen, suggestion.clone());
                    }
                    self.manual_ready.push_back(result.outcome);
                }
                HintKind::Eval => {
                    self.eval_pending = false;
                    if let Ok(suggestion) = &result.outcome {
                        self.insert_cache(result.fen.clone(), suggestion.clone());
                        self.eval_outcome = Some(EvalResult {
                            suggestion: suggestion.clone(),
                            fen: result.fen,
                            side_to_move: result.side_to_move,
                        });
                    }
                }
            }
        }
    }

    fn insert_cache(&mut self, fen: String, suggestion: HintSuggestion) {
        if self.cache.insert(fen.clone(), suggestion).is_none() {
            self.order.push(fen);
            if self.order.len() > HINT_CACHE_LIMIT
                && let Some(oldest) = self.order.first().cloned()
            {
                self.order.remove(0);
                self.cache.remove(&oldest);
            }
        }
    }
}

/// 提示搜索的固定限制。
fn hint_limits() -> SearchLimits {
    SearchLimits::new(HINT_DEPTH, HINT_TIME_MS)
}

/// 惰性创建一次专业引擎；不可用时返回的引擎会在搜索时报出可读错误。
fn create_hint_engine() -> Box<dyn Engine> {
    let config = LadderConfig::new(EngineProfile::for_level(HINT_LEVEL)).with_limits(hint_limits());
    create_ladder_engine_with(config).0
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    use xq_ai::{EngineError, Score};

    use super::*;

    /// 记录调用次数的假引擎，总是返回首个合法着法。
    struct CountingEngine {
        calls: Arc<AtomicUsize>,
    }

    impl Engine for CountingEngine {
        fn name(&self) -> &'static str {
            "counting"
        }

        fn best_move(
            &mut self,
            position: &Position,
            _limits: SearchLimits,
        ) -> Result<Move, EngineError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            position
                .legal_moves()
                .first()
                .copied()
                .ok_or(EngineError::NoLegalMove)
        }
    }

    fn take(worker: &mut HintWorker) -> Option<Result<HintSuggestion, String>> {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if let Some(result) = worker.poll() {
                return Some(result);
            }
            assert!(Instant::now() < deadline, "等待提示结果超时");
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn take_eval(worker: &mut HintWorker) -> Option<EvalResult> {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if let Some(result) = worker.poll_eval() {
                return Some(result);
            }
            assert!(Instant::now() < deadline, "等待评估结果超时");
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn cache_hit_skips_engine() {
        let calls = Arc::new(AtomicUsize::new(0));
        let mut worker = HintWorker::with_engine(Box::new(CountingEngine {
            calls: Arc::clone(&calls),
        }));
        let position = Position::startpos();

        assert!(matches!(worker.request(&position), HintStart::Started));
        assert!(worker.is_pending());
        assert!(matches!(take(&mut worker), Some(Ok(_))));
        assert!(!worker.is_pending());
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        assert!(matches!(worker.request(&position), HintStart::Cached(_)));
        assert_eq!(calls.load(Ordering::SeqCst), 1, "缓存命中不得再次搜索");
    }

    #[test]
    fn cancel_discards_inflight_result() {
        struct BlockingEngine {
            started: Sender<()>,
            permits: Receiver<()>,
        }

        impl Engine for BlockingEngine {
            fn name(&self) -> &'static str {
                "blocking"
            }

            fn best_move(
                &mut self,
                position: &Position,
                _limits: SearchLimits,
            ) -> Result<Move, EngineError> {
                let _ = self.started.send(());
                let _ = self.permits.recv();
                position
                    .legal_moves()
                    .first()
                    .copied()
                    .ok_or(EngineError::NoLegalMove)
            }
        }

        let (started_tx, started_rx) = mpsc::channel();
        let (permit_tx, permit_rx) = mpsc::channel();
        let mut worker = HintWorker::with_engine(Box::new(BlockingEngine {
            started: started_tx,
            permits: permit_rx,
        }));

        worker.request(&Position::startpos());
        started_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("引擎应开始搜索");

        worker.cancel();
        assert!(!worker.is_pending());

        permit_tx.send(()).expect("测试应能放行引擎");
        let deadline = Instant::now() + Duration::from_millis(300);
        while Instant::now() < deadline {
            assert!(worker.poll().is_none(), "取消后的旧结果必须丢弃");
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// 返回首个合法着法并报告固定评估分的假引擎。
    struct ScoredEngine {
        score: Score,
    }

    impl Engine for ScoredEngine {
        fn name(&self) -> &'static str {
            "scored"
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

        fn last_score(&self) -> Option<Score> {
            Some(self.score)
        }
    }

    #[test]
    fn silent_eval_keeps_hint_pending_false_and_fills_score() {
        let mut worker = HintWorker::with_engine(Box::new(ScoredEngine {
            score: Score::Cp(-42),
        }));
        let position = Position::startpos();

        assert!(matches!(worker.request_eval(&position), HintStart::Started));
        assert!(!worker.is_pending(), "静默评估不得设置提示在途状态");
        assert!(worker.is_eval_pending());
        assert!(worker.poll().is_none(), "静默评估不应产生提示结果");

        let result = take_eval(&mut worker).expect("应收到评估结果");
        assert_eq!(result.suggestion.score_cp, Some(-42));
        assert_eq!(result.fen, position.to_fen());
        assert_eq!(result.side_to_move, position.side_to_move());
        assert!(!worker.is_eval_pending());
        assert!(!worker.is_pending());

        assert!(
            matches!(worker.request(&position), HintStart::Cached(_)),
            "评估结果应写入共享缓存"
        );
    }

    #[test]
    fn cancel_eval_discards_inflight_result() {
        struct BlockingEvalEngine {
            started: Sender<()>,
            permits: Receiver<()>,
        }

        impl Engine for BlockingEvalEngine {
            fn name(&self) -> &'static str {
                "blocking-eval"
            }

            fn best_move(
                &mut self,
                position: &Position,
                _limits: SearchLimits,
            ) -> Result<Move, EngineError> {
                let _ = self.started.send(());
                let _ = self.permits.recv();
                position
                    .legal_moves()
                    .first()
                    .copied()
                    .ok_or(EngineError::NoLegalMove)
            }
        }

        let (started_tx, started_rx) = mpsc::channel();
        let (permit_tx, permit_rx) = mpsc::channel();
        let mut worker = HintWorker::with_engine(Box::new(BlockingEvalEngine {
            started: started_tx,
            permits: permit_rx,
        }));

        worker.request_eval(&Position::startpos());
        started_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("引擎应开始评估");
        worker.cancel_eval();
        assert!(!worker.is_eval_pending());

        permit_tx.send(()).expect("测试应能放行引擎");
        let deadline = Instant::now() + Duration::from_millis(300);
        while Instant::now() < deadline {
            assert!(worker.poll_eval().is_none(), "取消后的旧评估必须丢弃");
            thread::sleep(Duration::from_millis(5));
        }
    }
}
