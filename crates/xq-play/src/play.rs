//! 统一对局门面：把本地、人机与残局驱动收敛为
//! `Command -> Vec<PlayEvent>` 与只读 [`Snapshot`]。
//!
//! 设计要点：
//! - 上层界面只依赖 [`Play`]，无需区分三种驱动的内部状态。
//! - 每次 `dispatch` / `poll` 返回本次产生的事件；界面再调用 [`Play::snapshot`]
//!   获取可渲染的完整快照。
//! - AI 思考在后台线程进行，[`Play::poll`] 非阻塞；取消、悔棋与重开都会让在途
//!   结果作废，不会串入新局。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender};
use std::time::Instant;

use xq_ai::{
    Engine, EngineProfile, LadderConfig, PikafishConfig, SearchLimits, StrengthLevel,
    create_ladder_engine_with,
};
use xq_core::{Color, Move, PieceKind, Position, Status};
use xq_identity::Identity;
use xq_net::{Connection, HostListener, Message};
use xq_session::{
    GameRecord, GameSession, Puzzle, PuzzleOutcome, PuzzleProgress, PuzzleSession, SessionError,
    bundled_puzzles,
};

use crate::ai::{AiError, AiEvent, AiGame, AiWorker};
use crate::clock::{ClockSnapshot, GameClock, TimeControl, ai_budget_ms};
use crate::hint::{HINT_LEVEL, HintStart, HintSuggestion, HintWorker};
use crate::online::{OnlineConfig, OnlineEvent, OnlineGame, OnlineRole, PeerStatus, RequestKind};

/// 对局模式。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Mode {
    /// 本地双人同屏。
    Local,
    /// 人机对战：AI 执 `ai_color`，棋力为 `strength`。
    Ai {
        /// AI 执方。
        ai_color: Color,
        /// 棋力档位。
        strength: StrengthLevel,
    },
    /// 残局挑战：以 `puzzle_id` 指定初始题目。
    Puzzle {
        /// 题目 id。
        puzzle_id: String,
    },
}

/// 创建一局对局所需的配置。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MatchConfig {
    /// 对局模式。
    pub mode: Mode,
    /// 初始局面。
    pub initial: Position,
}

/// 上层下发给 [`Play`] 的统一命令。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    /// 在当前局面落子。
    Move(Move),
    /// 确认当前选择（暂无机型状态，保留给界面）。
    Confirm,
    /// 取消当前操作；人机对局会取消在途思考。
    Cancel,
    /// 悔棋。
    Undo,
    /// 重开。
    Restart,
    /// 复盘跳转到第 `ply` 手。
    Goto(usize),
    /// 复盘到起点。
    First,
    /// 复盘到末尾。
    Last,
    /// 复盘后退一手。
    StepBack,
    /// 复盘前进一手。
    StepForward,
    /// 请求提示（残局模式）。
    Hint,
    /// 按 id 切换残局题。
    SelectPuzzle(String),
    /// 切换到下一道未解残局题。
    NextPuzzle,
    /// 同意对端发来的悔棋或重开请求（房主）。
    AcceptRequest,
    /// 回绝对端发来的悔棋或重开请求（房主）。
    DeclineRequest,
    /// 认输；人机模式由人类方认输，本地模式由当前走子方认输。
    Resign,
    /// 提议和棋；人机模式由 AI 按评估阈值决定，本地模式等待对方接受。
    OfferDraw,
    /// 接受和棋提议。
    AcceptDraw,
    /// 拒绝和棋提议。
    DeclineDraw,
    /// 设置或清除对局时间制；清除时停止计时。
    SetTimeControl(Option<TimeControl>),
    /// 暂停计时（休闲对局）。
    PauseClock,
    /// 继续计时。
    ResumeClock,
    /// 离开当前对局。
    Leave,
}

/// [`Play`] 对外回报的事件。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlayEvent {
    /// 一步着法已落地。
    MoveApplied {
        /// 已落地的着法。
        mv: Move,
        /// 落地后的局面 FEN。
        fen: String,
    },
    /// 着法或操作被拒绝。
    MoveRejected {
        /// 被拒绝的着法；非落子类操作为 `None`。
        mv: Option<Move>,
        /// 可读原因。
        reason: String,
    },
    /// AI 思考状态变化。
    Thinking(bool),
    /// 残局提示。
    Hint {
        /// 起点坐标文本。
        from: String,
        /// 终点坐标文本。
        to: String,
        /// 标准中文记谱；残局题等纯数据提示为 `None`。
        text: Option<String>,
        /// 可读理由；残局题等纯数据提示为 `None`。
        reason: Option<String>,
    },
    /// 残局题已解出。
    Solved,
    /// 对局结束。
    Finished {
        /// 胜方；和棋或未结束为 `None`。
        winner: Option<Color>,
    },
    /// 普通提示信息。
    Message(String),
    /// 错误信息。
    Error(String),
    /// 联机对端状态变化。
    PeerState {
        /// 对端连接状态。
        status: PeerStatus,
        /// 本端角色；匹配期间为 `None`。
        role: Option<OnlineRole>,
        /// 本端执方；匹配期间为 `None`。
        my_color: Option<Color>,
    },
    /// 快速匹配失败。
    MatchFailed(String),
    /// 对端请求悔棋或重开，等待本端确认。
    RequestReceived {
        /// 请求类型。
        kind: RequestKind,
    },
    /// 悔棋已生效。
    UndoApplied {
        /// 悔棋后的局面 FEN。
        fen: String,
    },
    /// 重开已生效。
    Restarted {
        /// 重开后的局面 FEN。
        fen: String,
    },
    /// 有人提议和棋，等待对方决定。
    DrawOffered {
        /// 提议方。
        by: Color,
    },
}

/// 静默评估结果，供评估条与最佳着箭头使用。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EvalSnapshot {
    /// 引擎给出的评估分（厘兵，走子方视角）；引擎不提供分数时为 `None`。
    pub score_cp: Option<i32>,
    /// 评估时的走子方；`score_cp` 以此方视角。
    pub side_to_move: Color,
    /// 推荐的最佳着法。
    pub best_move: Move,
    /// 评估对应的局面 FEN；与当前局面不一致时界面应丢弃。
    pub fen: String,
}

/// 只读对局快照，供界面渲染。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    /// 当前局面。
    pub position: Position,
    /// 当前对局状态。
    pub status: Status,
    /// 完整棋谱文本（可能长于 `cursor`，表示正在复盘）。
    pub moves: Vec<String>,
    /// 已应用的着法数。
    pub cursor: usize,
    /// 当前是否可以落子。
    pub can_move: bool,
    /// AI 是否正在思考。
    pub thinking: bool,
    /// 是否正在后台分析提示。
    pub hint_pending: bool,
    /// 静默评估结果；未请求、失败或无引擎时为 `None`。
    pub eval: Option<EvalSnapshot>,
    /// 是否有静默评估在途。
    pub eval_pending: bool,
    /// 最近一条提示或错误信息。
    pub message: Option<String>,
    /// 人类执方；本地与残局为 `None`。
    pub my_color: Option<Color>,
    /// 人机对局的棋力档位；非人机模式为 `None`。
    pub strength: Option<StrengthLevel>,
    /// 引擎回退说明。
    pub engine_note: Option<String>,
    /// 残局快照；非残局模式为 `None`。
    pub puzzle: Option<PuzzleSnapshot>,
    /// 联机对端状态；非联机模式为 [`PeerStatus::Idle`]。
    pub peer: PeerStatus,
    /// 联机角色；非联机模式为 `None`。
    pub role: Option<OnlineRole>,
    /// 初始局面 FEN，供棋谱展示与导入导出。
    pub initial_fen: String,
    /// 联机客户端是否有在途走子或请求。
    pub pending: bool,
    /// 本端已发出、等待对端答复的请求。
    pub pending_request: Option<RequestKind>,
    /// 对端发来、等待本端答复的请求（仅房主）。
    pub request: Option<RequestKind>,
    /// 局域网房主的监听地址；非房主为 `None`。
    pub local_addr: Option<String>,
    /// 对局计时；未启用时间制时为 `None`。
    pub clock: Option<ClockSnapshot>,
    /// 待处理的提和方；无提议时为 `None`。
    pub draw_offer: Option<Color>,
}

/// 残局列表中的一道题。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PuzzleItem {
    /// 题目 id。
    pub id: String,
    /// 题名。
    pub name: String,
    /// 是否已解出。
    pub solved: bool,
    /// 难度标签。
    pub difficulty: Option<String>,
}

/// 复盘中的一处明显失误。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewMark {
    /// 0-based 着法序号（界面展示时加一）。
    pub ply: usize,
    /// 可读原因，例如 `可能丢子（被吃车）`。
    pub reason: String,
    /// 严重程度。
    pub severity: ReviewSeverity,
    /// 失误方在本手之前应走的中文记谱着法；未分析时为 `None`。
    pub best_move: Option<String>,
}

/// 复盘报告：失误标记与逐手子力差曲线。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewReport {
    /// 失误标记。
    pub marks: Vec<ReviewMark>,
    /// 每手之后的子力差（红方视角，兵=10）；长度等于着法数加一。
    pub curve: Vec<i32>,
}

/// 复盘标记的严重程度。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReviewSeverity {
    /// 严重失误：可能被将杀或直接丢大子。
    Blunder,
    /// 一般失误：丢中等子力。
    Mistake,
}

impl ReviewSeverity {
    /// 中文标签。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Blunder => "严重失误",
            Self::Mistake => "失误",
        }
    }
}

/// 残局模式的完整快照。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PuzzleSnapshot {
    /// 当前题 id。
    pub id: String,
    /// 当前题名。
    pub name: String,
    /// 目标描述。
    pub objective: String,
    /// 已走正确步数。
    pub step: usize,
    /// 参考解法总步数。
    pub total: usize,
    /// 本次作答已使用的提示次数。
    pub hints_used: u32,
    /// 当前题是否已解出。
    pub solved: bool,
    /// 题库列表及完成状态。
    pub items: Vec<PuzzleItem>,
}

/// 对局创建错误。
#[derive(Debug)]
pub enum PlayError {
    /// 会话层错误。
    Session(SessionError),
    /// 其余可读错误。
    Message(String),
}

impl std::fmt::Display for PlayError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Session(err) => write!(f, "会话错误：{err}"),
            Self::Message(message) => write!(f, "{message}"),
        }
    }
}

impl std::error::Error for PlayError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Session(err) => Some(err),
            Self::Message(_) => None,
        }
    }
}

impl From<SessionError> for PlayError {
    fn from(err: SessionError) -> Self {
        Self::Session(err)
    }
}

/// 统一对局门面。
pub struct Play {
    driver: Driver,
    /// 最近一条面向用户的信息。
    message: Option<String>,
    /// 局域网房主的监听地址；仅 [`Play::lan_host`] 提供。
    local_addr: Option<String>,
    /// 对局计时；`None` 表示不限时。
    clock: Option<GameClock>,
    /// 待处理的提和方；无提议时为 `None`。
    draw_offer: Option<Color>,
    /// 本地/人机模式的提示搜索；残局与联机为 `None`。
    hint: Option<HintWorker>,
    /// 最近的静默评估结果；不参与提示事件。
    eval: Option<EvalSnapshot>,
    /// 最近一次评估请求对应的 FEN；用于同一局面去重。
    eval_request_fen: Option<String>,
}

/// 内部驱动：三种模式各自持有所需状态。
enum Driver {
    /// 本地双人。
    Local(Box<GameSession>),
    /// 人机对战。
    Ai {
        game: Box<AiGame>,
        /// 引擎回退说明。
        note: Option<String>,
    },
    /// 残局挑战。
    Puzzle(Box<PuzzleDriver>),
    /// 联机对局。
    Online(Box<OnlineGame>),
}

/// 残局驱动：作答会话 + 展示会话 + 闯关进度。
struct PuzzleDriver {
    /// 作答会话，负责校验与提示。
    session: PuzzleSession,
    /// 与作答同步的对局会话，用于棋谱、游标与快照。
    display: GameSession,
    /// 闯关进度。
    progress: PuzzleProgress,
    /// 进度保存路径；`None` 表示不持久化。
    progress_path: Option<PathBuf>,
}

impl Play {
    /// 由配置创建本地或人机对局。
    ///
    /// 人机对局按模式中的棋力档位构造 [`LadderConfig`] 并委托 [`Play::new_configured`]；
    /// 不可用时回退，回退原因记录在快照的 `engine_note` 中。若开局即轮到 AI，
    /// 构造后立即开始思考。
    pub fn new(config: MatchConfig) -> Result<Self, PlayError> {
        let level = match &config.mode {
            Mode::Ai { strength, .. } => *strength,
            Mode::Local | Mode::Puzzle { .. } => StrengthLevel::L5,
        };
        Self::new_configured(config, LadderConfig::new(EngineProfile::for_level(level)))
    }

    /// 使用完整 [`LadderConfig`] 创建本地或人机对局。
    ///
    /// 人机分支会以模式中的 `strength` 覆盖配置档位，避免调用方档位与模式不一致；
    /// 自定义搜索上限仍取自 `ladder.limits()`。若开局即轮到 AI，构造后立即开始思考。
    pub fn new_configured(
        config: MatchConfig,
        mut ladder: LadderConfig,
    ) -> Result<Self, PlayError> {
        let driver = match config.mode {
            Mode::Local => Driver::Local(Box::new(GameSession::new(config.initial))),
            Mode::Ai { ai_color, strength } => {
                ladder.profile.level = strength;
                let (mut game, note) =
                    AiGame::new_preferred_config(config.initial, ai_color, ladder);
                game.start_ai_if_needed();
                Driver::Ai {
                    game: Box::new(game),
                    note,
                }
            }
            Mode::Puzzle { .. } => {
                return Err(PlayError::Message(
                    "残局对局请使用 `Play::new_puzzle` 创建".to_string(),
                ));
            }
        };
        Ok(Self {
            driver,
            message: None,
            local_addr: None,
            clock: None,
            draw_offer: None,
            hint: Some(HintWorker::new()),
            eval: None,
            eval_request_fen: None,
        })
    }

    /// 使用注入的 Worker 创建人机对局，便于测试替换为假引擎。
    ///
    /// 与 [`AiGame::with_worker`] 一致，构造后不会自动开始思考；首次调用
    /// [`Play::poll`] 时会按需启动。
    pub fn new_with_worker(
        initial: Position,
        ai_color: Color,
        note: Option<String>,
        worker: AiWorker,
    ) -> Result<Self, PlayError> {
        Ok(Self {
            driver: Driver::Ai {
                game: Box::new(AiGame::with_worker(initial, ai_color, worker)),
                note,
            },
            message: None,
            local_addr: None,
            clock: None,
            draw_offer: None,
            hint: Some(HintWorker::new()),
            eval: None,
            eval_request_fen: None,
        })
    }

    /// 创建残局对局。
    ///
    /// `puzzle_id` 为 `None` 时按进度选择第一道未解题目；`progress_path` 为 `None`
    /// 时不做持久化。
    pub fn new_puzzle(
        puzzle_id: Option<&str>,
        progress: PuzzleProgress,
        progress_path: Option<PathBuf>,
    ) -> Result<Self, PlayError> {
        let puzzle = find_puzzle(puzzle_id, &progress)?;
        Ok(Self {
            driver: Driver::Puzzle(Box::new(PuzzleDriver::new(
                puzzle,
                progress,
                progress_path,
            )?)),
            message: None,
            local_addr: None,
            clock: None,
            draw_offer: None,
            hint: None,
            eval: None,
            eval_request_fen: None,
        })
    }

    /// 残局便捷构造：按路径 best-effort 读取进度后创建残局对局。
    ///
    /// 进度文件缺失按空进度处理；读取或解析失败同样回退为空进度，并把可读原因
    /// 记入首条 message。这样调用方无需直接依赖进度类型。
    pub fn new_puzzle_with_path(
        puzzle_id: Option<&str>,
        progress_path: Option<PathBuf>,
    ) -> Result<Self, PlayError> {
        let mut load_error = None;
        let progress = match progress_path.as_deref() {
            Some(path) => match PuzzleProgress::load(path) {
                Ok(progress) => progress,
                Err(err) => {
                    load_error = Some(format!("读取残局进度失败，已按空进度继续：{err}"));
                    // 损坏的进度文件先改名保留，避免下一次保存把它直接覆盖，
                    // 给用户留出人工排查/恢复的机会。
                    let backup = progress_backup_path(path);
                    let _ = fs::remove_file(&backup);
                    let _ = fs::rename(path, &backup);
                    PuzzleProgress::default()
                }
            },
            None => PuzzleProgress::default(),
        };
        let mut play = Self::new_puzzle(puzzle_id, progress, progress_path)?;
        if let Some(message) = load_error {
            play.message = Some(message);
        }
        Ok(play)
    }

    /// 房主侧联机对局：后台线程等待客户端接入并完成握手。
    #[must_use]
    pub fn online_host(listener: HostListener, initial_fen: String, name: Option<String>) -> Self {
        Self {
            driver: Driver::Online(Box::new(OnlineGame::host(listener, initial_fen, name))),
            message: None,
            local_addr: None,
            clock: None,
            draw_offer: None,
            hint: None,
            eval: None,
            eval_request_fen: None,
        }
    }

    /// 客户端侧联机对局：后台线程完成握手并读取开局局面。
    #[must_use]
    pub fn online_client(conn: Connection, name: Option<String>) -> Self {
        Self {
            driver: Driver::Online(Box::new(OnlineGame::client(conn, name))),
            message: None,
            local_addr: None,
            clock: None,
            draw_offer: None,
            hint: None,
            eval: None,
            eval_request_fen: None,
        }
    }

    /// 局域网房主便捷构造：同步绑定端口后委托 [`Play::online_host`]。
    ///
    /// 绑定失败（例如端口被占用）返回 [`PlayError`]；成功时快照的 `local_addr`
    /// 给出实际监听地址，便于在界面上展示。
    pub fn lan_host(
        port: u16,
        initial_fen: String,
        name: Option<String>,
    ) -> Result<Self, PlayError> {
        let listener = HostListener::bind(("0.0.0.0", port))
            .map_err(|err| PlayError::Message(format!("无法监听端口 {port}：{err}")))?;
        let local_addr = listener.local_addr().ok().map(|addr| addr.to_string());
        let mut play = Self::online_host(listener, initial_fen, name);
        play.local_addr = local_addr;
        Ok(play)
    }

    /// 局域网客户端便捷构造：后台连接房主，构造过程不阻塞界面。
    ///
    /// 连接失败时由后台线程上报匹配失败与断线事件，快照随 `poll` 变为
    /// [`PeerStatus::Disconnected`]。
    #[must_use]
    pub fn lan_join(addr: String, name: Option<String>) -> Self {
        Self {
            driver: Driver::Online(Box::new(OnlineGame::lan_client(addr, name))),
            message: None,
            local_addr: None,
            clock: None,
            draw_offer: None,
            hint: None,
            eval: None,
            eval_request_fen: None,
        }
    }

    /// 由注入通道构造联机对局，不启动网络线程，供测试使用。
    #[must_use]
    pub fn online_with_channels(
        role: OnlineRole,
        my_color: Color,
        events: Receiver<OnlineEvent>,
        outbox: Sender<Message>,
    ) -> Self {
        Self::online_with_channels_config(role, my_color, events, outbox, OnlineConfig::default())
    }

    /// 由注入通道与心跳配置构造联机对局，不启动网络线程，供测试使用。
    #[must_use]
    pub fn online_with_channels_config(
        role: OnlineRole,
        my_color: Color,
        events: Receiver<OnlineEvent>,
        outbox: Sender<Message>,
        config: OnlineConfig,
    ) -> Self {
        Self {
            driver: Driver::Online(Box::new(OnlineGame::with_channels_config(
                role, my_color, events, outbox, config,
            ))),
            message: None,
            local_addr: None,
            clock: None,
            draw_offer: None,
            hint: None,
            eval: None,
            eval_request_fen: None,
        }
    }

    /// 通过匹配服务快速匹配；匹配期间快照的 `peer` 为 [`PeerStatus::Matching`]。
    ///
    /// 匹配成功后由 hub 中继字节，房主无需公网可达。
    #[must_use]
    pub fn start_quick_match(hub_addr: String, name: Option<String>) -> Self {
        Self {
            driver: Driver::Online(Box::new(OnlineGame::quick_match(hub_addr, name))),
            message: None,
            local_addr: None,
            clock: None,
            draw_offer: None,
            hint: None,
            eval: None,
            eval_request_fen: None,
        }
    }

    /// 通过匹配服务快速匹配，并用设备身份完成握手前签名认证。
    #[must_use]
    pub fn start_quick_match_authenticated(
        hub_addr: String,
        name: Option<String>,
        identity: Identity,
    ) -> Self {
        Self {
            driver: Driver::Online(Box::new(OnlineGame::quick_match_authenticated(
                hub_addr, name, identity,
            ))),
            message: None,
            local_addr: None,
            clock: None,
            draw_offer: None,
            hint: None,
            eval: None,
            eval_request_fen: None,
        }
    }

    /// 以一条已配对的中继连接开始对局。
    #[must_use]
    pub fn online_relay(
        conn: Connection,
        role: OnlineRole,
        name: Option<String>,
        identity: Option<Identity>,
    ) -> Self {
        Self {
            driver: Driver::Online(Box::new(OnlineGame::relay_peer(conn, role, name, identity))),
            message: None,
            local_addr: None,
            clock: None,
            draw_offer: None,
            hint: None,
            eval: None,
            eval_request_fen: None,
        }
    }

    /// 下发命令并返回本次产生的事件。
    pub fn dispatch(&mut self, cmd: Command) -> Vec<PlayEvent> {
        if let Some(events) = self.dispatch_rules(&cmd) {
            self.record_events(&events);
            return events;
        }
        if let Some(events) = self.dispatch_hint(&cmd) {
            self.record_events(&events);
            return events;
        }
        self.cancel_hint_if_invalidated(&cmd);
        self.sync_ai_budget();
        let restarting = matches!(cmd, Command::Restart);
        // 悔棋后实际走子方可能变化，需要把计时切回正确的行棋方。
        let resync_clock = matches!(cmd, Command::Undo);
        let now = Instant::now();
        let events = match &mut self.driver {
            Driver::Local(session) => dispatch_local(session, cmd),
            Driver::Ai { game, .. } => dispatch_ai(game, cmd),
            Driver::Puzzle(puzzle) => dispatch_puzzle(puzzle, cmd),
            Driver::Online(online) => dispatch_online(online, cmd),
        };
        self.after_dispatch(events, restarting, resync_clock, now)
    }

    /// 处理本地/人机模式的提示命令：在途时取消，否则查缓存或派发后台搜索。
    ///
    /// 返回 `None` 表示当前驱动没有异步提示（残局与联机由各自驱动处理）。
    fn dispatch_hint(&mut self, cmd: &Command) -> Option<Vec<PlayEvent>> {
        if !matches!(cmd, Command::Hint) {
            return None;
        }
        let (position, status, thinking) = match &self.driver {
            Driver::Local(session) => (session.position(), session.status(), false),
            Driver::Ai { game, .. } => (
                game.session().position(),
                game.session().status(),
                game.is_thinking(),
            ),
            Driver::Puzzle(_) | Driver::Online(_) => return None,
        };
        let worker = self.hint.as_mut()?;
        if worker.is_pending() {
            worker.cancel();
            return Some(vec![PlayEvent::Message("已取消提示".to_string())]);
        }
        if status.is_over() {
            return Some(vec![PlayEvent::Message(
                "对局已结束，没有可用提示".to_string(),
            )]);
        }
        if thinking {
            return Some(vec![PlayEvent::Message(
                "AI 思考中，暂不提供提示".to_string(),
            )]);
        }
        Some(match worker.request(&position) {
            HintStart::Cached(suggestion) => vec![hint_event(suggestion)],
            HintStart::Started => Vec::new(),
        })
    }

    /// 局面发生变化或在途操作会失效时取消提示与评估，避免旧结果落入新局面。
    fn cancel_hint_if_invalidated(&mut self, cmd: &Command) {
        let invalidates = matches!(
            cmd,
            Command::Move(_)
                | Command::Undo
                | Command::Restart
                | Command::Goto(_)
                | Command::First
                | Command::Last
                | Command::StepBack
                | Command::StepForward
                | Command::Leave
        );
        if invalidates {
            if let Some(hint) = self.hint.as_mut() {
                hint.cancel();
                hint.cancel_eval();
            }
            self.eval = None;
            self.eval_request_fen = None;
        }
    }

    /// 静默评估当前局面：复用提示 Worker 与缓存，结果只写入 `eval`。
    ///
    /// 不设置 `hint_pending`，也不产生任何提示事件；失败或无引擎时保持为空。
    pub fn request_eval(&mut self) {
        let (position, status, thinking) = match &self.driver {
            Driver::Local(session) => (session.position(), session.status(), false),
            Driver::Ai { game, .. } => (
                game.session().position(),
                game.session().status(),
                game.is_thinking(),
            ),
            Driver::Puzzle(_) | Driver::Online(_) => return,
        };
        if status.is_over() || thinking {
            self.cancel_eval();
            return;
        }
        let fen = position.to_fen();
        if self.eval_request_fen.as_deref() == Some(fen.as_str()) {
            return;
        }
        self.eval_request_fen = Some(fen.clone());
        self.eval = None;
        let start = {
            let Some(worker) = self.hint.as_mut() else {
                return;
            };
            worker.request_eval(&position)
        };
        if let HintStart::Cached(suggestion) = start {
            self.eval = Some(EvalSnapshot {
                score_cp: suggestion.score_cp,
                side_to_move: position.side_to_move(),
                best_move: suggestion.mv,
                fen,
            });
        }
    }

    /// 取消在途静默评估并清空结果。
    pub fn cancel_eval(&mut self) {
        if let Some(worker) = self.hint.as_mut() {
            worker.cancel_eval();
        }
        self.eval = None;
        self.eval_request_fen = None;
    }

    /// 注入提示搜索使用的引擎，便于测试或嵌入方替换为自定义引擎。
    pub fn set_hint_engine(&mut self, engine: Box<dyn xq_ai::Engine>) {
        self.hint = Some(HintWorker::with_engine(engine));
        self.eval = None;
        self.eval_request_fen = None;
    }

    /// 非阻塞取回静默评估结果；过期代际的结果已由 Worker 丢弃。
    fn poll_eval_results(&mut self) {
        let Some(worker) = self.hint.as_mut() else {
            return;
        };
        while let Some(result) = worker.poll_eval() {
            self.eval = Some(EvalSnapshot {
                score_cp: result.suggestion.score_cp,
                side_to_move: result.side_to_move,
                best_move: result.suggestion.mv,
                fen: result.fen,
            });
        }
    }

    /// 非阻塞排空 AI 事件并自动续回合；非人机模式返回空列表。
    pub fn poll(&mut self) -> Vec<PlayEvent> {
        let now = Instant::now();
        let mut events = Vec::new();
        // 引擎故障导致对局停摆时冻结计时，避免 AI 在等待重连期间被判超时。
        let engine_paused = self.ai_paused();
        if engine_paused && let Some(clock) = self.clock.as_mut() {
            clock.hold(now);
        }
        let timed_out = if self.is_game_over() || engine_paused {
            None
        } else if matches!(self.driver, Driver::Local(_) | Driver::Ai { .. }) {
            self.clock
                .as_mut()
                .and_then(|clock| clock.apply_elapsed(now))
        } else {
            None
        };
        if let Some(side) = timed_out {
            events.extend(self.timeout_events(side, now));
            self.record_events(&events);
            return events;
        }
        self.sync_ai_budget();
        let driver_events = match &mut self.driver {
            Driver::Ai { game, .. } => poll_ai(game),
            Driver::Online(online) => poll_online(online),
            Driver::Local(_) | Driver::Puzzle(_) => Vec::new(),
        };
        events.extend(driver_events);
        events.extend(poll_hint(&mut self.hint));
        self.poll_eval_results();
        self.after_dispatch(events, false, false, now)
    }

    /// 局中重连专业引擎；保持棋谱与游标不变。
    ///
    /// 仅人机模式可用；新引擎仍不可用时返回可读错误并保持暂停，不会退回弱引擎。
    pub fn reconnect_ai(&mut self, mut config: PikafishConfig) -> Result<(), PlayError> {
        let Driver::Ai { game, note } = &mut self.driver else {
            return Err(PlayError::Message("当前不是人机对局".to_string()));
        };
        let level = game.strength();
        let limits = game.limits();
        config.skill = Some(level.skill());
        let mut ladder = LadderConfig::new(EngineProfile::for_level(level));
        ladder.pikafish = config;
        ladder.limits = Some(limits);
        let (engine, reason) = create_ladder_engine_with(ladder);
        if engine.name() == "unavailable" {
            *note = reason;
            return Err(PlayError::Message(
                note.clone().unwrap_or_else(|| "专业引擎不可用".to_string()),
            ));
        }
        game.replace_worker(AiWorker::with_engine_strength_limits(engine, level, limits));
        self.eval = None;
        self.eval_request_fen = None;
        *note = None;
        // 重连成功即恢复对局，丢弃停摆期间不应用计的时长。
        if let Some(clock) = self.clock.as_mut() {
            clock.hold(Instant::now());
        }
        Ok(())
    }

    /// 是否因引擎故障暂停（人机模式）。
    #[must_use]
    pub fn ai_paused(&self) -> bool {
        matches!(&self.driver, Driver::Ai { game, .. } if game.is_paused())
    }

    /// 人机模式下引擎进程是否仍存活；非人机对局返回 `None`。
    #[must_use]
    pub fn engine_alive(&self) -> Option<bool> {
        match &self.driver {
            Driver::Ai { game, .. } => Some(game.is_engine_alive()),
            Driver::Local(_) | Driver::Puzzle(_) | Driver::Online(_) => None,
        }
    }

    /// 设置或清除时间制；设置后从当前走子方开始计时。
    ///
    /// 对局已结束时只保留时间显示，不启动计时，避免终局后又被判定超时。
    pub fn set_time_control(&mut self, control: Option<TimeControl>) {
        let over = self.is_game_over();
        let now = Instant::now();
        self.clock = control.map(|control| GameClock::new(control, self.current_side(), now));
        if over && let Some(clock) = self.clock.as_mut() {
            clock.pause(now);
        }
        self.draw_offer = None;
    }

    /// 按已有时间制与双方剩余毫秒恢复计时，并从当前走子方继续。
    ///
    /// `control` 为 `None` 时清除计时。恢复后同步 AI 本步思考预算。
    /// 对局已结束时只恢复剩余时间，不启动计时。
    pub fn restore_clock(&mut self, control: Option<TimeControl>, red_ms: u64, black_ms: u64) {
        let over = self.is_game_over();
        let now = Instant::now();
        let side = self.current_side();
        self.clock =
            control.map(|control| GameClock::restore(control, red_ms, black_ms, side, now));
        if over && let Some(clock) = self.clock.as_mut() {
            clock.pause(now);
        }
        self.draw_offer = None;
        self.sync_ai_budget();
    }

    /// 若轮到 AI 且对局未结束，则开始一次思考；非人机模式不做事。
    pub fn start_ai_if_needed(&mut self) {
        if let Driver::Ai { game, .. } = &mut self.driver {
            game.start_ai_if_needed();
        }
    }

    /// 当前计时快照。
    #[must_use]
    pub fn clock_snapshot(&self) -> Option<ClockSnapshot> {
        self.clock
            .as_ref()
            .map(|clock| clock.snapshot(Instant::now()))
    }

    /// 当前走子方（读取当前局面，不做合法重放）。
    fn current_side(&self) -> Color {
        match &self.driver {
            Driver::Local(session) => session.position().side_to_move(),
            Driver::Ai { game, .. } => game.session().position().side_to_move(),
            Driver::Puzzle(puzzle) => puzzle.session.position().side_to_move(),
            Driver::Online(online) => online.session().position().side_to_move(),
        }
    }

    /// 当前局面或会话声明是否已终局。
    fn is_game_over(&self) -> bool {
        match &self.driver {
            Driver::Local(session) => session.status().is_over(),
            Driver::Ai { game, .. } => game.session().status().is_over(),
            Driver::Puzzle(puzzle) => puzzle.session.position().status().is_over(),
            Driver::Online(online) => online.session().status().is_over(),
        }
    }

    /// 开关开局库（仅测试用）。
    #[cfg(test)]
    pub fn set_book_enabled(&mut self, enabled: bool) {
        if let Driver::Ai { game, .. } = &mut self.driver {
            game.set_book_enabled(enabled);
        }
    }

    /// 按剩余时间为 AI 设置本步预算。
    fn sync_ai_budget(&mut self) {
        let Driver::Ai { game, .. } = &mut self.driver else {
            return;
        };
        let Some(clock) = &self.clock else {
            game.set_time_budget(None);
            return;
        };
        let ai = game.ai_color();
        let base = game.limits().time_ms;
        let remaining = clock.remaining(ai);
        let mut budget = ai_budget_ms(remaining, clock.control().increment_ms, base);
        // 已知必胜基本残局：临时提高预算，确保完成收束而不是在优势中徘徊。
        if is_endgame_conversion(&game.session().position(), ai) {
            let cap = remaining.saturating_sub(50).max(50);
            budget = budget.max(base.saturating_mul(2)).min(cap);
        }
        game.set_time_budget(Some(budget));
    }

    /// 处理不依赖具体驱动的规则命令；返回 `None` 表示继续常规分发。
    fn dispatch_rules(&mut self, cmd: &Command) -> Option<Vec<PlayEvent>> {
        let now = Instant::now();
        match cmd {
            Command::Resign => Some(self.resign_events(now)),
            Command::OfferDraw => Some(self.offer_draw_events(now)),
            Command::AcceptDraw => Some(self.accept_draw_events(now)),
            Command::DeclineDraw => Some(self.decline_draw_events()),
            Command::SetTimeControl(control) => {
                self.set_time_control(*control);
                Some(vec![PlayEvent::Message(if control.is_some() {
                    "已启用对局计时".to_string()
                } else {
                    "已关闭对局计时".to_string()
                })])
            }
            Command::PauseClock => {
                let paused = self
                    .clock
                    .as_mut()
                    .is_some_and(|clock| clock.snapshot(now).active.is_some());
                if paused && let Some(clock) = self.clock.as_mut() {
                    clock.pause(now);
                }
                Some(vec![PlayEvent::Message(if paused {
                    "已暂停计时".to_string()
                } else {
                    "当前没有运行中的计时".to_string()
                })])
            }
            Command::ResumeClock => {
                let running = self
                    .clock
                    .as_ref()
                    .is_some_and(|clock| clock.snapshot(now).active.is_some());
                let can_resume = !running
                    && self.clock.is_some()
                    && !matches!(self.driver, Driver::Puzzle(_) | Driver::Online(_))
                    && self
                        .clock
                        .as_ref()
                        .is_some_and(|clock| clock.remaining(self.current_side()) > 0);
                if can_resume {
                    let side = self.current_side();
                    if let Some(clock) = self.clock.as_mut() {
                        clock.resume(side, now);
                    }
                }
                Some(vec![PlayEvent::Message(if can_resume {
                    "已继续计时".to_string()
                } else {
                    "当前无法继续计时".to_string()
                })])
            }
            _ => None,
        }
    }

    /// 分发后统一处理钟表、提和与重开。
    fn after_dispatch(
        &mut self,
        mut events: Vec<PlayEvent>,
        restarting: bool,
        resync_clock: bool,
        now: Instant,
    ) -> Vec<PlayEvent> {
        if resync_clock {
            // 悔棋后行棋方可能改变：先结算旧计时段，再把计时切到当前走子方。
            let side = self.current_side();
            let over = self.is_game_over();
            if let Some(clock) = self.clock.as_mut() {
                clock.pause(now);
                if !over {
                    clock.resume(side, now);
                }
            }
        }
        if events
            .iter()
            .any(|event| matches!(event, PlayEvent::MoveApplied { .. }))
        {
            self.draw_offer = None;
            let mover = self.current_side().opposite();
            // 该手已产生终局（将死/困毙/判和）时，以棋盘结果为准，避免同一手
            // 既报胜利又报超时；同时仍要停表。
            let terminal = events
                .iter()
                .any(|event| matches!(event, PlayEvent::Finished { .. }));
            let timed_out = if terminal {
                if let Some(clock) = self.clock.as_mut() {
                    clock.pause(now);
                }
                None
            } else {
                self.clock
                    .as_mut()
                    .and_then(|clock| clock.on_move(mover, now))
            };
            if let Some(side) = timed_out {
                events.extend(self.timeout_events(side, now));
            }
        }
        if restarting {
            self.draw_offer = None;
            let side = self.current_side();
            if let Some(clock) = self.clock.as_mut() {
                clock.restart(side, now);
            }
            self.sync_ai_budget();
        }
        // 将死/困毙/自然限着等由局面判定的终局也要停表，否则终局后仍会流逝
        // 时间并可能被判成超时。
        if events
            .iter()
            .any(|event| matches!(event, PlayEvent::Finished { .. }))
            && let Some(clock) = self.clock.as_mut()
        {
            clock.pause(now);
        }
        self.record_events(&events);
        events
    }

    /// 认输：人机由人类方认输，本地由当前走子方认输。
    fn resign_events(&mut self, _now: Instant) -> Vec<PlayEvent> {
        let outcome = match &mut self.driver {
            Driver::Ai { game, .. } => {
                if game.session().status().is_over() {
                    None
                } else {
                    let human = game.ai_color().opposite();
                    game.resign(human);
                    Some((Some(human.opposite()), "你已认输".to_string()))
                }
            }
            Driver::Local(session) => {
                let side = session.position().side_to_move();
                session
                    .resign(side)
                    .then(|| (Some(side.opposite()), format!("{}认输", side_name(side))))
            }
            Driver::Puzzle(_) | Driver::Online(_) => {
                return vec![PlayEvent::Message("当前模式不支持认输".to_string())];
            }
        };
        match outcome {
            Some((winner, text)) => self.finish_events(winner, &text),
            None => vec![PlayEvent::Message("对局已结束".to_string())],
        }
    }

    /// 提和：人机立即按评估阈值决定，本地等待对方接受。
    fn offer_draw_events(&mut self, _now: Instant) -> Vec<PlayEvent> {
        match &mut self.driver {
            Driver::Ai { game, .. } => {
                if game.session().status().is_over() {
                    return vec![PlayEvent::Message("对局已结束".to_string())];
                }
                let ai = game.ai_color();
                if !draw_is_acceptable(&game.session().position(), ai) {
                    return vec![PlayEvent::Message(
                        "AI 拒绝和棋：它认为局面仍可争取".to_string(),
                    )];
                }
                game.agree_draw();
            }
            Driver::Local(session) => {
                if self.draw_offer.is_some() {
                    return vec![PlayEvent::Message("已有一个待处理的和棋提议".to_string())];
                }
                if session.status().is_over() {
                    return vec![PlayEvent::Message("对局已结束".to_string())];
                }
                let by = session.position().side_to_move();
                self.draw_offer = Some(by);
                return vec![
                    PlayEvent::DrawOffered { by },
                    PlayEvent::Message(format!("{}提议和棋，等待对方接受", side_name(by))),
                ];
            }
            Driver::Puzzle(_) | Driver::Online(_) => {
                return vec![PlayEvent::Message("当前模式不支持提和".to_string())];
            }
        }
        self.finish_events(None, "AI 接受和棋")
    }

    /// 接受和棋提议。
    fn accept_draw_events(&mut self, _now: Instant) -> Vec<PlayEvent> {
        if self.draw_offer.take().is_none() {
            return vec![PlayEvent::Message("当前没有待处理的和棋提议".to_string())];
        }
        let accepted = match &mut self.driver {
            Driver::Local(session) => session.agree_draw(),
            _ => false,
        };
        if accepted {
            self.finish_events(None, "双方同意和棋")
        } else {
            vec![PlayEvent::Message("对局已结束".to_string())]
        }
    }

    /// 拒绝和棋提议。
    fn decline_draw_events(&mut self) -> Vec<PlayEvent> {
        if self.draw_offer.take().is_some() {
            vec![PlayEvent::Message("已拒绝和棋提议".to_string())]
        } else {
            vec![PlayEvent::Message("当前没有待处理的和棋提议".to_string())]
        }
    }

    /// 超时处理：写入终局并停止计时。
    fn timeout_events(&mut self, side: Color, now: Instant) -> Vec<PlayEvent> {
        match &mut self.driver {
            Driver::Ai { game, .. } => {
                game.declare_timeout(side);
            }
            Driver::Local(session) => {
                session.declare_timeout(side);
            }
            Driver::Puzzle(_) | Driver::Online(_) => {}
        }
        if let Some(clock) = self.clock.as_mut() {
            clock.pause(now);
        }
        self.draw_offer = None;
        self.finish_events(
            Some(side.opposite()),
            &format!("{}超时，对局结束", side_name(side)),
        )
    }

    /// 构造终局事件。
    fn finish_events(&mut self, winner: Option<Color>, text: &str) -> Vec<PlayEvent> {
        self.draw_offer = None;
        if let Some(clock) = self.clock.as_mut() {
            clock.pause(Instant::now());
        }
        // 终局事件先发，原因文本随后，界面最终显示的是「红方认输」等具体原因。
        vec![
            PlayEvent::Finished { winner },
            PlayEvent::Message(text.to_string()),
        ]
    }

    /// 当前对局快照。
    #[must_use]
    pub fn snapshot(&self) -> Snapshot {
        match &self.driver {
            Driver::Local(session) => Snapshot {
                position: session.position(),
                status: session.status(),
                moves: session.record().moves.clone(),
                cursor: session.cursor(),
                // 本地双人：轮到任何一方都可落子；对局结束后禁止继续落子。
                can_move: !session.status().is_over(),
                thinking: false,
                hint_pending: self.hint.as_ref().is_some_and(HintWorker::is_pending),
                eval: self.eval.clone(),
                eval_pending: self.hint.as_ref().is_some_and(HintWorker::is_eval_pending),
                message: self.message.clone(),
                my_color: None,
                strength: None,
                engine_note: None,
                puzzle: None,
                peer: PeerStatus::Idle,
                role: None,
                initial_fen: session.record().initial_fen.clone(),
                pending: false,
                pending_request: None,
                request: None,
                local_addr: self.local_addr.clone(),
                clock: self.clock_snapshot(),
                draw_offer: self.draw_offer,
            },
            Driver::Ai { game, note } => {
                let session = game.session();
                Snapshot {
                    position: session.position(),
                    status: session.status(),
                    moves: session.record().moves.clone(),
                    cursor: session.cursor(),
                    can_move: !game.is_thinking()
                        && !game.is_left()
                        && !session.status().is_over()
                        && session.position().side_to_move() != game.ai_color(),
                    thinking: game.is_thinking(),
                    hint_pending: self.hint.as_ref().is_some_and(HintWorker::is_pending),
                    eval: self.eval.clone(),
                    eval_pending: self.hint.as_ref().is_some_and(HintWorker::is_eval_pending),
                    message: self.message.clone(),
                    my_color: Some(game.ai_color().opposite()),
                    strength: Some(game.strength()),
                    engine_note: note.clone(),
                    puzzle: None,
                    peer: PeerStatus::Idle,
                    role: None,
                    initial_fen: session.record().initial_fen.clone(),
                    pending: false,
                    pending_request: None,
                    request: None,
                    local_addr: self.local_addr.clone(),
                    clock: self.clock_snapshot(),
                    draw_offer: self.draw_offer,
                }
            }
            Driver::Puzzle(puzzle) => Snapshot {
                position: puzzle.session.position(),
                status: puzzle.session.position().status(),
                moves: puzzle.display.record().moves.clone(),
                cursor: puzzle.display.cursor(),
                can_move: !puzzle.solved(),
                thinking: false,
                hint_pending: false,
                eval: None,
                eval_pending: false,
                message: self.message.clone(),
                my_color: None,
                strength: None,
                engine_note: None,
                puzzle: Some(puzzle.snapshot()),
                peer: PeerStatus::Idle,
                role: None,
                initial_fen: puzzle.display.record().initial_fen.clone(),
                pending: false,
                pending_request: None,
                request: None,
                local_addr: self.local_addr.clone(),
                clock: self.clock_snapshot(),
                draw_offer: self.draw_offer,
            },
            Driver::Online(online) => {
                online_snapshot(online, self.message.clone(), self.local_addr.clone())
            }
        }
    }

    /// 残局闯关进度；非残局模式返回 `None`。
    #[must_use]
    pub fn progress(&self) -> Option<&PuzzleProgress> {
        match &self.driver {
            Driver::Puzzle(puzzle) => Some(&puzzle.progress),
            Driver::Local(_) | Driver::Ai { .. } | Driver::Online(_) => None,
        }
    }

    /// 导出当前棋谱文本。
    #[must_use]
    pub fn export_text(&self) -> String {
        match &self.driver {
            Driver::Local(session) => session.export_text(),
            Driver::Ai { game, .. } => game.session().export_text(),
            Driver::Puzzle(puzzle) => puzzle.display.export_text(),
            Driver::Online(online) => online.session().export_text(),
        }
    }

    /// 从文本导入棋谱；成功后切换为本地驱动。
    pub fn import_text(&mut self, text: &str) -> Result<(), PlayError> {
        let record = GameRecord::import_text(text)?;
        let session = GameSession::from_record(record)?;
        self.driver = Driver::Local(Box::new(session));
        if let Some(hint) = self.hint.as_mut() {
            hint.cancel();
            hint.cancel_eval();
        }
        self.eval = None;
        self.eval_request_fen = None;
        self.local_addr = None;
        // 导入的是复盘棋谱，不应沿用上一局的计时或待处理提和。
        self.clock = None;
        self.draw_offer = None;
        self.message = Some("已导入棋谱，切换为本地复盘".to_string());
        Ok(())
    }

    /// 从棋谱文本按当前驱动模式载入棋谱，不改变当前模式。
    ///
    /// 本地与人机模式会保留驱动：本地恢复为复盘会话，人机保留执方与棋力并
    /// 取消在途搜索；残局与联机模式无法从任意棋谱安全恢复，返回可读错误。
    pub fn load_record_text(&mut self, text: &str) -> Result<(), PlayError> {
        let record = GameRecord::import_text(text)?;
        self.load_game_record(record)
    }

    /// 按当前驱动模式载入棋谱，不改变当前模式。
    ///
    /// 人机模式恢复后不会自动开始思考，调用方可在恢复计时后调用
    /// [`Play::start_ai_if_needed`]。
    pub fn load_game_record(&mut self, record: GameRecord) -> Result<(), PlayError> {
        match &mut self.driver {
            Driver::Local(_) => {
                let session = GameSession::from_record(record)?;
                self.driver = Driver::Local(Box::new(session));
            }
            Driver::Ai { game, .. } => {
                game.replace_session(record)?;
            }
            Driver::Puzzle(_) => {
                return Err(PlayError::Message(
                    "残局进度无法从任意棋谱安全恢复".to_string(),
                ));
            }
            Driver::Online(_) => {
                return Err(PlayError::Message("联机对局不支持从棋谱恢复".to_string()));
            }
        }
        if let Some(hint) = self.hint.as_mut() {
            hint.cancel();
            hint.cancel_eval();
        }
        self.eval = None;
        self.eval_request_fen = None;
        self.local_addr = None;
        // 载入棋谱会替换局面，旧计时与提和不再适用；调用方可随后恢复计时。
        self.clock = None;
        self.draw_offer = None;
        self.message = Some("已载入棋谱".to_string());
        Ok(())
    }

    /// 当前对局的初始局面 FEN。
    #[must_use]
    pub fn initial_fen(&self) -> String {
        self.snapshot().initial_fen
    }

    /// 当前对局的完整棋谱。
    fn current_record(&self) -> &GameRecord {
        match &self.driver {
            Driver::Local(session) => session.record(),
            Driver::Ai { game, .. } => game.session().record(),
            Driver::Puzzle(puzzle) => puzzle.display.record(),
            Driver::Online(online) => online.session().record(),
        }
    }

    /// 当前棋谱的中文记谱；无法解析时退回坐标文本。
    #[must_use]
    pub fn chinese_lines(&self) -> Vec<String> {
        xq_session::notation::chinese_record_lines(self.current_record())
            .unwrap_or_else(|_| self.current_record().moves.clone())
    }

    /// 将当前棋谱以版本化 JSON 原子写入文件。
    pub fn save_record(&self, path: &Path) -> Result<(), PlayError> {
        self.current_record().save(path)?;
        Ok(())
    }

    /// 从棋谱文件读取对局；成功后切换为本地复盘。
    pub fn load_record(&mut self, path: &Path) -> Result<(), PlayError> {
        let record = GameRecord::load(path)?;
        let session = GameSession::from_record(record)?;
        self.driver = Driver::Local(Box::new(session));
        if let Some(hint) = self.hint.as_mut() {
            hint.cancel();
            hint.cancel_eval();
        }
        self.eval = None;
        self.eval_request_fen = None;
        self.local_addr = None;
        // 读取棋谱用于复盘，不保留上一局的计时与提和。
        self.clock = None;
        self.draw_offer = None;
        self.message = Some("已从文件读取棋谱，切换为本地复盘".to_string());
        Ok(())
    }

    /// 复盘分析：按棋谱重放整局，标出明显的丢子与被将杀失误。
    ///
    /// 只分析棋谱中已记录的着法，不修改任何对局状态；导致对局结束的最后一手
    /// 不算失误。按需调用即可，不要放到每帧渲染路径上。
    #[must_use]
    pub fn review_marks(&self) -> Vec<ReviewMark> {
        review_marks_from_record(self.record())
    }

    /// 生成完整复盘报告（失误 + 子力曲线）。
    #[must_use]
    pub fn review_report(&self) -> ReviewReport {
        let record = self.record();
        ReviewReport {
            marks: review_marks_from_record(record),
            curve: material_curve(record),
        }
    }

    /// 生成带引擎推荐着法的教学复盘；引擎不可用时仍返回失误与曲线。
    ///
    /// 只对前 8 处失误做短搜索，避免拖慢界面；每处失败不影响其余结果。
    #[must_use]
    pub fn review_report_teaching(&self) -> ReviewReport {
        let limits = SearchLimits::new(10, 300);
        let config = LadderConfig::new(EngineProfile::for_level(HINT_LEVEL)).with_limits(limits);
        let (mut engine, _note) = create_ladder_engine_with(config);
        self.review_report_with_engine(engine.as_mut(), limits)
    }

    /// 用给定引擎生成教学复盘；推荐着法取自失误发生前的局面。
    fn review_report_with_engine(
        &self,
        engine: &mut dyn Engine,
        limits: SearchLimits,
    ) -> ReviewReport {
        review_report_for_record(self.record(), engine, limits)
    }

    /// 当前驱动使用的棋谱。
    fn record(&self) -> &GameRecord {
        match &self.driver {
            Driver::Local(session) => session.record(),
            Driver::Ai { game, .. } => game.session().record(),
            Driver::Puzzle(puzzle) => puzzle.display.record(),
            Driver::Online(online) => online.session().record(),
        }
    }

    /// 记录事件中的用户可见信息，供后续快照展示。
    fn record_events(&mut self, events: &[PlayEvent]) {
        for event in events {
            match event {
                PlayEvent::Message(text) | PlayEvent::Error(text) => {
                    self.message = Some(text.clone());
                }
                PlayEvent::MoveRejected { reason, .. } => self.message = Some(reason.clone()),
                PlayEvent::MatchFailed(reason) => {
                    self.message = Some(format!("快速匹配失败：{reason}"));
                }
                _ => {}
            }
        }
    }
}

/// 值得提示的丢子最低子力价值。
const REVIEW_THREAT_VALUE: f64 = 3.0;
/// 目标格有保护时仍值得提示的净收益。
const REVIEW_NET_GAIN: f64 = 2.0;

/// 把后台提示结果转成事件；非本地/人机模式没有提示通道。
fn poll_hint(worker: &mut Option<HintWorker>) -> Vec<PlayEvent> {
    let Some(worker) = worker.as_mut() else {
        return Vec::new();
    };
    let mut events = Vec::new();
    while let Some(result) = worker.poll() {
        events.push(match result {
            Ok(suggestion) => hint_event(suggestion),
            Err(reason) => PlayEvent::Message(reason),
        });
    }
    events
}

/// 把提示建议转成对外的 [`PlayEvent::Hint`]。
fn hint_event(suggestion: HintSuggestion) -> PlayEvent {
    PlayEvent::Hint {
        from: suggestion.mv.from.to_string(),
        to: suggestion.mv.to.to_string(),
        text: Some(suggestion.notation),
        reason: Some(suggestion.reason),
    }
}

/// 为提示着法生成一句可理解的中文理由。
///
/// 优先级：将死对方 > 将军（可同时说明吃子）> 吃子（含子名与价值等级）> 抢占要点。
#[must_use]
pub fn describe_hint(position: &Position, mv: Move) -> String {
    let mover = position.side_to_move();
    let captured = position.board().get(mv.to);
    let mut after = *position;
    let played = after.make_move(mv).is_ok();
    if played {
        match after.status() {
            Status::Checkmate { winner } if winner == mover => {
                return "这一步将死对方".to_string();
            }
            Status::Stalemate { winner } if winner == mover => {
                return "这一步困毙对方（对方无子可动，按负处理）".to_string();
            }
            Status::Check => {
                return match captured {
                    Some(piece) => format!(
                        "将军，同时吃掉对方{}（{}）",
                        piece.symbol(),
                        capture_tier(piece.kind)
                    ),
                    None => "将军，逼迫对方应对".to_string(),
                };
            }
            _ => {}
        }
    }
    if let Some(piece) = captured {
        return format!("吃掉对方{}（{}）", piece.symbol(), capture_tier(piece.kind));
    }
    "抢占要点，改善子力位置".to_string()
}

/// 被吃棋子的价值等级描述。
fn capture_tier(kind: PieceKind) -> &'static str {
    match kind {
        PieceKind::King => "将帅，价值最高",
        PieceKind::Chariot => "重子，价值 9",
        PieceKind::Horse | PieceKind::Cannon => "轻子，价值 4.5",
        PieceKind::Elephant | PieceKind::Advisor => "守子，价值 2",
        PieceKind::Pawn => "兵卒，价值 1",
    }
}

/// 从棋谱文本生成教学复盘；不依赖 [`Play`]，可在后台线程安全调用。
///
/// 引擎不可用时仍返回失误与曲线，只是没有推荐着法。
///
/// # Errors
///
/// 棋谱文本无法解析时返回可读错误。
pub fn review_report_teaching_from_text(text: &str) -> Result<ReviewReport, String> {
    let record = GameRecord::import_text(text).map_err(|err| err.to_string())?;
    let mut report = ReviewReport {
        marks: review_marks_from_record(&record),
        curve: material_curve(&record),
    };
    // 没有失误时无需启动教学引擎，避免为干净棋谱白付一次握手与搜索。
    if report.marks.is_empty() {
        return Ok(report);
    }
    let limits = SearchLimits::new(10, 300);
    let config = LadderConfig::new(EngineProfile::for_level(HINT_LEVEL)).with_limits(limits);
    let (mut engine, _note) = create_ladder_engine_with(config);
    fill_best_moves(&mut report, &record, engine.as_mut(), limits);
    Ok(report)
}

/// 为复盘中的失误补充引擎推荐着法。
fn fill_best_moves(
    report: &mut ReviewReport,
    record: &GameRecord,
    engine: &mut dyn Engine,
    limits: SearchLimits,
) {
    for mark in report.marks.iter_mut().take(8) {
        // `mark.ply` 是失误那一手的 0-based 下标，失误方应走的着法
        // 必须从该手之前的局面搜索；用 `ply + 1` 会得到对手的应手。
        let Ok(position) = record.position_at(mark.ply) else {
            continue;
        };
        if let Ok(mv) = engine.best_move(&position, limits) {
            mark.best_move = Some(xq_session::notation::chinese_move(&position, mv));
        }
    }
}

/// 在给定棋谱上生成失误、曲线与推荐着法。
fn review_report_for_record(
    record: &GameRecord,
    engine: &mut dyn Engine,
    limits: SearchLimits,
) -> ReviewReport {
    let mut report = ReviewReport {
        marks: review_marks_from_record(record),
        curve: material_curve(record),
    };
    fill_best_moves(&mut report, record, engine, limits);
    report
}

/// 按棋谱重放并收集明显失误。
fn review_marks_from_record(record: &GameRecord) -> Vec<ReviewMark> {
    let Ok(mut position) = record.initial_position() else {
        return Vec::new();
    };
    let mut marks = Vec::new();
    for (ply, text) in record.moves.iter().enumerate() {
        let Ok(mv) = text.parse::<Move>() else {
            break;
        };
        if position.make_move(mv).is_err() {
            break;
        }
        // 导致对局结束的最后一手不算失误，其后也不再有合法着法。
        if position.status().is_over() {
            break;
        }
        if let Some((reason, severity)) = review_reason(&position) {
            marks.push(ReviewMark {
                ply,
                reason,
                severity,
                best_move: None,
            });
        }
    }
    marks
}

/// 计算每手之后的子力差（红方视角，兵=10）。
fn material_curve(record: &GameRecord) -> Vec<i32> {
    let Ok(mut position) = record.initial_position() else {
        return Vec::new();
    };
    let balance = |position: &Position| {
        let mut score = 0;
        for (_, piece) in position.board().pieces() {
            let value = (piece_value(piece.kind) * 10.0) as i32;
            score += if piece.color == Color::Red {
                value
            } else {
                -value
            };
        }
        score
    };
    let mut curve = Vec::with_capacity(record.moves.len() + 1);
    curve.push(balance(&position));
    for text in &record.moves {
        let Ok(mv) = text.parse::<Move>() else {
            break;
        };
        if position.make_move(mv).is_err() {
            break;
        }
        curve.push(balance(&position));
    }
    curve
}

/// 分析某一步之后对手的立即威胁；一步将杀优先于丢子。
pub(crate) fn review_reason(position: &Position) -> Option<(String, ReviewSeverity)> {
    let opponent = position.side_to_move();
    let legal = position.legal_moves();

    for mv in &legal {
        let mut next = *position;
        if next.make_move(*mv).is_err() {
            continue;
        }
        if matches!(next.status(), Status::Checkmate { winner } if winner == opponent) {
            return Some(("可能被将杀".to_string(), ReviewSeverity::Blunder));
        }
    }

    let board = position.board();
    for mv in &legal {
        let Some(target) = board.get(mv.to) else {
            continue;
        };
        let value = piece_value(target.kind);
        if value < REVIEW_THREAT_VALUE {
            continue;
        }
        let attacker = board
            .get(mv.from)
            .map_or(0.0, |piece| piece_value(piece.kind));
        let mut after = *position;
        if after.make_move(*mv).is_err() {
            continue;
        }
        let defended = after.legal_moves().iter().any(|reply| reply.to == mv.to);
        if !defended || value - attacker >= REVIEW_NET_GAIN {
            let severity = if value >= 5.0 {
                ReviewSeverity::Blunder
            } else {
                ReviewSeverity::Mistake
            };
            return Some((format!("可能丢子（被吃{}）", target.symbol()), severity));
        }
    }
    None
}

/// 是否处于「对方只剩将/帅、己方有车马炮」的必胜基本残局。
fn is_endgame_conversion(position: &Position, ai: Color) -> bool {
    let mut opponent_has_piece = false;
    let mut ai_has_attacker = false;
    for (_, piece) in position.board().pieces() {
        if piece.color == ai {
            if matches!(
                piece.kind,
                PieceKind::Chariot | PieceKind::Cannon | PieceKind::Horse
            ) {
                ai_has_attacker = true;
            }
        } else if piece.kind != PieceKind::King {
            opponent_has_piece = true;
        }
    }
    ai_has_attacker && !opponent_has_piece
}

/// 一方阵营的中文名。
fn side_name(side: Color) -> &'static str {
    match side {
        Color::Red => "红方",
        Color::Black => "黑方",
    }
}

/// AI 是否应接受和棋。
///
/// 判定规则：只有 AI 在子力上处于劣势（和棋比继续下更好）时才接受；
/// 均势或占优时拒绝并继续争取胜机。该阈值明确且与界面文案一致。
fn draw_is_acceptable(position: &Position, ai: Color) -> bool {
    let mut balance = 0.0;
    for (_, piece) in position.board().pieces() {
        let value = piece_value(piece.kind);
        if piece.color == ai {
            balance += value;
        } else {
            balance -= value;
        }
    }
    balance < 0.0
}

/// 简化的子力价值，仅用于复盘估算与提和判断。
fn piece_value(kind: PieceKind) -> f64 {
    match kind {
        PieceKind::Chariot => 9.0,
        PieceKind::Horse | PieceKind::Cannon => 4.5,
        PieceKind::Elephant | PieceKind::Advisor => 2.0,
        PieceKind::Pawn => 1.0,
        PieceKind::King => 100.0,
    }
}

/// 本地驱动：命令直接映射到 [`GameSession`]。
fn dispatch_local(session: &mut GameSession, cmd: Command) -> Vec<PlayEvent> {
    match cmd {
        Command::Move(mv) => match session.play(mv) {
            Ok(()) => {
                let mut events = vec![PlayEvent::MoveApplied {
                    mv,
                    fen: session.fen(),
                }];
                let status = session.status();
                if status.is_over() {
                    events.push(PlayEvent::Finished {
                        winner: status.winner(),
                    });
                }
                events
            }
            Err(err) => vec![PlayEvent::MoveRejected {
                mv: Some(mv),
                reason: err.to_string(),
            }],
        },
        Command::Undo => {
            let changed = session.undo();
            vec![PlayEvent::Message(if changed {
                "已悔棋".to_string()
            } else {
                "没有可悔的棋".to_string()
            })]
        }
        Command::Restart => {
            let initial = session
                .record()
                .initial_position()
                .unwrap_or_else(|_| Position::startpos());
            *session = GameSession::new(initial);
            vec![PlayEvent::Message("已重新开始".to_string())]
        }
        Command::Goto(ply) => match session.goto(ply) {
            Ok(()) => vec![PlayEvent::Message(format!("已跳转到第 {ply} 手"))],
            Err(err) => vec![PlayEvent::Error(err.to_string())],
        },
        Command::First => match session.first() {
            Ok(()) => Vec::new(),
            Err(err) => vec![PlayEvent::Error(err.to_string())],
        },
        Command::Last => match session.last() {
            Ok(()) => Vec::new(),
            Err(err) => vec![PlayEvent::Error(err.to_string())],
        },
        Command::StepBack => {
            session.step_back();
            Vec::new()
        }
        Command::StepForward => {
            session.step_forward();
            Vec::new()
        }
        // 提示由 [`Play`] 层的异步提示通道统一处理，正常不会到达这里。
        Command::Hint => vec![PlayEvent::Message("提示功能不可用".to_string())],
        Command::SelectPuzzle(_) | Command::NextPuzzle => {
            vec![PlayEvent::Message("当前不是残局模式".to_string())]
        }
        Command::Confirm | Command::Cancel => Vec::new(),
        Command::AcceptRequest | Command::DeclineRequest => {
            vec![PlayEvent::Message("当前没有待确认的请求".to_string())]
        }
        // 认输/提和/时间制由 [`Play`] 层统一处理，不会下发到具体驱动。
        Command::Resign
        | Command::OfferDraw
        | Command::AcceptDraw
        | Command::DeclineDraw
        | Command::SetTimeControl(_)
        | Command::PauseClock
        | Command::ResumeClock => Vec::new(),
        Command::Leave => vec![PlayEvent::Message("已离开对局".to_string())],
    }
}

/// 联机驱动：房主本地落子并广播，客户端只发送请求。
fn dispatch_online(online: &mut OnlineGame, cmd: Command) -> Vec<PlayEvent> {
    match cmd {
        Command::Move(mv) => {
            if !online.play(mv) {
                return vec![PlayEvent::MoveRejected {
                    mv: Some(mv),
                    reason: online_reject_reason(online),
                }];
            }
            match online.role() {
                Some(OnlineRole::Host) => {
                    move_applied_events(mv, online.fen(), online.session().status())
                }
                _ => Vec::new(),
            }
        }
        Command::Undo => match online.role() {
            Some(OnlineRole::Host) => match online.apply_undo() {
                Ok(fen) => vec![PlayEvent::UndoApplied { fen }],
                Err(reason) => vec![PlayEvent::Message(reason)],
            },
            Some(OnlineRole::Client) => match online.send_undo_request() {
                Ok(()) => vec![PlayEvent::Message("已请求悔棋，等待对手确认".to_string())],
                Err(reason) => vec![PlayEvent::Message(reason)],
            },
            None => vec![PlayEvent::Message("尚未进入联机对局".to_string())],
        },
        Command::Restart => match online.role() {
            Some(OnlineRole::Host) => match online.apply_restart() {
                Ok(fen) => vec![PlayEvent::Restarted { fen }],
                Err(reason) => vec![PlayEvent::Message(reason)],
            },
            Some(OnlineRole::Client) => match online.send_restart_request() {
                Ok(()) => vec![PlayEvent::Message("已请求重开，等待对手确认".to_string())],
                Err(reason) => vec![PlayEvent::Message(reason)],
            },
            None => vec![PlayEvent::Message("尚未进入联机对局".to_string())],
        },
        Command::AcceptRequest => match online.accept_incoming() {
            Ok((kind, fen)) => {
                let outcome = match kind {
                    RequestKind::Undo => PlayEvent::UndoApplied { fen },
                    RequestKind::Restart => PlayEvent::Restarted { fen },
                };
                vec![
                    outcome,
                    PlayEvent::Message(format!("已同意对手的{}请求", kind.name())),
                ]
            }
            Err(reason) => vec![PlayEvent::Message(reason)],
        },
        Command::DeclineRequest => match online.decline_incoming() {
            Ok(kind) => vec![PlayEvent::Message(format!(
                "已拒绝对手的{}请求",
                kind.name()
            ))],
            Err(reason) => vec![PlayEvent::Message(reason)],
        },
        Command::Goto(_)
        | Command::First
        | Command::Last
        | Command::StepBack
        | Command::StepForward => {
            vec![PlayEvent::Message("联机对局中暂不支持复盘跳转".to_string())]
        }
        Command::Hint => vec![PlayEvent::Message("联机对战没有可用提示".to_string())],
        Command::SelectPuzzle(_) | Command::NextPuzzle => {
            vec![PlayEvent::Message("当前不是残局模式".to_string())]
        }
        Command::Confirm | Command::Cancel => Vec::new(),
        Command::Resign
        | Command::OfferDraw
        | Command::AcceptDraw
        | Command::DeclineDraw
        | Command::SetTimeControl(_)
        | Command::PauseClock
        | Command::ResumeClock => Vec::new(),
        Command::Leave => {
            online.leave();
            vec![PlayEvent::Message("已离开对局".to_string())]
        }
    }
}

/// 当前联机状态下的走子拒绝原因。
fn online_reject_reason(online: &OnlineGame) -> String {
    match online.peer() {
        PeerStatus::Connected => {
            if online.incoming_request().is_some() {
                "请先处理对手的请求".to_string()
            } else if online.outgoing_request().is_some() {
                "已发送请求，等待对手答复".to_string()
            } else if online.pending().is_some() {
                "已发送走子，等待对手确认".to_string()
            } else {
                "还没轮到你走子".to_string()
            }
        }
        PeerStatus::Matching | PeerStatus::Waiting => "等待对手连接…".to_string(),
        PeerStatus::Reconnecting => "连接中断，正在重连…".to_string(),
        PeerStatus::Idle | PeerStatus::Disconnected(_) => "连接已断开".to_string(),
    }
}

/// 把一次落子翻译成统一事件，并在终局时补发 `Finished`。
fn move_applied_events(mv: Move, fen: String, status: Status) -> Vec<PlayEvent> {
    let mut events = vec![PlayEvent::MoveApplied { mv, fen }];
    if status.is_over() {
        events.push(PlayEvent::Finished {
            winner: status.winner(),
        });
    }
    events
}

/// 处理联机网络事件：房主自动校验请求，客户端落地房主确认的走子。
fn poll_online(online: &mut OnlineGame) -> Vec<PlayEvent> {
    let mut events = Vec::new();
    while let Some(event) = online.poll() {
        match event {
            OnlineEvent::RoleAssigned(_) => {
                events.push(peer_state(online, PeerStatus::Waiting));
            }
            OnlineEvent::Connected { .. } => {
                events.push(peer_state(online, PeerStatus::Connected));
            }
            OnlineEvent::StateRestored { .. } => {}
            OnlineEvent::Reconnecting(reason) => {
                events.push(peer_state(online, PeerStatus::Reconnecting));
                events.push(PlayEvent::Message(format!(
                    "连接中断（{reason}），正在重连…"
                )));
            }
            OnlineEvent::MoveRequested(text) => {
                match online.handle_request(&text) {
                    OnlineEvent::MoveAccepted { mv, fen } => {
                        // 请求落地后局面才更新，结局状态必须取更新后的值。
                        let status = online.session().status();
                        match mv.parse::<Move>() {
                            Ok(parsed) => events.extend(move_applied_events(parsed, fen, status)),
                            Err(_) => {
                                events.push(PlayEvent::Error(format!("对手走子无法解析：{mv}")))
                            }
                        }
                    }
                    OnlineEvent::MoveRejected { mv, reason } => {
                        events.push(PlayEvent::MoveRejected {
                            mv: mv.parse::<Move>().ok(),
                            reason,
                        });
                    }
                    OnlineEvent::Error(message) => events.push(PlayEvent::Error(message)),
                    _ => {}
                }
            }
            OnlineEvent::MoveAccepted { mv, fen } => {
                let status = online.session().status();
                match mv.parse::<Move>() {
                    Ok(parsed) => events.extend(move_applied_events(parsed, fen, status)),
                    Err(_) => events.push(PlayEvent::Error(format!("对手走子无法解析：{mv}"))),
                }
            }
            OnlineEvent::MoveRejected { mv, reason } => {
                events.push(PlayEvent::MoveRejected {
                    mv: mv.parse::<Move>().ok(),
                    reason,
                });
            }
            OnlineEvent::UndoRequested => events.push(PlayEvent::RequestReceived {
                kind: RequestKind::Undo,
            }),
            OnlineEvent::RestartRequested => events.push(PlayEvent::RequestReceived {
                kind: RequestKind::Restart,
            }),
            OnlineEvent::UndoAccepted { fen } => {
                events.push(PlayEvent::UndoApplied { fen });
                events.push(PlayEvent::Message("对手已同意悔棋".to_string()));
            }
            OnlineEvent::UndoRejected(reason) => {
                events.push(PlayEvent::Message(reject_message("悔棋", &reason)));
            }
            OnlineEvent::RestartAccepted { fen } => {
                events.push(PlayEvent::Restarted { fen });
                events.push(PlayEvent::Message("对手已同意重开".to_string()));
            }
            OnlineEvent::RestartRejected(reason) => {
                events.push(PlayEvent::Message(reject_message("重开", &reason)));
            }
            OnlineEvent::Disconnected(reason) => {
                events.push(peer_state(online, PeerStatus::Disconnected(reason)));
            }
            OnlineEvent::MatchFailed(reason) => events.push(PlayEvent::MatchFailed(reason)),
            OnlineEvent::Error(message) => events.push(PlayEvent::Error(message)),
        }
    }
    events
}

/// 请求被拒绝时的用户提示。
fn reject_message(kind: &str, reason: &str) -> String {
    if reason.is_empty() {
        format!("对手拒绝了{kind}请求")
    } else {
        format!("{kind}请求被拒绝：{reason}")
    }
}

/// 构造联机状态事件。
fn peer_state(online: &OnlineGame, status: PeerStatus) -> PlayEvent {
    PlayEvent::PeerState {
        status,
        role: online.role(),
        my_color: online.my_color(),
    }
}

/// 联机对局快照。
fn online_snapshot(
    online: &OnlineGame,
    message: Option<String>,
    local_addr: Option<String>,
) -> Snapshot {
    let session = online.session();
    Snapshot {
        position: session.position(),
        status: session.status(),
        moves: session.record().moves.clone(),
        cursor: session.cursor(),
        can_move: online.peer() == &PeerStatus::Connected
            && online.pending().is_none()
            && online.outgoing_request().is_none()
            && online.incoming_request().is_none()
            && online.my_color() == Some(session.position().side_to_move()),
        thinking: false,
        hint_pending: false,
        eval: None,
        eval_pending: false,
        message,
        my_color: online.my_color(),
        strength: None,
        engine_note: None,
        puzzle: None,
        peer: online.peer().clone(),
        role: online.role(),
        initial_fen: session.record().initial_fen.clone(),
        pending: online.pending().is_some() || online.outgoing_request().is_some(),
        pending_request: online.outgoing_request(),
        request: online.incoming_request(),
        local_addr,
        clock: None,
        draw_offer: None,
    }
}

/// 人机驱动：人类落子交给 [`AiGame::play_human`]，AI 结果由 [`poll_ai`] 落地。
fn dispatch_ai(game: &mut AiGame, cmd: Command) -> Vec<PlayEvent> {
    match cmd {
        Command::Move(mv) => match game.play_human(mv) {
            Ok(()) => {
                let mut events = vec![PlayEvent::MoveApplied {
                    mv,
                    fen: game.session().fen(),
                }];
                if game.is_thinking() {
                    events.push(PlayEvent::Thinking(true));
                }
                let status = game.session().status();
                if status.is_over() {
                    events.push(PlayEvent::Finished {
                        winner: status.winner(),
                    });
                }
                events
            }
            Err(AiError::Session(err)) => vec![PlayEvent::MoveRejected {
                mv: Some(mv),
                reason: err.to_string(),
            }],
            Err(err) => vec![PlayEvent::Error(err.to_string())],
        },
        Command::Undo => {
            let was_thinking = game.is_thinking();
            let changed = game.undo();
            let mut events = Vec::new();
            if was_thinking && !game.is_thinking() {
                events.push(PlayEvent::Thinking(false));
            }
            events.push(PlayEvent::Message(if changed {
                "已悔棋".to_string()
            } else {
                "没有可悔的棋".to_string()
            }));
            events
        }
        Command::Restart => {
            let was_thinking = game.is_thinking();
            game.restart();
            game.start_ai_if_needed();
            let mut events = Vec::new();
            if was_thinking && !game.is_thinking() {
                events.push(PlayEvent::Thinking(false));
            }
            if game.is_thinking() {
                events.push(PlayEvent::Thinking(true));
            }
            events.push(PlayEvent::Message("已重新开始".to_string()));
            events
        }
        Command::Cancel => {
            let was_thinking = game.is_thinking();
            game.cancel();
            let mut events = Vec::new();
            if was_thinking {
                events.push(PlayEvent::Thinking(false));
                events.push(PlayEvent::Message("已取消 AI 思考".to_string()));
            } else {
                events.push(PlayEvent::Message("当前没有正在思考的 AI 回合".to_string()));
            }
            events
        }
        Command::Goto(ply) => ai_navigate(game, |game| game.goto(ply)),
        Command::First => ai_navigate(game, AiGame::first),
        Command::Last => ai_navigate(game, AiGame::last),
        Command::StepBack => ai_navigate(game, AiGame::step_back),
        Command::StepForward => ai_navigate(game, AiGame::step_forward),
        // 提示由 [`Play`] 层的异步提示通道统一处理，正常不会到达这里。
        Command::Hint => vec![PlayEvent::Message("提示功能不可用".to_string())],
        Command::SelectPuzzle(_) | Command::NextPuzzle => {
            vec![PlayEvent::Message("当前不是残局模式".to_string())]
        }
        Command::Confirm => Vec::new(),
        Command::AcceptRequest | Command::DeclineRequest => {
            vec![PlayEvent::Message("当前没有待确认的请求".to_string())]
        }
        Command::Resign
        | Command::OfferDraw
        | Command::AcceptDraw
        | Command::DeclineDraw
        | Command::SetTimeControl(_)
        | Command::PauseClock
        | Command::ResumeClock => Vec::new(),
        Command::Leave => {
            let was_thinking = game.is_thinking();
            game.leave();
            let mut events = Vec::new();
            if was_thinking {
                events.push(PlayEvent::Thinking(false));
            }
            events.push(PlayEvent::Message("已离开对局".to_string()));
            events
        }
    }
}

/// 人机复盘跳转：取消在途搜索，执行动作并回报游标与思考态变化。
fn ai_navigate(game: &mut AiGame, action: impl FnOnce(&mut AiGame) -> bool) -> Vec<PlayEvent> {
    let was_thinking = game.is_thinking();
    let changed = action(game);
    let cursor = game.session().cursor();
    let mut events = Vec::new();
    if was_thinking != game.is_thinking() {
        events.push(PlayEvent::Thinking(game.is_thinking()));
    }
    events.push(PlayEvent::Message(if changed {
        format!("复盘：第 {cursor} 手")
    } else {
        format!("已在该位置（第 {cursor} 手）")
    }));
    events
}

/// 排空 AI 事件：落地着法（含开局库）、报告失败，并在思考态变化时补发 [`PlayEvent::Thinking`]。
fn poll_ai(game: &mut AiGame) -> Vec<PlayEvent> {
    let was_thinking = game.is_thinking();
    let mut events = Vec::new();
    while let Some(event) = game.poll() {
        match event {
            AiEvent::Moved(mv) => {
                events.push(PlayEvent::MoveApplied {
                    mv,
                    fen: game.session().fen(),
                });
                let status = game.session().status();
                if status.is_over() {
                    events.push(PlayEvent::Finished {
                        winner: status.winner(),
                    });
                }
            }
            AiEvent::Failed(reason) => {
                events.push(PlayEvent::Error(format!("AI 出错：{reason}")));
            }
        }
    }
    if was_thinking != game.is_thinking() {
        events.push(PlayEvent::Thinking(game.is_thinking()));
    }
    events
}

/// 残局驱动命令。
fn dispatch_puzzle(puzzle: &mut PuzzleDriver, cmd: Command) -> Vec<PlayEvent> {
    match cmd {
        Command::Move(mv) => puzzle.play(mv),
        Command::Hint => puzzle.hint(),
        Command::Restart => puzzle.reset(),
        Command::SelectPuzzle(id) => puzzle.select(&id),
        Command::NextPuzzle => puzzle.next(),
        Command::Undo => vec![PlayEvent::Message("残局模式暂不支持悔棋".to_string())],
        Command::Goto(_)
        | Command::First
        | Command::Last
        | Command::StepBack
        | Command::StepForward => {
            vec![PlayEvent::Message("残局模式暂不支持复盘跳转".to_string())]
        }
        Command::Confirm | Command::Cancel => Vec::new(),
        Command::AcceptRequest | Command::DeclineRequest => {
            vec![PlayEvent::Message("当前没有待确认的请求".to_string())]
        }
        Command::Resign
        | Command::OfferDraw
        | Command::AcceptDraw
        | Command::DeclineDraw
        | Command::SetTimeControl(_)
        | Command::PauseClock
        | Command::ResumeClock => Vec::new(),
        Command::Leave => vec![PlayEvent::Message("已离开对局".to_string())],
    }
}

/// 损坏进度文件的备份路径：在原文件名后追加 `.bak`。
fn progress_backup_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".bak");
    PathBuf::from(name)
}

/// 按 id 或进度选择一道题目。
fn find_puzzle(puzzle_id: Option<&str>, progress: &PuzzleProgress) -> Result<Puzzle, PlayError> {
    let puzzles = bundled_puzzles();
    if let Some(id) = puzzle_id {
        return puzzles
            .iter()
            .find(|puzzle| puzzle.id == id)
            .cloned()
            .ok_or_else(|| PlayError::Message(format!("未找到残局题 `{id}`")));
    }
    let ids: Vec<String> = puzzles.iter().map(|puzzle| puzzle.id.clone()).collect();
    if let Some(next) = progress.next_unsolved(&ids) {
        return puzzles
            .iter()
            .find(|puzzle| puzzle.id == next)
            .cloned()
            .ok_or_else(|| PlayError::Message(format!("未找到残局题 `{next}`")));
    }
    puzzles
        .first()
        .cloned()
        .ok_or_else(|| PlayError::Message("残局题库为空".to_string()))
}

impl PuzzleDriver {
    /// 创建残局驱动；题目会先经过校验。
    fn new(
        puzzle: Puzzle,
        progress: PuzzleProgress,
        progress_path: Option<PathBuf>,
    ) -> Result<Self, PlayError> {
        let session = PuzzleSession::new(puzzle)?;
        let display = GameSession::new(session.position());
        Ok(Self {
            session,
            display,
            progress,
            progress_path,
        })
    }

    /// 当前题是否已解出。
    fn solved(&self) -> bool {
        let (step, total) = self.session.progress();
        self.progress.is_solved(&self.session.puzzle().id) || (total > 0 && step >= total)
    }

    /// 落子并给出事件；错误着法不改变局面。
    fn play(&mut self, mv: Move) -> Vec<PlayEvent> {
        let before = self.session.progress().0;
        let result = self.session.try_move(mv);
        let advanced = self.session.progress().0 > before;
        match result {
            Ok(PuzzleOutcome::Correct) => {
                if let Err(err) = self.display.play(mv) {
                    return vec![PlayEvent::Error(format!("残局展示会话同步失败：{err}"))];
                }
                vec![PlayEvent::MoveApplied {
                    mv,
                    fen: self.session.position().to_fen(),
                }]
            }
            Ok(PuzzleOutcome::Solved) if advanced => {
                if let Err(err) = self.display.play(mv) {
                    return vec![PlayEvent::Error(format!("残局展示会话同步失败：{err}"))];
                }
                let mut events = vec![
                    PlayEvent::MoveApplied {
                        mv,
                        fen: self.session.position().to_fen(),
                    },
                    PlayEvent::Solved,
                    PlayEvent::Finished {
                        winner: self.session.position().status().winner(),
                    },
                ];
                self.record_solved();
                if let Some(err) = self.save_progress() {
                    events.push(PlayEvent::Error(err));
                }
                events
            }
            Ok(PuzzleOutcome::Solved) => {
                vec![PlayEvent::Message("本题已完成，可进入下一题".to_string())]
            }
            Ok(PuzzleOutcome::WrongMove { expected }) => vec![PlayEvent::MoveRejected {
                mv: Some(mv),
                reason: format!("这步不是解法（参考解法下一手：{expected}）"),
            }],
            Err(err) => vec![PlayEvent::Error(err.to_string())],
        }
    }

    /// 给出下一手提示，并计数本次作答的提示次数。
    fn hint(&mut self) -> Vec<PlayEvent> {
        match self.session.hint() {
            Some((from, to)) => vec![PlayEvent::Hint {
                from,
                to,
                text: None,
                reason: None,
            }],
            None => vec![PlayEvent::Message(if self.solved() {
                "本题已完成，没有更多提示".to_string()
            } else {
                "当前没有可用提示".to_string()
            })],
        }
    }

    /// 重置当前题并清空本次提示计数。
    fn reset(&mut self) -> Vec<PlayEvent> {
        self.session.reset();
        self.display = GameSession::new(self.session.position());
        vec![PlayEvent::Message("已重置本题".to_string())]
    }

    /// 按 id 切换题目，保留进度与保存路径。
    fn select(&mut self, id: &str) -> Vec<PlayEvent> {
        let Some(puzzle) = bundled_puzzles()
            .iter()
            .find(|puzzle| puzzle.id == id)
            .cloned()
        else {
            return vec![PlayEvent::Error(format!("未找到残局题 `{id}`"))];
        };
        match Self::new(puzzle, self.progress.clone(), self.progress_path.clone()) {
            Ok(next) => {
                let name = next.session.puzzle().name.clone();
                *self = next;
                vec![PlayEvent::Message(format!("已切换到残局题「{name}」"))]
            }
            Err(err) => vec![PlayEvent::Error(err.to_string())],
        }
    }

    /// 切换到当前题之后的第一道未解题目（循环查找）；全部解出时提示。
    fn next(&mut self) -> Vec<PlayEvent> {
        let puzzles = bundled_puzzles();
        let current = self.session.puzzle().id.clone();
        let start = puzzles
            .iter()
            .position(|puzzle| puzzle.id == current)
            .map_or(0, |index| index + 1);
        let total = puzzles.len();
        let next_id = (0..total)
            .map(|offset| &puzzles[(start + offset) % total])
            .find(|puzzle| !self.progress.is_solved(&puzzle.id))
            .map(|puzzle| puzzle.id.clone());
        match next_id {
            Some(id) => self.select(&id),
            None => vec![PlayEvent::Message("全部题目已解出".to_string())],
        }
    }

    /// 记录通关与提示次数。
    fn record_solved(&mut self) {
        let id = self.session.puzzle().id.clone();
        self.progress.mark_solved(&id);
        for _ in 0..self.session.hints_used() {
            self.progress.record_hint(&id);
        }
    }

    /// 尽力保存进度；失败返回可读错误，不改变对局状态。
    fn save_progress(&self) -> Option<String> {
        let path = self.progress_path.as_ref()?;
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            && let Err(err) = fs::create_dir_all(parent)
        {
            return Some(format!("残局进度保存失败：{err}"));
        }
        self.progress
            .save(path)
            .err()
            .map(|err| format!("残局进度保存失败：{err}"))
    }

    /// 残局快照。
    fn snapshot(&self) -> PuzzleSnapshot {
        let (step, total) = self.session.progress();
        let puzzle = self.session.puzzle();
        let items = bundled_puzzles()
            .iter()
            .map(|item| PuzzleItem {
                id: item.id.clone(),
                name: item.name.clone(),
                solved: self.progress.is_solved(&item.id),
                difficulty: item.difficulty.clone(),
            })
            .collect();
        PuzzleSnapshot {
            id: puzzle.id.clone(),
            name: puzzle.name.clone(),
            objective: puzzle.objective.clone(),
            step,
            total,
            hints_used: self.session.hints_used(),
            solved: self.solved(),
            items,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::mpsc::{self, Receiver, Sender};
    use std::time::{Duration, Instant};

    use xq_ai::{Engine, EngineError, Score, SearchLimits};
    use xq_core::parse_xiangqi_fen;
    use xq_identity::Identity;

    use super::*;

    /// 测试最长等待时间，防止通道异常时永久卡死。
    const WAIT: Duration = Duration::from_secs(2);

    fn mv(text: &str) -> Move {
        text.parse::<Move>().expect("测试着法可解析")
    }

    fn first_legal(position: Position) -> Move {
        position.legal_moves()[0]
    }

    fn local_play() -> Play {
        Play::new(MatchConfig {
            mode: Mode::Local,
            initial: Position::startpos(),
        })
        .expect("创建本地对局")
    }

    fn has_move_applied(events: &[PlayEvent]) -> bool {
        events
            .iter()
            .any(|event| matches!(event, PlayEvent::MoveApplied { .. }))
    }

    /// 反复轮询直到满足条件或超时。
    fn poll_until(play: &mut Play, mut done: impl FnMut(&[PlayEvent]) -> bool) -> Vec<PlayEvent> {
        let deadline = Instant::now() + WAIT;
        let mut events = Vec::new();
        loop {
            events.extend(play.poll());
            if done(&events) {
                return events;
            }
            assert!(Instant::now() < deadline, "等待 AI 事件超时：{events:?}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// 在给定时长内持续轮询并收集事件。
    fn drain_for(play: &mut Play, duration: Duration) -> Vec<PlayEvent> {
        let deadline = Instant::now() + duration;
        let mut events = Vec::new();
        loop {
            events.extend(play.poll());
            if Instant::now() >= deadline {
                return events;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn local_move_applies_and_updates_snapshot() {
        let mut play = local_play();
        let mut expected = Position::startpos();
        let mv = first_legal(expected);
        expected.make_move(mv).expect("着法合法");

        let events = play.dispatch(Command::Move(mv));
        assert_eq!(
            events,
            vec![PlayEvent::MoveApplied {
                mv,
                fen: expected.to_fen(),
            }]
        );

        let snapshot = play.snapshot();
        assert_eq!(snapshot.position, expected);
        assert_eq!(snapshot.status, Status::Ongoing);
        assert_eq!(snapshot.cursor, 1);
        assert_eq!(snapshot.moves, [mv.to_string()]);
        assert!(snapshot.can_move);
        assert!(!snapshot.thinking);
        assert_eq!(snapshot.my_color, None);
        assert_eq!(snapshot.strength, None);
    }

    #[test]
    fn local_illegal_move_is_rejected_without_change() {
        let mut play = local_play();
        let illegal = mv("a0b0");

        let events = play.dispatch(Command::Move(illegal));
        match events.as_slice() {
            [
                PlayEvent::MoveRejected {
                    mv: Some(rejected),
                    reason,
                },
            ] => {
                assert_eq!(*rejected, illegal);
                assert!(!reason.is_empty());
            }
            other => panic!("应得到 MoveRejected，实际 {other:?}"),
        }

        let snapshot = play.snapshot();
        assert_eq!(snapshot.cursor, 0);
        assert_eq!(snapshot.position, Position::startpos());
        assert!(snapshot.moves.is_empty());
    }

    #[test]
    fn local_undo_and_restart_reset_state() {
        let mut play = local_play();
        let mut position = Position::startpos();
        let mut moves = Vec::new();
        for _ in 0..3 {
            let mv = first_legal(position);
            position.make_move(mv).expect("着法合法");
            moves.push(mv);
            play.dispatch(Command::Move(mv));
        }
        assert_eq!(play.snapshot().cursor, 3);

        let events = play.dispatch(Command::Undo);
        assert_eq!(events, vec![PlayEvent::Message("已悔棋".to_string())]);
        assert_eq!(play.snapshot().cursor, 2);
        assert_eq!(play.snapshot().moves.len(), 2);

        play.dispatch(Command::Restart);
        let snapshot = play.snapshot();
        assert_eq!(snapshot.cursor, 0);
        assert_eq!(snapshot.position, Position::startpos());
        assert!(snapshot.moves.is_empty());
    }

    #[test]
    fn local_navigation_maps_to_session() {
        let mut play = local_play();
        let mut position = Position::startpos();
        for _ in 0..3 {
            let mv = first_legal(position);
            position.make_move(mv).expect("着法合法");
            play.dispatch(Command::Move(mv));
        }

        play.dispatch(Command::Goto(1));
        assert_eq!(play.snapshot().cursor, 1);

        play.dispatch(Command::Last);
        assert_eq!(play.snapshot().cursor, 3);

        play.dispatch(Command::First);
        assert_eq!(play.snapshot().cursor, 0);
        assert_eq!(play.snapshot().position, Position::startpos());

        play.dispatch(Command::StepForward);
        assert_eq!(play.snapshot().cursor, 1);
        play.dispatch(Command::StepBack);
        assert_eq!(play.snapshot().cursor, 0);

        let events = play.dispatch(Command::Goto(99));
        assert!(matches!(events.as_slice(), [PlayEvent::Error(_)]));
        assert_eq!(play.snapshot().cursor, 0);
    }

    #[test]
    fn local_checkmate_emits_finished() {
        let position =
            parse_xiangqi_fen("4k4/R8/9/9/9/9/9/9/9/1R1K5 w - - 0 1").expect("测试 FEN 合法");
        let mating = position
            .legal_moves()
            .into_iter()
            .find(|mv| {
                let mut next = position;
                next.make_move(*mv).expect("着法合法");
                next.status().is_over()
            })
            .expect("该局面存在一步杀");

        let mut play = Play::new(MatchConfig {
            mode: Mode::Local,
            initial: position,
        })
        .expect("创建本地对局");
        let events = play.dispatch(Command::Move(mating));

        assert_eq!(
            events.last(),
            Some(&PlayEvent::Finished {
                winner: Some(Color::Red)
            })
        );
        assert!(play.snapshot().status.is_over());
    }

    #[test]
    fn local_draw_blocks_moves_and_disables_can_move() {
        let position =
            parse_xiangqi_fen("4k4/9/9/9/9/9/9/9/4A4/4K4 w - - 0 1").expect("测试 FEN 合法");
        assert!(position.status().is_over(), "该局面应判和");
        let draw_move = position.legal_moves()[0];
        let mut play = Play::new(MatchConfig {
            mode: Mode::Local,
            initial: position,
        })
        .expect("创建本地对局");

        let events = play.dispatch(Command::Move(draw_move));
        match events.as_slice() {
            [
                PlayEvent::MoveRejected {
                    mv: Some(rejected),
                    reason,
                },
            ] => {
                assert_eq!(*rejected, draw_move);
                assert!(!reason.is_empty());
            }
            other => panic!("和棋后落子应被拒绝，实际 {other:?}"),
        }
        let snapshot = play.snapshot();
        assert!(!snapshot.can_move, "和棋后不得再落子");
        assert_eq!(snapshot.cursor, 0);
    }

    /// 返回错误的假引擎，用于断言提示失败时的可读消息。
    struct FailingEngine;

    impl Engine for FailingEngine {
        fn name(&self) -> &'static str {
            "failing"
        }

        fn best_move(
            &mut self,
            _position: &Position,
            _limits: SearchLimits,
        ) -> Result<Move, xq_ai::EngineError> {
            Err(xq_ai::EngineError::Backend("专业引擎不可用".to_string()))
        }
    }

    #[test]
    fn local_hint_without_engine_reports_message_without_changing_state() {
        let mut play = local_play();
        play.set_hint_engine(Box::new(FailingEngine));
        let before = play.snapshot();
        let immediate = play.dispatch(Command::Hint);
        assert!(immediate.is_empty(), "提示应异步派发：{immediate:?}");
        assert!(play.snapshot().hint_pending, "提示应在途");

        let events = poll_until(&mut play, |events| !events.is_empty());
        assert!(
            matches!(events.as_slice(), [PlayEvent::Message(text)] if text.contains("提示")),
            "无专业引擎时应给出可读提示：{events:?}"
        );
        assert!(!play.snapshot().hint_pending, "失败后应结束在途状态");

        let after = play.snapshot();
        assert_eq!(after.position, before.position, "提示不得改变局面");
        assert_eq!(after.moves, before.moves, "提示不得写入棋谱");
        assert_eq!(after.cursor, before.cursor, "提示不得移动游标");
    }

    #[test]
    fn silent_eval_fills_snapshot_without_hint_state() {
        /// 返回首个合法着法并报告固定分数的假引擎。
        struct ScoredHintEngine;

        impl Engine for ScoredHintEngine {
            fn name(&self) -> &'static str {
                "scored-hint"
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
                Some(Score::Cp(42))
            }
        }

        let mut play = local_play();
        play.set_hint_engine(Box::new(ScoredHintEngine));
        let before = play.snapshot();
        play.request_eval();
        assert!(!play.snapshot().hint_pending, "静默评估不得设置提示在途");
        assert!(play.snapshot().eval_pending, "评估应在途");
        assert!(play.snapshot().eval.is_none());

        let mut events = Vec::new();
        let deadline = Instant::now() + WAIT;
        while play.snapshot().eval.is_none() && Instant::now() < deadline {
            events.extend(play.poll());
            std::thread::sleep(Duration::from_millis(5));
        }

        let eval = play.snapshot().eval.expect("应收到静默评估");
        assert_eq!(eval.score_cp, Some(42));
        assert_eq!(eval.side_to_move, Color::Red);
        assert_eq!(eval.fen, before.position.to_fen());
        assert!(
            before.position.legal_moves().contains(&eval.best_move),
            "评估的最佳着法必须合法"
        );
        assert!(!play.snapshot().hint_pending);
        assert!(
            play.snapshot().message.is_none(),
            "静默评估不得写入提示文字"
        );
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, PlayEvent::Hint { .. })),
            "静默评估不得产生提示事件：{events:?}"
        );
    }

    #[test]
    fn position_change_discards_inflight_eval() {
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

            fn last_score(&self) -> Option<Score> {
                Some(Score::Cp(99))
            }
        }

        let (started_tx, started_rx) = mpsc::channel();
        let (permit_tx, permit_rx) = mpsc::channel();
        let mut play = local_play();
        play.set_hint_engine(Box::new(BlockingEvalEngine {
            started: started_tx,
            permits: permit_rx,
        }));

        play.request_eval();
        started_rx.recv_timeout(WAIT).expect("引擎应开始评估");
        let move_ = first_legal(play.snapshot().position);
        let events = play.dispatch(Command::Move(move_));
        assert!(has_move_applied(&events), "局面应发生变化");
        assert!(!play.snapshot().eval_pending, "局面变化应取消评估");

        permit_tx.send(()).expect("测试应能放行引擎");
        let deadline = Instant::now() + Duration::from_millis(300);
        while Instant::now() < deadline {
            play.poll();
            assert!(
                play.snapshot().eval.is_none(),
                "局面变化后旧评估结果必须丢弃"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn describe_hint_explains_capture_check_and_mate() {
        let capture_position =
            parse_xiangqi_fen("3k5/9/9/9/9/9/9/9/p8/R4K3 w - - 0 1").expect("吃子 FEN 合法");
        let capture: Move = "a0a1".parse().expect("坐标合法");
        let reason = describe_hint(&capture_position, capture);
        assert!(reason.contains("吃"), "吃子理由应说明吃子：{reason}");
        assert!(reason.contains('卒'), "吃子理由应写明子名：{reason}");
        assert!(reason.contains("价值"), "吃子理由应写明价值等级：{reason}");

        let check_position =
            parse_xiangqi_fen("4k4/9/9/9/9/9/9/9/R8/3K5 w - - 0 1").expect("将军 FEN 合法");
        let checking: Move = "a1e1".parse().expect("坐标合法");
        let reason = describe_hint(&check_position, checking);
        assert!(reason.contains("将军"), "应将检查理由标为将军：{reason}");

        let mate_position =
            parse_xiangqi_fen("4k4/R8/9/9/9/9/9/9/9/1R1K5 w - - 0 1").expect("将死 FEN 合法");
        let mating = mate_position
            .legal_moves()
            .into_iter()
            .find(|mv| {
                let mut next = mate_position;
                next.make_move(*mv).is_ok_and(|()| next.status().is_over())
            })
            .expect("该局面存在一步杀");
        let reason = describe_hint(&mate_position, mating);
        assert!(reason.contains("将死"), "一步杀应说明将死：{reason}");
    }

    /// 返回首个合法着法的测试引擎。
    struct FirstLegalEngine;

    impl Engine for FirstLegalEngine {
        fn name(&self) -> &'static str {
            "first-legal"
        }

        fn best_move(
            &mut self,
            position: &Position,
            _limits: SearchLimits,
        ) -> Result<Move, xq_ai::EngineError> {
            position
                .legal_moves()
                .first()
                .copied()
                .ok_or(xq_ai::EngineError::NoLegalMove)
        }
    }

    /// 记录调用次数的假引擎。
    struct CountingHintEngine {
        calls: Arc<AtomicU64>,
    }
    impl Engine for CountingHintEngine {
        fn name(&self) -> &'static str {
            "counting-hint"
        }

        fn best_move(
            &mut self,
            position: &Position,
            _limits: SearchLimits,
        ) -> Result<Move, xq_ai::EngineError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            position
                .legal_moves()
                .first()
                .copied()
                .ok_or(xq_ai::EngineError::NoLegalMove)
        }
    }

    #[test]
    fn local_hint_is_async_and_cached() {
        let calls = Arc::new(AtomicU64::new(0));
        let mut play = local_play();
        play.set_hint_engine(Box::new(CountingHintEngine {
            calls: Arc::clone(&calls),
        }));

        assert!(
            play.dispatch(Command::Hint).is_empty(),
            "提示应立即返回，不阻塞界面"
        );
        assert!(play.snapshot().hint_pending, "提示应在途");

        let events = poll_until(&mut play, |events| {
            events
                .iter()
                .any(|event| matches!(event, PlayEvent::Hint { .. }))
        });
        assert!(
            matches!(
                events.as_slice(),
                [PlayEvent::Hint {
                    reason: Some(reason),
                    text: Some(text),
                    ..
                }] if !reason.is_empty() && !text.is_empty()
            ),
            "异步提示应带中文记谱与理由：{events:?}"
        );
        assert!(!play.snapshot().hint_pending, "结果到达后应结束在途状态");
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        let cached = play.dispatch(Command::Hint);
        assert!(
            matches!(cached.as_slice(), [PlayEvent::Hint { .. }]),
            "同一局面应命中缓存并同步返回：{cached:?}"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1, "缓存命中不得再次搜索");
    }

    /// 白送车：红车 b0 走到 a0，正对黑车 a9 且无保护。
    fn hanging_chariot_play() -> Play {
        let position =
            parse_xiangqi_fen("r2k5/9/9/9/9/9/9/9/9/1R3K3 w - - 0 1").expect("测试 FEN 合法");
        let mut play = Play::new(MatchConfig {
            mode: Mode::Local,
            initial: position,
        })
        .expect("创建本地对局");
        let events = play.dispatch(Command::Move(mv("b0a0")));
        assert!(has_move_applied(&events), "白送车着法应落地");
        play
    }

    #[test]
    fn teaching_review_from_text_parses_clean_and_invalid_records() {
        let play = local_play();
        let report = review_report_teaching_from_text(&play.export_text()).expect("空棋谱应可解析");
        assert!(report.marks.is_empty(), "空棋谱没有失误");
        assert_eq!(report.curve, vec![0], "子力曲线应只含初始局面");

        assert!(
            review_report_teaching_from_text("这不是棋谱").is_err(),
            "非法文本应返回可读错误"
        );
    }

    #[test]
    fn review_marks_flags_hanging_chariot() {
        let play = hanging_chariot_play();
        let marks = play.review_marks();
        assert_eq!(marks.len(), 1, "应只标记白送车这一手：{marks:?}");
        assert_eq!(marks[0].ply, 0);
        assert!(
            marks[0].reason.contains("可能丢子"),
            "原因应说明丢子：{marks:?}"
        );
    }

    #[test]
    fn review_marks_ignores_normal_opening() {
        let mut play = local_play();
        for text in ["h2e2", "h7e7", "b0c2", "b9c7", "h0g2", "h9g7"] {
            let events = play.dispatch(Command::Move(mv(text)));
            assert!(has_move_applied(&events), "开局着法 {text} 应合法");
        }
        assert!(play.review_marks().is_empty(), "普通开局不应误报");
    }

    #[test]
    fn review_marks_skips_checkmate_as_last_move() {
        let position =
            parse_xiangqi_fen("4k4/R8/9/9/9/9/9/9/9/1R1K5 w - - 0 1").expect("测试 FEN 合法");
        let mating = position
            .legal_moves()
            .into_iter()
            .find(|mv| {
                let mut next = position;
                next.make_move(*mv).expect("着法合法");
                next.status().is_over()
            })
            .expect("该局面存在一步杀");

        let mut play = Play::new(MatchConfig {
            mode: Mode::Local,
            initial: position,
        })
        .expect("创建本地对局");
        play.dispatch(Command::Move(mating));

        assert!(
            play.review_marks().is_empty(),
            "导致将死的最后一手不应标记为失误"
        );
    }

    #[test]
    fn review_marks_flags_capture_defended_only_by_pinned_piece() {
        // 黑车 e5 沿 e 列牵制红车 e1（红帅 e0 在 e1 之后）；红车 e1 一旦离开，
        // 红帅就会被 e5 黑车将军，因此黑车 d5 吃红车 d1 后红车 e1 无法合法回吃。
        let position =
            parse_xiangqi_fen("k8/9/9/9/3rr4/9/9/9/3RR4/4K4 b - - 0 1").expect("测试 FEN 合法");
        let (reason, severity) = review_reason(&position).expect("被牵制防守不应算作有保护");
        assert!(reason.contains("可能丢子"), "应标记为可能丢子：{reason}");
        assert_eq!(severity, ReviewSeverity::Blunder, "丢车应视为严重失误");
    }

    #[test]
    fn review_marks_skips_legal_defense_with_small_net_gain() {
        // 红帅改到 a0，去掉 e 列牵制；红车 e1→d1 是合法反吃，净收益 0 < 2。
        let position =
            parse_xiangqi_fen("3k5/9/9/9/3rr4/9/9/9/3RR4/K8 b - - 0 1").expect("测试 FEN 合法");
        assert!(
            review_reason(&position).is_none(),
            "有合法保护且净收益不足时不应标记"
        );
    }

    #[test]
    fn review_marks_reports_one_move_checkmate_first() {
        // 黑车 a5→e5 一步将杀；红帅 e0 被自己的 d0、f0 两车堵住退路。
        let position =
            parse_xiangqi_fen("k8/9/9/9/r8/9/9/9/9/3RKR3 b - - 0 1").expect("测试 FEN 合法");
        let (reason, severity) = review_reason(&position).expect("对手存在一步将杀");
        assert!(
            reason.contains("可能被将杀"),
            "一步将杀应优先提示：{reason}"
        );
        assert_eq!(severity, ReviewSeverity::Blunder);
    }

    #[test]
    fn snapshot_matches_direct_session_over_several_moves() {
        let mut play = local_play();
        let mut session = GameSession::new(Position::startpos());
        for _ in 0..4 {
            let mv = first_legal(session.position());
            play.dispatch(Command::Move(mv));
            session.play(mv).expect("着法合法");

            let snapshot = play.snapshot();
            assert_eq!(snapshot.position, session.position());
            assert_eq!(snapshot.status, session.status());
            assert_eq!(snapshot.cursor, session.cursor());
            assert_eq!(snapshot.moves, session.record().moves);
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

    struct AiFixture {
        play: Play,
        permit: Sender<Result<Move, EngineError>>,
        started: Receiver<()>,
    }

    fn ai_fixture(ai_color: Color) -> AiFixture {
        let (permit, permits) = mpsc::channel();
        let (started, started_rx) = mpsc::channel();
        let worker = AiWorker::with_engine_strength(
            Box::new(FakeEngine { started, permits }),
            StrengthLevel::L3,
        );
        let mut play = Play::new_with_worker(Position::startpos(), ai_color, None, worker)
            .expect("创建人机对局");
        // 单元测试聚焦引擎驱动；开局库由专门测试覆盖。
        play.set_book_enabled(false);
        AiFixture {
            play,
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

    /// 构造从初始局面起合法的着法序列与对应棋谱文本。
    fn record_text_with(count: usize) -> (Vec<Move>, String) {
        let mut position = Position::startpos();
        let mut moves = Vec::new();
        let mut record = GameRecord::new(position);
        for _ in 0..count {
            let mv = first_legal(position);
            position.make_move(mv).expect("测试着法合法");
            record.push(mv);
            moves.push(mv);
        }
        (moves, record.export_text())
    }

    #[test]
    fn local_load_record_text_keeps_local_driver() {
        let (moves, text) = record_text_with(3);
        let mut play = local_play();
        play.load_record_text(&text).expect("本地棋谱应可载入");

        let snapshot = play.snapshot();
        assert_eq!(snapshot.cursor, 3);
        assert_eq!(
            snapshot.moves,
            moves.iter().map(ToString::to_string).collect::<Vec<_>>()
        );
        assert!(snapshot.role.is_none());
        assert_eq!(snapshot.my_color, None);
        assert_eq!(snapshot.strength, None);
    }

    #[test]
    fn ai_load_record_text_keeps_ai_config_and_can_resume_thinking() {
        let AiFixture {
            mut play,
            permit: _permit,
            started,
        } = ai_fixture(Color::Black);
        let (_, text) = record_text_with(1);

        play.load_record_text(&text).expect("人机棋谱应可载入");
        let snapshot = play.snapshot();
        assert_eq!(snapshot.cursor, 1);
        assert_eq!(snapshot.my_color, Some(Color::Red));
        assert_eq!(snapshot.strength, Some(StrengthLevel::L3));
        assert!(!snapshot.thinking, "载入本身不应自动开始搜索");

        play.start_ai_if_needed();
        assert!(play.snapshot().thinking, "轮到 AI 时应开始思考");
        wait_started(&started);
    }

    #[test]
    fn restore_clock_keeps_remaining_and_active_side() {
        let mut play = local_play();
        play.dispatch(Command::Move(first_legal(Position::startpos())));
        play.restore_clock(Some(TimeControl::new(60_000, 1_000)), 10_000, 20_000);

        let clock = play.clock_snapshot().expect("应恢复计时");
        assert_eq!(clock.initial_ms, 60_000);
        assert_eq!(clock.increment_ms, 1_000);
        assert_eq!(clock.red_ms, 10_000);
        assert_eq!(clock.active, Some(Color::Black));
        assert!(clock.black_ms <= 20_000);
    }

    #[test]
    fn puzzle_and_online_reject_loading_arbitrary_record() {
        let (_, text) = record_text_with(1);

        let mut puzzle = Play::new_puzzle_with_path(None, None).expect("创建残局对局");
        assert!(puzzle.load_record_text(&text).is_err(), "残局必须拒绝");

        let (_events_tx, events_rx) = mpsc::channel();
        let (outbox_tx, _outbox_rx) = mpsc::channel();
        let mut online =
            Play::online_with_channels(OnlineRole::Host, Color::Red, events_rx, outbox_tx);
        assert!(online.load_record_text(&text).is_err(), "联机必须拒绝");
    }

    #[test]
    fn ai_human_move_starts_thinking_and_rejects_while_thinking() {
        let AiFixture {
            mut play,
            permit,
            started,
        } = ai_fixture(Color::Black);

        let human = first_legal(Position::startpos());
        let events = play.dispatch(Command::Move(human));
        assert!(has_move_applied(&events));
        assert!(events.contains(&PlayEvent::Thinking(true)));
        assert_eq!(play.snapshot().my_color, Some(Color::Red));
        assert_eq!(play.snapshot().strength, Some(StrengthLevel::L3));
        assert!(play.snapshot().thinking);
        assert!(!play.snapshot().can_move);
        wait_started(&started);

        let rejected = play.dispatch(Command::Move(first_legal(Position::startpos())));
        match rejected.as_slice() {
            [PlayEvent::Error(message)] => assert!(message.contains("思考")),
            other => panic!("思考中应返回错误，实际 {other:?}"),
        }
        assert_eq!(play.snapshot().cursor, 1);

        let ai_move = first_legal(play.snapshot().position);
        let mut expected = play.snapshot().position;
        expected.make_move(ai_move).expect("AI 着法合法");
        release(&permit, Ok(ai_move));

        let events = poll_until(&mut play, has_move_applied);
        assert!(events.contains(&PlayEvent::MoveApplied {
            mv: ai_move,
            fen: expected.to_fen(),
        }));
        let snapshot = play.snapshot();
        assert_eq!(snapshot.cursor, 2);
        assert_eq!(snapshot.position, expected);
        assert!(!snapshot.thinking);
        assert!(snapshot.can_move);
    }

    #[test]
    fn ai_leave_stops_ai_and_blocks_further_moves() {
        let AiFixture {
            mut play,
            permit,
            started,
        } = ai_fixture(Color::Black);

        play.dispatch(Command::Move(first_legal(Position::startpos())));
        assert!(play.snapshot().thinking);
        wait_started(&started);

        let events = play.dispatch(Command::Leave);
        assert!(events.contains(&PlayEvent::Thinking(false)));
        assert!(events.contains(&PlayEvent::Message("已离开对局".to_string())));
        assert!(!play.snapshot().thinking, "离开后应解除思考态");
        assert!(!play.snapshot().can_move, "离开后不得再落子");

        // 放行在途着法并持续轮询：不得再落地，也不得重启搜索。
        release(&permit, Ok(first_legal(play.snapshot().position)));
        let events = drain_for(&mut play, Duration::from_millis(50));
        assert!(
            !has_move_applied(&events),
            "离开后不得再落地 AI 着法：{events:?}"
        );
        assert!(started.try_recv().is_err(), "离开后不得重新发起搜索");
        assert_eq!(play.snapshot().cursor, 1);
    }

    #[test]
    fn ai_hint_while_thinking_returns_message_without_change() {
        let AiFixture {
            mut play,
            permit,
            started,
        } = ai_fixture(Color::Black);

        play.dispatch(Command::Move(first_legal(Position::startpos())));
        wait_started(&started);
        let before = play.snapshot();

        let events = play.dispatch(Command::Hint);
        match events.as_slice() {
            [PlayEvent::Message(text)] => {
                assert!(text.contains("思考中"), "应提示正在思考：{text}")
            }
            other => panic!("思考中请求提示应返回消息，实际 {other:?}"),
        }

        let after = play.snapshot();
        assert_eq!(after.position, before.position);
        assert_eq!(after.moves, before.moves);
        assert_eq!(after.cursor, before.cursor);
        drop(permit);
    }

    #[test]
    fn ai_turn_rejects_human_and_poll_starts_thinking() {
        let AiFixture {
            mut play,
            permit,
            started,
        } = ai_fixture(Color::Red);

        assert_eq!(play.snapshot().my_color, Some(Color::Black));
        assert!(!play.snapshot().can_move);

        let rejected = play.dispatch(Command::Move(first_legal(Position::startpos())));
        match rejected.as_slice() {
            [PlayEvent::Error(message)] => assert!(message.contains("不是你的回合")),
            other => panic!("非人类回合应返回错误，实际 {other:?}"),
        }
        assert_eq!(play.snapshot().cursor, 0);

        // 首次轮询会按需启动 AI 思考。
        let events = play.poll();
        assert!(events.contains(&PlayEvent::Thinking(true)));
        assert!(play.snapshot().thinking);
        wait_started(&started);

        let ai_move = first_legal(Position::startpos());
        let mut expected = Position::startpos();
        expected.make_move(ai_move).expect("AI 着法合法");
        release(&permit, Ok(ai_move));

        let events = poll_until(&mut play, has_move_applied);
        assert!(events.contains(&PlayEvent::MoveApplied {
            mv: ai_move,
            fen: expected.to_fen(),
        }));
        assert_eq!(play.snapshot().cursor, 1);
    }

    #[test]
    fn ai_undo_while_thinking_discards_inflight_result() {
        let AiFixture {
            mut play,
            permit,
            started,
        } = ai_fixture(Color::Black);

        play.dispatch(Command::Move(first_legal(Position::startpos())));
        wait_started(&started);

        let events = play.dispatch(Command::Undo);
        assert!(events.contains(&PlayEvent::Thinking(false)));
        assert_eq!(play.snapshot().cursor, 0);
        assert_eq!(play.snapshot().position, Position::startpos());
        assert!(!play.snapshot().thinking);

        release(&permit, Ok(first_legal(Position::startpos())));
        let events = drain_for(&mut play, Duration::from_millis(150));
        assert!(
            !has_move_applied(&events),
            "取消后的旧结果不得落地：{events:?}"
        );
        assert_eq!(play.snapshot().cursor, 0);
    }

    #[test]
    fn ai_restart_while_thinking_ignores_old_result() {
        let AiFixture {
            mut play,
            permit,
            started,
        } = ai_fixture(Color::Black);

        play.dispatch(Command::Move(first_legal(Position::startpos())));
        wait_started(&started);

        let events = play.dispatch(Command::Restart);
        assert!(events.contains(&PlayEvent::Thinking(false)));
        assert_eq!(play.snapshot().cursor, 0);
        assert_eq!(play.snapshot().position, Position::startpos());

        release(&permit, Ok(first_legal(Position::startpos())));
        let events = drain_for(&mut play, Duration::from_millis(150));
        assert!(!has_move_applied(&events), "旧结果不得落入新局：{events:?}");
        assert_eq!(play.snapshot().cursor, 0);
    }

    #[test]
    fn ai_cancel_stops_thinking_without_changing_position() {
        let AiFixture {
            mut play,
            permit,
            started,
        } = ai_fixture(Color::Black);

        play.dispatch(Command::Move(first_legal(Position::startpos())));
        wait_started(&started);
        let after_human = play.snapshot().position;

        let events = play.dispatch(Command::Cancel);
        assert!(events.contains(&PlayEvent::Thinking(false)));
        assert!(!play.snapshot().thinking);
        assert_eq!(play.snapshot().position, after_human);
        assert_eq!(play.snapshot().cursor, 1);
        drop(permit);
    }

    #[test]
    fn ai_illegal_move_falls_back_and_retries() {
        let AiFixture {
            mut play,
            permit,
            started,
        } = ai_fixture(Color::Black);

        play.dispatch(Command::Move(first_legal(Position::startpos())));
        wait_started(&started);
        let after_human = play.snapshot().position;

        let from = first_legal(after_human).from;
        release(&permit, Ok(Move::new(from, from)));

        let events = poll_until(&mut play, |events| {
            events.iter().any(
                |event| matches!(event, PlayEvent::Error(message) if message.contains("AI 出错")),
            )
        });
        assert!(
            events.iter().any(|event| matches!(
                event,
                PlayEvent::Error(message) if message.contains("AI 出错")
            )),
            "非法 AI 着法应降级为错误事件：{events:?}"
        );
        assert_eq!(play.snapshot().cursor, 1);
        assert_eq!(
            play.snapshot().position,
            after_human,
            "非法 AI 着法不得改变局面"
        );

        // 失败后仍轮到 AI，会自动重试。
        wait_started(&started);
        let retry = first_legal(after_human);
        let mut expected = after_human;
        expected.make_move(retry).expect("重试着法合法");
        release(&permit, Ok(retry));

        let events = poll_until(&mut play, has_move_applied);
        assert!(events.contains(&PlayEvent::MoveApplied {
            mv: retry,
            fen: expected.to_fen(),
        }));
        assert_eq!(play.snapshot().position, expected);
    }

    #[test]
    fn ai_engine_note_is_exposed_in_snapshot() {
        let (permit, permits) = mpsc::channel();
        let (started, started_rx) = mpsc::channel();
        let worker = AiWorker::with_engine_strength(
            Box::new(FakeEngine { started, permits }),
            StrengthLevel::L3,
        );
        let play = Play::new_with_worker(
            Position::startpos(),
            Color::Black,
            Some("未启用 pikafish feature，已回退内置引擎".to_string()),
            worker,
        )
        .expect("创建人机对局");

        assert_eq!(
            play.snapshot().engine_note.as_deref(),
            Some("未启用 pikafish feature，已回退内置引擎")
        );
        drop(permit);
        drop(started_rx);
    }

    /// 进程唯一的临时文件，析构时 best-effort 清理。
    struct TempFile(PathBuf);

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    impl TempFile {
        fn new() -> Self {
            let unique = format!(
                "xq-play-{}-{}.json",
                std::process::id(),
                COUNTER.fetch_add(1, Ordering::Relaxed)
            );
            TempFile(std::env::temp_dir().join(unique))
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempFile {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
            let _ = fs::remove_file(progress_backup_path(&self.0));
        }
    }

    #[test]
    fn corrupt_progress_is_backed_up_before_reset() {
        let file = TempFile::new();
        fs::write(file.path(), "{ 这不是合法 JSON").expect("写入损坏进度");

        let play = Play::new_puzzle_with_path(None, Some(file.path().to_path_buf()))
            .expect("损坏进度应回退为空进度");
        assert!(
            play.message
                .as_deref()
                .is_some_and(|text| text.contains("读取残局进度失败")),
            "应给出可读提示：{:?}",
            play.message
        );

        let backup = progress_backup_path(file.path());
        assert!(backup.exists(), "损坏文件应保留为 .bak");
        assert_eq!(
            fs::read_to_string(&backup).expect("读取备份"),
            "{ 这不是合法 JSON"
        );
        assert!(!file.path().exists(), "原路径应让位给新的空进度");
    }

    fn first_puzzle() -> Puzzle {
        bundled_puzzles().first().expect("内置题库非空").clone()
    }

    #[test]
    fn puzzle_solution_emits_solved_and_marks_progress() {
        let puzzle = first_puzzle();
        let mut play = Play::new_puzzle(Some(&puzzle.id), PuzzleProgress::default(), None)
            .expect("创建残局对局");
        assert_eq!(
            play.snapshot().puzzle.as_ref().map(|p| p.id.clone()),
            Some(puzzle.id.clone())
        );

        let mut expected = puzzle.initial_position().expect("初始局面合法");
        let last_index = puzzle.solution.len() - 1;
        for (index, text) in puzzle.solution.iter().enumerate() {
            let mv = mv(text);
            expected.make_move(mv).expect("解法着法合法");
            let events = play.dispatch(Command::Move(mv));

            assert!(events.contains(&PlayEvent::MoveApplied {
                mv,
                fen: expected.to_fen(),
            }));
            if index == last_index {
                assert!(events.contains(&PlayEvent::Solved));
                assert!(events.contains(&PlayEvent::Finished {
                    winner: Some(Color::Red)
                }));
            } else {
                assert!(!events.contains(&PlayEvent::Solved));
            }
        }

        let snapshot = play.snapshot();
        assert_eq!(snapshot.position, expected);
        assert_eq!(snapshot.cursor, puzzle.solution.len());
        let puzzle_snapshot = snapshot.puzzle.expect("残局快照");
        assert!(puzzle_snapshot.solved);
        assert_eq!(puzzle_snapshot.step, puzzle.solution.len());
        assert_eq!(puzzle_snapshot.total, puzzle.solution.len());
        assert!(!snapshot.can_move);
        assert!(play.progress().expect("残局进度").is_solved(&puzzle.id));
    }

    #[test]
    fn puzzle_wrong_move_keeps_position_and_progress() {
        let puzzle = first_puzzle();
        let mut play = Play::new_puzzle(Some(&puzzle.id), PuzzleProgress::default(), None)
            .expect("创建残局对局");
        let before = play.snapshot();

        let expected_first = mv(&puzzle.solution[0]);
        let wrong = before
            .position
            .legal_moves()
            .into_iter()
            .find(|mv| *mv != expected_first)
            .expect("存在其他合法着法");

        let events = play.dispatch(Command::Move(wrong));
        match events.as_slice() {
            [
                PlayEvent::MoveRejected {
                    mv: Some(rejected),
                    reason,
                },
            ] => {
                assert_eq!(*rejected, wrong);
                assert!(reason.contains("不是解法"));
            }
            other => panic!("应得到 MoveRejected，实际 {other:?}"),
        }

        let after = play.snapshot();
        assert_eq!(after.position, before.position);
        assert_eq!(after.cursor, 0);
        assert_eq!(after.status, before.status);
    }

    #[test]
    fn puzzle_hint_reports_move_and_counts() {
        let puzzle = first_puzzle();
        let mut play = Play::new_puzzle(Some(&puzzle.id), PuzzleProgress::default(), None)
            .expect("创建残局对局");
        let expected = mv(&puzzle.solution[0]);

        let events = play.dispatch(Command::Hint);
        assert_eq!(
            events,
            vec![PlayEvent::Hint {
                from: expected.from.to_string(),
                to: expected.to.to_string(),
                text: None,
                reason: None,
            }]
        );
        assert_eq!(play.snapshot().puzzle.expect("残局快照").hints_used, 1);

        play.dispatch(Command::Hint);
        assert_eq!(play.snapshot().puzzle.expect("残局快照").hints_used, 2);
    }

    #[test]
    fn puzzle_select_and_next_switch_puzzles() {
        let puzzles = bundled_puzzles();
        let first = puzzles[0].clone();
        let second = puzzles[1].clone();
        let mut play =
            Play::new_puzzle(None, PuzzleProgress::default(), None).expect("按进度选择首题");
        assert_eq!(
            play.snapshot().puzzle.as_ref().map(|p| p.id.clone()),
            Some(first.id.clone())
        );

        let events = play.dispatch(Command::NextPuzzle);
        assert!(matches!(events.as_slice(), [PlayEvent::Message(_)]));
        assert_eq!(
            play.snapshot().puzzle.as_ref().map(|p| p.id.clone()),
            Some(second.id.clone())
        );

        let events = play.dispatch(Command::SelectPuzzle(first.id.clone()));
        assert!(matches!(events.as_slice(), [PlayEvent::Message(_)]));
        assert_eq!(
            play.snapshot().puzzle.as_ref().map(|p| p.id.clone()),
            Some(first.id.clone())
        );

        let events = play.dispatch(Command::SelectPuzzle("missing-id".to_string()));
        assert!(matches!(events.as_slice(), [PlayEvent::Error(_)]));
    }

    #[test]
    fn puzzle_progress_saved_to_temp_path_can_be_loaded() {
        let puzzle = first_puzzle();
        let file = TempFile::new();
        let mut play = Play::new_puzzle(
            Some(&puzzle.id),
            PuzzleProgress::default(),
            Some(file.path().to_path_buf()),
        )
        .expect("创建残局对局");

        play.dispatch(Command::Hint);
        play.dispatch(Command::Hint);
        for (index, text) in puzzle.solution.iter().enumerate() {
            let events = play.dispatch(Command::Move(mv(text)));
            if index + 1 == puzzle.solution.len() {
                assert!(events.contains(&PlayEvent::Solved));
            }
        }

        let saved = PuzzleProgress::load(file.path()).expect("读取进度");
        assert!(saved.is_solved(&puzzle.id));
        assert_eq!(saved.hints.get(&puzzle.id), Some(&2));
        assert_eq!(play.progress(), Some(&saved));
    }

    /// 有界轮询两端，直到条件成立或超时。
    fn pump_until(
        first: &mut Play,
        second: &mut Play,
        mut done: impl FnMut(&Play, &Play) -> bool,
        what: &str,
    ) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let _ = first.poll();
            let _ = second.poll();
            if done(first, second) {
                return;
            }
            assert!(Instant::now() < deadline, "等待{what}超时");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn online_loopback_plays_host_red_and_client_black() {
        let listener = HostListener::bind(("127.0.0.1", 0)).expect("可监听");
        let addr = listener.local_addr().expect("可读地址");
        let mut host = Play::online_host(listener, Position::startpos().to_fen(), None);
        let conn = xq_net::connect(addr).expect("可连接房主");
        let mut client = Play::online_client(conn, None);

        assert_eq!(host.snapshot().peer, PeerStatus::Waiting);
        assert_eq!(client.snapshot().peer, PeerStatus::Waiting);
        assert!(!host.snapshot().can_move, "握手完成前不能落子");

        pump_until(
            &mut host,
            &mut client,
            |host, client| {
                host.snapshot().peer == PeerStatus::Connected
                    && client.snapshot().peer == PeerStatus::Connected
            },
            "联机握手",
        );
        assert_eq!(host.snapshot().role, Some(OnlineRole::Host));
        assert_eq!(host.snapshot().my_color, Some(Color::Red));
        assert_eq!(client.snapshot().role, Some(OnlineRole::Client));
        assert_eq!(client.snapshot().my_color, Some(Color::Black));
        assert!(host.snapshot().can_move);
        assert!(!client.snapshot().can_move);

        // 房主走红方 a3a4，客户端收到并落地。
        let red = mv("a3a4");
        let events = host.dispatch(Command::Move(red));
        assert!(events.iter().any(
            |event| matches!(event, PlayEvent::MoveApplied { mv: applied, .. } if *applied == red)
        ));
        pump_until(
            &mut host,
            &mut client,
            |_, client| client.snapshot().cursor == 1,
            "红方走子同步",
        );
        assert!(client.snapshot().can_move);

        // 客户端请求黑方 a9a8：只待确认，不本地落子。
        let black = mv("a9a8");
        let events = client.dispatch(Command::Move(black));
        assert!(events.is_empty(), "客户端只发送请求");
        assert!(client.snapshot().pending);
        assert_eq!(client.snapshot().cursor, 1);
        pump_until(
            &mut host,
            &mut client,
            |host, client| host.snapshot().cursor == 2 && client.snapshot().cursor == 2,
            "黑方走子同步",
        );
        assert!(!client.snapshot().pending);
        assert_eq!(host.snapshot().moves, ["a3a4", "a9a8"]);
        assert_eq!(client.snapshot().moves, ["a3a4", "a9a8"]);
    }

    #[test]
    fn reconnect_event_keeps_reason_and_blocks_moves() {
        let (event_tx, event_rx) = mpsc::channel();
        let (outbox_tx, _outbox_rx) = mpsc::channel();
        let mut play =
            Play::online_with_channels(OnlineRole::Host, Color::Red, event_rx, outbox_tx);

        event_tx
            .send(OnlineEvent::Reconnecting("网络抖动".to_string()))
            .expect("注入重连事件");
        let events = play.poll();

        assert!(
            events.iter().any(|event| matches!(
                event,
                PlayEvent::PeerState {
                    status: PeerStatus::Reconnecting,
                    ..
                }
            )),
            "重连事件应发出 PeerState：{events:?}"
        );
        assert!(
            events.iter().any(
                |event| matches!(event, PlayEvent::Message(text) if text.contains("网络抖动"))
            ),
            "重连提示应保留具体原因：{events:?}"
        );

        let events = play.dispatch(Command::Move(mv("a3a4")));
        assert!(
            matches!(events.as_slice(), [PlayEvent::MoveRejected { .. }]),
            "重连中禁止落子：{events:?}"
        );
    }

    #[test]
    fn disconnected_event_surfaces_reconnect_timeout_reason() {
        let (event_tx, event_rx) = mpsc::channel();
        let (outbox_tx, _outbox_rx) = mpsc::channel();
        let mut play =
            Play::online_with_channels(OnlineRole::Host, Color::Red, event_rx, outbox_tx);

        let reason = "重连超时，对手已离线";
        event_tx
            .send(OnlineEvent::Disconnected(reason.to_string()))
            .expect("注入断线事件");
        let _ = play.poll();

        let snapshot = play.snapshot();
        assert!(
            matches!(&snapshot.peer, PeerStatus::Disconnected(peer_reason) if peer_reason.contains(reason)),
            "断线后对端状态应保留具体原因：{snapshot:?}"
        );
    }

    #[test]
    fn lan_facade_loopback_host_and_join_exchange_moves() {
        let mut host = Play::lan_host(0, Position::startpos().to_fen(), None).expect("创建房间");
        let local_addr = host
            .snapshot()
            .local_addr
            .clone()
            .expect("房主应给出监听地址");
        let port = local_addr
            .rsplit_once(':')
            .map(|(_, port)| port)
            .expect("监听地址应包含端口");
        let mut client = Play::lan_join(format!("127.0.0.1:{port}"), None);

        pump_until(
            &mut host,
            &mut client,
            |host, client| {
                host.snapshot().peer == PeerStatus::Connected
                    && client.snapshot().peer == PeerStatus::Connected
            },
            "局域网握手",
        );
        assert_eq!(host.snapshot().my_color, Some(Color::Red));
        assert_eq!(client.snapshot().my_color, Some(Color::Black));
        assert!(host.snapshot().can_move);

        host.dispatch(Command::Move(mv("a3a4")));
        pump_until(
            &mut host,
            &mut client,
            |_, client| client.snapshot().cursor == 1,
            "局域网红方走子同步",
        );
        assert_eq!(host.snapshot().moves, ["a3a4"]);
        assert_eq!(host.snapshot().moves, client.snapshot().moves);

        assert!(client.snapshot().can_move, "轮到黑方");
        let events = client.dispatch(Command::Move(mv("a9a8")));
        assert!(events.is_empty(), "客户端只发送请求");
        assert!(client.snapshot().pending);
        pump_until(
            &mut host,
            &mut client,
            |host, client| host.snapshot().cursor == 2 && client.snapshot().cursor == 2,
            "局域网黑方走子同步",
        );
        assert!(!client.snapshot().pending);
        assert_eq!(host.snapshot().moves, ["a3a4", "a9a8"]);
        assert_eq!(client.snapshot().moves, ["a3a4", "a9a8"]);
    }

    #[test]
    fn quick_match_loopback_connects_and_exchanges_one_move() {
        let server = xq_hub::HubServer::bind(("127.0.0.1", 0)).expect("可绑定 hub");
        let hub_addr = server.local_addr().expect("可读 hub 地址").to_string();
        let hub = server.spawn();

        let mut first = Play::start_quick_match(hub_addr.clone(), None);
        assert_eq!(first.snapshot().peer, PeerStatus::Matching);
        let mut second = Play::start_quick_match(hub_addr, None);

        pump_until(
            &mut first,
            &mut second,
            |first, second| {
                first.snapshot().peer == PeerStatus::Connected
                    && second.snapshot().peer == PeerStatus::Connected
            },
            "快速匹配握手",
        );
        let (mut host, mut client) = if first.snapshot().role == Some(OnlineRole::Host) {
            (first, second)
        } else {
            (second, first)
        };
        assert_eq!(host.snapshot().role, Some(OnlineRole::Host));
        assert_eq!(client.snapshot().role, Some(OnlineRole::Client));
        assert_eq!(host.snapshot().my_color, Some(Color::Red));
        assert_eq!(client.snapshot().my_color, Some(Color::Black));

        let red = mv("a3a4");
        assert!(host.snapshot().can_move);
        host.dispatch(Command::Move(red));
        pump_until(
            &mut host,
            &mut client,
            |_, client| client.snapshot().cursor == 1,
            "快速匹配红方走子",
        );

        let black = mv("a9a8");
        client.dispatch(Command::Move(black));
        pump_until(
            &mut host,
            &mut client,
            |host, client| host.snapshot().cursor == 2 && client.snapshot().cursor == 2,
            "快速匹配黑方走子",
        );
        assert_eq!(host.snapshot().moves, ["a3a4", "a9a8"]);
        hub.shutdown();
    }

    /// 创建临时身份及其目录，供认证匹配测试使用。
    fn temp_identity(tag: &str) -> (Identity, std::path::PathBuf) {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("系统时间正常")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "xq-play-match-{tag}-{}-{nanos}",
            std::process::id()
        ));
        (Identity::load_or_create_in(&dir).expect("可创建身份"), dir)
    }

    #[test]
    fn authenticated_quick_match_connects_and_exchanges_one_move() {
        let server = xq_hub::HubServer::bind(("127.0.0.1", 0)).expect("可绑定 hub");
        let hub_addr = server.local_addr().expect("可读 hub 地址").to_string();
        let hub = server.spawn();
        let (first_id, first_dir) = temp_identity("first");
        let (second_id, second_dir) = temp_identity("second");

        let mut first = Play::start_quick_match_authenticated(hub_addr.clone(), None, first_id);
        let mut second = Play::start_quick_match_authenticated(hub_addr, None, second_id);

        pump_until(
            &mut first,
            &mut second,
            |first, second| {
                first.snapshot().peer == PeerStatus::Connected
                    && second.snapshot().peer == PeerStatus::Connected
            },
            "认证快速匹配握手",
        );
        let (mut host, mut client) = if first.snapshot().role == Some(OnlineRole::Host) {
            (first, second)
        } else {
            (second, first)
        };

        host.dispatch(Command::Move(mv("a3a4")));
        pump_until(
            &mut host,
            &mut client,
            |_, client| client.snapshot().cursor == 1,
            "认证对局红方走子",
        );
        assert_eq!(client.snapshot().moves, ["a3a4"]);

        hub.shutdown();
        let _ = std::fs::remove_dir_all(first_dir);
        let _ = std::fs::remove_dir_all(second_dir);
    }

    #[test]
    fn host_accepted_checkmating_request_emits_finished() {
        // 黑方（客户端）一步杀：a2 车沉底后红帅无路可走。
        let fen = "4k4/9/9/9/9/9/9/r2rrr3/9/4K4 b - - 0 1";
        let (event_tx, event_rx) = mpsc::channel();
        let (outbox_tx, _outbox_rx) = mpsc::channel();
        let mut play =
            Play::online_with_channels(OnlineRole::Host, Color::Red, event_rx, outbox_tx);
        event_tx
            .send(OnlineEvent::Connected {
                fen: fen.to_string(),
            })
            .expect("注入握手事件");
        let _ = play.poll();

        event_tx
            .send(OnlineEvent::MoveRequested("a2a0".to_string()))
            .expect("注入走子请求");
        let events = play.poll();
        assert!(has_move_applied(&events), "合法请求应落地：{events:?}");
        assert!(
            events.contains(&PlayEvent::Finished {
                winner: Some(Color::Black)
            }),
            "房主接受将死着法后必须补发 Finished：{events:?}"
        );
        assert!(play.snapshot().status.is_over());
    }

    #[test]
    fn online_leave_and_unsupported_commands_report_chinese_messages() {
        let (event_tx, event_rx) = mpsc::channel();
        let (outbox_tx, outbox_rx) = mpsc::channel();
        let mut play =
            Play::online_with_channels(OnlineRole::Host, Color::Red, event_rx, outbox_tx);
        drop(event_tx);

        assert_eq!(
            play.dispatch(Command::Undo),
            vec![PlayEvent::Message("没有可悔的棋".to_string())]
        );
        assert_eq!(
            play.dispatch(Command::Restart),
            vec![PlayEvent::Restarted {
                fen: Position::startpos().to_fen()
            }]
        );
        assert_eq!(
            play.dispatch(Command::Goto(1)),
            vec![PlayEvent::Message("联机对局中暂不支持复盘跳转".to_string())]
        );

        let events = play.dispatch(Command::Leave);
        assert_eq!(events, vec![PlayEvent::Message("已离开对局".to_string())]);
        assert!(matches!(play.snapshot().peer, PeerStatus::Disconnected(_)));
        assert!(!play.snapshot().can_move);
        assert!(outbox_rx.try_recv().is_ok(), "离开时应发送告别消息");
    }

    #[test]
    fn import_text_switches_to_local_and_exports_same_moves() {
        let (event_tx, event_rx) = mpsc::channel();
        let (outbox_tx, outbox_rx) = mpsc::channel();
        let mut play =
            Play::online_with_channels(OnlineRole::Client, Color::Black, event_rx, outbox_tx);
        drop(event_tx);
        drop(outbox_rx);
        assert!(matches!(play.snapshot().peer, PeerStatus::Connected));

        let mut source = local_play();
        let first = first_legal(source.snapshot().position);
        source.dispatch(Command::Move(first));
        let text = source.export_text();

        play.import_text(&text).expect("导入合法棋谱");
        let snapshot = play.snapshot();
        assert_eq!(snapshot.peer, PeerStatus::Idle);
        assert_eq!(snapshot.role, None);
        assert_eq!(snapshot.moves, [first.to_string()]);
        assert_eq!(play.export_text(), text);
        assert_eq!(play.snapshot().initial_fen, Position::startpos().to_fen());
        assert_eq!(
            play.dispatch(Command::Undo),
            vec![PlayEvent::Message("已悔棋".to_string())]
        );
    }

    #[test]
    fn save_and_load_record_roundtrip() {
        let file = TempFile::new();
        let mut play = local_play();
        let mv = first_legal(Position::startpos());
        play.dispatch(Command::Move(mv));
        play.save_record(file.path()).expect("保存棋谱");

        let mut restored = local_play();
        restored.load_record(file.path()).expect("读取棋谱");
        assert_eq!(restored.export_text(), play.export_text());
        assert_eq!(restored.snapshot().cursor, play.snapshot().cursor);
    }

    #[test]
    fn ai_replay_navigation_does_not_start_ai_off_end() {
        let AiFixture {
            mut play,
            permit,
            started,
        } = ai_fixture(Color::Black);
        let human = first_legal(Position::startpos());
        play.dispatch(Command::Move(human));
        wait_started(&started);

        let events = play.dispatch(Command::StepBack);
        assert!(
            events
                .iter()
                .any(|event| matches!(event, PlayEvent::Message(text) if text.contains("复盘"))),
            "后退应回报复盘位置：{events:?}"
        );
        assert_eq!(play.snapshot().cursor, 0);
        assert!(!play.snapshot().thinking);

        // 让被取消的搜索线程结束，避免阻塞后续搜索。
        release(&permit, Ok(human));

        let events = play.dispatch(Command::Last);
        assert!(
            events.contains(&PlayEvent::Thinking(true)),
            "回到末尾且轮到 AI 时应恢复思考：{events:?}"
        );
        wait_started(&started);
        release(&permit, Ok(human));
    }

    #[test]
    fn clock_starts_on_side_to_move_and_switches_after_move() {
        let mut play = local_play();
        play.set_time_control(Some(TimeControl::new(60_000, 1_000)));
        let clock = play.clock_snapshot().expect("应启用计时");
        assert_eq!(clock.active, Some(Color::Red));
        assert_eq!(clock.red_ms, 60_000);

        let mv = first_legal(Position::startpos());
        play.dispatch(Command::Move(mv));
        let clock = play.clock_snapshot().expect("应继续计时");
        assert_eq!(clock.active, Some(Color::Black));
        assert!(clock.red_ms >= 60_000, "加秒后红方时间不应减少");
        assert!(play.snapshot().clock.is_some());
    }

    #[test]
    fn pause_and_resume_clock_keeps_remaining_time() {
        let mut play = local_play();
        play.set_time_control(Some(TimeControl::new(60_000, 0)));
        play.dispatch(Command::PauseClock);
        let clock = play.clock_snapshot().expect("计时仍存在");
        assert_eq!(clock.active, None, "暂停后不应继续计时");

        std::thread::sleep(Duration::from_millis(30));
        assert!(play.poll().is_empty(), "暂停期间不得超时");
        let frozen = play.clock_snapshot().expect("计时存在").red_ms;
        assert_eq!(frozen, clock.red_ms, "暂停期间剩余时间不得变化");

        play.dispatch(Command::ResumeClock);
        assert_eq!(
            play.clock_snapshot().expect("计时存在").active,
            Some(Color::Red)
        );
    }

    #[test]
    fn timeout_declares_loss_and_stops_clock() {
        let mut play = local_play();
        play.set_time_control(Some(TimeControl::new(20, 0)));
        std::thread::sleep(Duration::from_millis(60));
        let events = play.poll();
        assert!(
            events.iter().any(|event| matches!(
                event,
                PlayEvent::Finished {
                    winner: Some(Color::Black)
                }
            )),
            "红方超时应判黑胜：{events:?}"
        );
        assert_eq!(
            play.snapshot().status,
            Status::Forfeit {
                winner: Color::Black,
                reason: xq_core::ForfeitReason::Timeout
            }
        );
        assert!(
            play.snapshot()
                .clock
                .is_some_and(|clock| clock.active.is_none())
        );
    }

    #[test]
    fn checkmate_by_move_stops_clock() {
        let position =
            parse_xiangqi_fen("4k4/R8/9/9/9/9/9/9/9/1R1K5 w - - 0 1").expect("测试 FEN 合法");
        let mating = position
            .legal_moves()
            .into_iter()
            .find(|mv| {
                let mut next = position;
                next.make_move(*mv).expect("着法合法");
                next.status().is_over()
            })
            .expect("该局面存在一步杀");
        let mut play = Play::new(MatchConfig {
            mode: Mode::Local,
            initial: position,
        })
        .expect("创建本地对局");
        play.set_time_control(Some(TimeControl::new(60_000, 1_000)));

        let events = play.dispatch(Command::Move(mating));
        assert!(
            events
                .iter()
                .any(|event| matches!(event, PlayEvent::Finished { .. })),
            "将死应产生终局事件：{events:?}"
        );
        assert!(
            play.snapshot()
                .clock
                .is_some_and(|clock| clock.active.is_none()),
            "将死后必须停表，避免终局后又被判超时"
        );
    }

    #[test]
    fn mating_move_wins_even_if_clock_already_expired() {
        let position =
            parse_xiangqi_fen("4k4/R8/9/9/9/9/9/9/9/1R1K5 w - - 0 1").expect("测试 FEN 合法");
        let mating = position
            .legal_moves()
            .into_iter()
            .find(|mv| {
                let mut next = position;
                next.make_move(*mv).expect("着法合法");
                next.status().is_over()
            })
            .expect("该局面存在一步杀");
        let mut play = Play::new(MatchConfig {
            mode: Mode::Local,
            initial: position,
        })
        .expect("创建本地对局");
        play.set_time_control(Some(TimeControl::new(1, 0)));
        std::thread::sleep(Duration::from_millis(10));

        let events = play.dispatch(Command::Move(mating));
        assert!(
            events.contains(&PlayEvent::Finished {
                winner: Some(Color::Red)
            }),
            "将死应以棋盘结果为准：{events:?}"
        );
        assert_eq!(
            play.snapshot().status,
            Status::Checkmate { winner: Color::Red },
            "不得把完成将死的一手改判为超时"
        );
        assert!(
            play.snapshot()
                .clock
                .is_some_and(|clock| clock.active.is_none()),
            "终局后必须停表"
        );
    }

    #[test]
    fn undo_switches_clock_back_to_side_to_move() {
        let mut play = local_play();
        play.set_time_control(Some(TimeControl::new(60_000, 0)));
        let mv = first_legal(Position::startpos());
        play.dispatch(Command::Move(mv));
        assert_eq!(
            play.clock_snapshot().expect("计时存在").active,
            Some(Color::Black)
        );

        play.dispatch(Command::Undo);
        assert_eq!(
            play.clock_snapshot().expect("计时存在").active,
            Some(Color::Red),
            "悔棋后应由红方继续计时"
        );
    }

    #[test]
    fn import_clears_stale_clock_and_draw_offer() {
        let mut play = local_play();
        play.set_time_control(Some(TimeControl::new(60_000, 0)));
        play.dispatch(Command::OfferDraw);
        assert!(play.snapshot().draw_offer.is_some());
        let text = play.export_text();

        play.import_text(&text).expect("导入棋谱");
        let snapshot = play.snapshot();
        assert!(snapshot.clock.is_none(), "导入复盘不应保留上一局计时");
        assert!(snapshot.draw_offer.is_none(), "导入复盘不应保留提和");
        assert_eq!(snapshot.status, Status::Ongoing);
    }

    #[test]
    fn teaching_review_searches_position_before_blunder() {
        /// 记录引擎收到的走子方，并返回首个合法着法。
        struct SideRecordingEngine {
            seen: Option<Color>,
        }

        impl Engine for SideRecordingEngine {
            fn name(&self) -> &'static str {
                "side-recording"
            }

            fn best_move(
                &mut self,
                position: &Position,
                _limits: SearchLimits,
            ) -> Result<Move, EngineError> {
                self.seen = Some(position.side_to_move());
                position
                    .legal_moves()
                    .first()
                    .copied()
                    .ok_or(EngineError::NoLegalMove)
            }
        }

        let play = hanging_chariot_play();
        let mut engine = SideRecordingEngine { seen: None };
        let report = play.review_report_with_engine(&mut engine, SearchLimits::new(1, 10));

        assert_eq!(report.marks.len(), 1, "应标出白送车：{report:?}");
        assert_eq!(
            engine.seen,
            Some(Color::Red),
            "推荐着法应搜索失误方（红方）落子前的局面"
        );
        assert!(report.marks[0].best_move.is_some());
    }

    #[test]
    fn engine_failure_freezes_clock_until_reconnect() {
        let AiFixture {
            mut play,
            permit,
            started,
        } = ai_fixture(Color::Black);
        play.set_time_control(Some(TimeControl::new(60_000, 0)));
        play.dispatch(Command::Move(first_legal(Position::startpos())));

        let deadline = Instant::now() + WAIT;
        while !play.ai_paused() && Instant::now() < deadline {
            wait_started(&started);
            release(&permit, Err(EngineError::Backend("引擎崩溃".to_string())));
            poll_until(&mut play, |events| {
                events
                    .iter()
                    .any(|event| matches!(event, PlayEvent::Error(_)))
            });
        }
        assert!(play.ai_paused(), "连续失败应暂停对局");

        let before = play.clock_snapshot().expect("计时存在").black_ms;
        std::thread::sleep(Duration::from_millis(200));
        play.poll();
        let after = play.clock_snapshot().expect("计时存在").black_ms;
        assert!(
            after + 100 >= before,
            "引擎暂停期间 AI 计时应冻结，避免被判超时：{before} -> {after}"
        );
    }

    #[test]
    fn local_resign_and_restart_clear_result() {
        let mut play = local_play();
        let events = play.dispatch(Command::Resign);
        assert!(
            events.contains(&PlayEvent::Finished {
                winner: Some(Color::Black)
            }),
            "红方认输应判黑胜：{events:?}"
        );
        assert_eq!(
            play.snapshot().status,
            Status::Forfeit {
                winner: Color::Black,
                reason: xq_core::ForfeitReason::Resignation
            }
        );
        play.dispatch(Command::Restart);
        assert_eq!(play.snapshot().status, Status::Ongoing);
        assert!(play.snapshot().moves.is_empty());
    }

    #[test]
    fn local_draw_offer_requires_acceptance() {
        let mut play = local_play();
        let events = play.dispatch(Command::OfferDraw);
        assert!(events.contains(&PlayEvent::DrawOffered { by: Color::Red }));
        assert_eq!(play.snapshot().draw_offer, Some(Color::Red));
        assert_eq!(play.snapshot().status, Status::Ongoing);

        let events = play.dispatch(Command::AcceptDraw);
        assert!(
            events.contains(&PlayEvent::Finished { winner: None }),
            "接受提和应结束对局：{events:?}"
        );
        assert_eq!(
            play.snapshot().status,
            Status::Draw {
                reason: xq_core::DrawReason::Agreement
            }
        );
        assert_eq!(play.snapshot().draw_offer, None);
    }

    #[test]
    fn local_draw_offer_can_be_declined() {
        let mut play = local_play();
        play.dispatch(Command::OfferDraw);
        let events = play.dispatch(Command::DeclineDraw);
        assert!(
            events
                .iter()
                .any(|event| matches!(event, PlayEvent::Message(text) if text.contains("拒绝"))),
            "{events:?}"
        );
        assert_eq!(play.snapshot().draw_offer, None);
        assert_eq!(play.snapshot().status, Status::Ongoing);
    }

    #[test]
    fn reconnect_ai_failure_keeps_position_and_never_falls_back() {
        let AiFixture { mut play, .. } = ai_fixture(Color::Red);
        let before = play.snapshot().position;
        let config = PikafishConfig {
            path: Some(PathBuf::from("definitely-missing-pikafish")),
            threads: 1,
            hash_mb: 64,
            skill: None,
        };
        let err = play.reconnect_ai(config).expect_err("缺失引擎必须重连失败");
        assert!(!err.to_string().is_empty());
        assert_eq!(play.snapshot().position, before);
        assert_eq!(play.snapshot().cursor, 0);
        assert!(
            play.snapshot()
                .engine_note
                .as_deref()
                .is_some_and(|note| !note.is_empty()),
            "失败原因应展示给用户"
        );
    }

    #[test]
    fn endgame_conversion_detects_bare_king_and_attacker() {
        let rook = parse_xiangqi_fen("3k5/9/9/9/9/9/9/9/9/4K4 w - - 0 1").expect("FEN 合法");
        assert!(
            !is_endgame_conversion(&rook, Color::Red),
            "只有双王不算必胜收束"
        );

        let rook = parse_xiangqi_fen("3k5/9/9/9/9/9/9/9/9/R3K4 w - - 0 1").expect("FEN 合法");
        assert!(
            is_endgame_conversion(&rook, Color::Red),
            "红车对光将应视为必胜收束"
        );
        assert!(
            !is_endgame_conversion(&rook, Color::Black),
            "黑方无攻击子不成立"
        );

        let defense = parse_xiangqi_fen("3k5/9/9/9/9/9/9/9/4p4/R3K4 w - - 0 1").expect("FEN 合法");
        assert!(
            !is_endgame_conversion(&defense, Color::Red),
            "对方尚有卒时不算光将"
        );
    }

    #[test]
    fn ai_accepts_draw_only_when_not_winning() {
        // 红方（AI）少一车：AI 应接受和棋。
        let losing = parse_xiangqi_fen("4k4/9/9/9/r8/9/9/9/9/4K4 w - - 0 1").expect("FEN 合法");
        let worker = AiWorker::with_engine_strength(Box::new(FirstLegalEngine), StrengthLevel::L3);
        let mut play =
            Play::new_with_worker(losing, Color::Red, None, worker).expect("创建人机对局");
        let events = play.dispatch(Command::OfferDraw);
        assert!(
            events.contains(&PlayEvent::Finished { winner: None }),
            "AI 劣势时应接受和棋：{events:?}"
        );

        // 均势开局：AI 不应接受和棋。
        let worker = AiWorker::with_engine_strength(Box::new(FirstLegalEngine), StrengthLevel::L3);
        let mut play = Play::new_with_worker(Position::startpos(), Color::Red, None, worker)
            .expect("创建人机对局");
        let events = play.dispatch(Command::OfferDraw);
        assert!(
            events
                .iter()
                .any(|event| matches!(event, PlayEvent::Message(text) if text.contains("拒绝"))),
            "均势时 AI 应拒绝和棋：{events:?}"
        );
    }
}
