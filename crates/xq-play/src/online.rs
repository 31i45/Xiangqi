//! 联机玩法：房主权威状态机与后台读写线程。
//!
//! 网络读写全部放在后台线程，界面只通过 [`OnlineGame::poll`] 非阻塞地取事件，
//! 通过 `outbox` 通道投递要发送的消息。线程模型与 `xq-tui` 的联机实现一致：
//! 每端一个读线程、一个写线程，写线程由通道驱动，线程不 join，连接关闭后自然退出。
//!
//! 语义要点：
//! - 房主是权威端，负责校验并广播走子；客户端只发送请求，等待房主确认。
//! - 拒绝任何由客户端伪造的确认/拒绝消息，也忽略握手完成前的走子事件。
//! - 断线后禁止继续落子。
//! - 传输层意外中断时保留席位，在重连窗口内等待对端重连；房主通过
//!   `server_hello` 下发初始局面与棋谱，双方据此恢复整局。
//! - 写线程在 `outbox` 空闲超时后发送心跳 `ping`，读线程收到 `ping` 立即回 `pong`；
//!   `leave` / `close` 会结束写线程，读线程据此上报断线。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use xq_core::{Color, DrawReason, ForfeitReason, Move, Position, Status, parse_xiangqi_fen};
use xq_hub::{RelayMatch, quick_match_relay};
use xq_identity::Identity;
use xq_net::{
    Connection, DrawReason as NetDrawReason, ForfeitReason as NetForfeitReason, GameStatus,
    HostListener, Message, NetError, Side, Transport, accept_client_with_state, connect, join_game,
};
use xq_session::GameSession;

use crate::auth::{authenticate_client, authenticate_host};

/// 主动离开对局时发给对端的提示文本；对端据此进入断线态。
pub const PEER_LEFT: &str = "对手已离开对局";

/// 对端主动关闭连接时的断线原因。
pub const PEER_CLOSED: &str = "对端已关闭连接";

/// 心跳发送失败时的断线原因。
pub const HEARTBEAT_FAILED: &str = "心跳发送失败，连接已断开";

/// 读侧静默超时的断线原因。
pub const HEARTBEAT_TIMEOUT: &str = "心跳超时，连接已断开";

/// 默认心跳间隔。
pub const DEFAULT_HEARTBEAT: Duration = Duration::from_secs(5);

/// 默认重连窗口：断线后等待对端重连的最长时间。
pub const DEFAULT_RECONNECT_WINDOW: Duration = Duration::from_secs(60);

/// 重连超时的断线原因。
const RECONNECT_TIMEOUT: &str = "重连超时，对手已离线";

/// 重连轮询间隔。
const RECONNECT_INTERVAL: Duration = Duration::from_millis(100);

/// 握手读超时，避免半开连接长期占用重连窗口。
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

/// 联机线程配置。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OnlineConfig {
    /// `outbox` 空闲多久后发送一次心跳。
    pub heartbeat: Duration,
    /// 断线后等待重连的最长时间。
    pub reconnect_window: Duration,
}

impl Default for OnlineConfig {
    fn default() -> Self {
        Self {
            heartbeat: DEFAULT_HEARTBEAT,
            reconnect_window: DEFAULT_RECONNECT_WINDOW,
        }
    }
}

impl OnlineConfig {
    /// 以指定心跳间隔构造配置，重连窗口使用默认值。
    #[must_use]
    pub const fn new(heartbeat: Duration) -> Self {
        Self {
            heartbeat,
            reconnect_window: DEFAULT_RECONNECT_WINDOW,
        }
    }
}

/// 本端在联机对局中的角色。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OnlineRole {
    /// 房主：权威端，执红，负责校验并广播走子。
    Host,
    /// 客户端：执黑，只发送走子请求，等待房主确认。
    Client,
}

impl OnlineRole {
    /// 角色的中文名称。
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Host => "房主",
            Self::Client => "客户端",
        }
    }

    /// 协议约定的执方：房主执红，客户端执黑。
    #[must_use]
    pub const fn color(self) -> Color {
        match self {
            Self::Host => Color::Red,
            Self::Client => Color::Black,
        }
    }
}

/// 联机请求类型：悔棋或重开。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RequestKind {
    /// 悔棋一手。
    Undo,
    /// 重开一局。
    Restart,
}

impl RequestKind {
    /// 请求类型的中文名称。
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Undo => "悔棋",
            Self::Restart => "重开",
        }
    }
}

/// 对端连接状态。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PeerStatus {
    /// 未进入联机对局。
    Idle,
    /// 正在通过匹配服务寻找对手。
    Matching,
    /// 已分配角色，等待握手完成。
    Waiting,
    /// 握手完成，对端在线。
    Connected,
    /// 连接中断，正在窗口期内等待重连。
    Reconnecting,
    /// 连接已断开，附可读原因。
    Disconnected(String),
}

/// 网络线程反馈给上层的联机事件。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OnlineEvent {
    /// 快速匹配已分配角色。
    RoleAssigned(OnlineRole),
    /// 握手完成（含重连成功），对局开始；`fen` 为当前局面。
    Connected {
        /// 当前局面 FEN。
        fen: String,
    },
    /// 对局状态恢复（重连后由房主下发），用于重建整局棋谱。
    StateRestored {
        /// 开局局面 FEN。
        initial_fen: String,
        /// 已走完的着法。
        moves: Vec<String>,
    },
    /// 连接中断，正在窗口期内等待重连。
    Reconnecting(String),
    /// 房主收到客户端的走子请求（上层应转交 [`OnlineGame::handle_request`]）。
    MoveRequested(String),
    /// 房主确认并广播了一手走子。
    MoveAccepted {
        /// 被接受的坐标记谱。
        mv: String,
        /// 走子后的局面 FEN。
        fen: String,
    },
    /// 房主拒绝了一手走子。
    MoveRejected {
        /// 被拒绝的坐标记谱。
        mv: String,
        /// 拒绝原因。
        reason: String,
    },
    /// 对端请求悔棋（仅房主收到）。
    UndoRequested,
    /// 对端请求重开（仅房主收到）。
    RestartRequested,
    /// 房主同意了本端的悔棋请求。
    UndoAccepted {
        /// 悔棋后的局面 FEN。
        fen: String,
    },
    /// 房主拒绝了本端的悔棋请求。
    UndoRejected(String),
    /// 房主同意了本端的重开请求。
    RestartAccepted {
        /// 重开后的局面 FEN。
        fen: String,
    },
    /// 房主拒绝了本端的重开请求。
    RestartRejected(String),
    /// 连接已断开。
    Disconnected(String),
    /// 快速匹配失败。
    MatchFailed(String),
    /// 其它错误。
    Error(String),
}

/// 房主侧对局状态镜像，供重连握手读取。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct SessionMirror {
    /// 当前局面 FEN。
    fen: String,
    /// 开局局面 FEN。
    initial_fen: String,
    /// 已走完的着法。
    moves: Vec<String>,
}

impl SessionMirror {
    fn from_session(session: &GameSession) -> Self {
        Self {
            fen: session.fen(),
            initial_fen: session.record().initial_fen.clone(),
            moves: session.record().moves.clone(),
        }
    }
}

/// 房主侧共享的状态镜像。
type SharedMirror = Arc<Mutex<SessionMirror>>;

/// 读取镜像快照；锁中毒时退化为空状态，不阻塞恢复流程。
fn read_mirror(mirror: &SharedMirror) -> SessionMirror {
    mirror.lock().map_or_else(
        |poisoned| poisoned.into_inner().clone(),
        |state| state.clone(),
    )
}

/// 网络线程上报的连接故障。
struct IoSignal {
    /// 产生故障的连接代次；旧代次的信号会被忽略。
    generation: u64,
    /// 可读原因。
    reason: String,
}

/// 一局对局从上层拿到的事件与出站通道。
struct SessionChannels {
    events: Sender<OnlineEvent>,
    outbox: Receiver<Message>,
    replies: Sender<Message>,
    config: OnlineConfig,
}

/// 某一连接代次内读写线程共享的通道。
struct IoContext {
    events: Sender<OnlineEvent>,
    outbox: Arc<Mutex<Receiver<Message>>>,
    replies: Sender<Message>,
    heartbeat: Duration,
    signals: Sender<IoSignal>,
}

/// 中继对局的角色与可选身份。
struct RelaySetup {
    role: OnlineRole,
    name: Option<String>,
    identity: Option<Identity>,
    mirror: SharedMirror,
}

/// 一局联机对局。
///
/// 房主本地维护权威局面，客户端只维护房主同步过来的局面；两者的读写线程
/// 都在构造时启动，上层线程从不直接触碰套接字。
pub struct OnlineGame {
    /// 本地对局会话，保存当前局面与棋谱。
    session: GameSession,
    /// 本端角色；快速匹配期间为 `None`。
    role: Option<OnlineRole>,
    /// 本端执方；快速匹配期间为 `None`。
    my_color: Option<Color>,
    /// 对端连接状态。
    peer: PeerStatus,
    /// 客户端已发出、等待房主确认的走子。
    pending_move: Option<Move>,
    /// 本端已发出、等待对端答复的请求。
    outgoing_request: Option<RequestKind>,
    /// 对端发来、等待本端答复的请求（仅房主）。
    incoming_request: Option<RequestKind>,
    /// 上层发往网络线程的出站消息。
    outbox: Sender<Message>,
    /// 网络线程发来的事件。
    events: Receiver<OnlineEvent>,
    /// 联机线程配置；通道注入模式下仅作记录。
    config: OnlineConfig,
    /// 房主侧状态镜像；客户端不用。
    mirror: SharedMirror,
}

impl OnlineGame {
    /// 房主侧构造：后台线程等待客户端接入并完成握手。
    ///
    /// `listener` 通常来自快速匹配结果；绑定与监听已在调用方完成。
    #[must_use]
    pub fn host(listener: HostListener, fen: String, name: Option<String>) -> Self {
        Self::host_with_config(listener, fen, name, OnlineConfig::default())
    }

    /// 房主侧构造，使用指定心跳配置。
    #[must_use]
    pub fn host_with_config(
        listener: HostListener,
        fen: String,
        name: Option<String>,
        config: OnlineConfig,
    ) -> Self {
        let initial = parse_xiangqi_fen(&fen).unwrap_or_else(|_| Position::startpos());
        let session = GameSession::new(initial);
        let mirror = Arc::new(Mutex::new(SessionMirror::from_session(&session)));
        let host_mirror = Arc::clone(&mirror);
        let (event_tx, event_rx) = mpsc::channel();
        let (outbox_tx, outbox_rx) = mpsc::channel();
        let replies = outbox_tx.clone();
        let _ = thread::spawn(move || {
            run_host(
                listener,
                name,
                event_tx,
                outbox_rx,
                replies,
                config,
                host_mirror,
            );
        });

        Self {
            session,
            role: Some(OnlineRole::Host),
            my_color: Some(OnlineRole::Host.color()),
            peer: PeerStatus::Waiting,
            pending_move: None,
            outgoing_request: None,
            incoming_request: None,
            outbox: outbox_tx,
            events: event_rx,
            config,
            mirror,
        }
    }

    /// 客户端侧构造：后台线程完成握手并读取开局局面。
    #[must_use]
    pub fn client(conn: Connection, name: Option<String>) -> Self {
        Self::client_with_config(conn, name, OnlineConfig::default())
    }

    /// 客户端侧构造，使用指定心跳配置。
    #[must_use]
    pub fn client_with_config(
        conn: Connection,
        name: Option<String>,
        config: OnlineConfig,
    ) -> Self {
        let (event_tx, event_rx) = mpsc::channel();
        let (outbox_tx, outbox_rx) = mpsc::channel();
        let replies = outbox_tx.clone();
        let _ = thread::spawn(move || {
            run_client(conn, name, event_tx, outbox_rx, replies, config);
        });

        Self {
            // 客户端要等 `Connected` 事件带来开局 FEN 后才替换会话。
            session: GameSession::new(Position::startpos()),
            role: Some(OnlineRole::Client),
            my_color: Some(OnlineRole::Client.color()),
            peer: PeerStatus::Waiting,
            pending_move: None,
            outgoing_request: None,
            incoming_request: None,
            outbox: outbox_tx,
            events: event_rx,
            config,
            mirror: Arc::new(Mutex::new(SessionMirror::default())),
        }
    }

    /// 客户端侧构造：后台连接指定地址，握手成功后进入常规客户端流程。
    ///
    /// 连接失败时依次上报匹配失败与断线，构造调用不会被阻塞。
    #[must_use]
    pub(crate) fn lan_client(addr: String, name: Option<String>) -> Self {
        let config = OnlineConfig::default();
        let (event_tx, event_rx) = mpsc::channel();
        let (outbox_tx, outbox_rx) = mpsc::channel();
        let replies = outbox_tx.clone();
        let _ = thread::spawn(move || match connect(addr.as_str()) {
            Ok(conn) => run_client(conn, name, event_tx, outbox_rx, replies, config),
            Err(err) => {
                let reason = err.to_string();
                let _ = event_tx.send(OnlineEvent::MatchFailed(reason.clone()));
                let _ = event_tx.send(OnlineEvent::Disconnected(reason));
            }
        });

        Self {
            session: GameSession::new(Position::startpos()),
            role: Some(OnlineRole::Client),
            my_color: Some(OnlineRole::Client.color()),
            peer: PeerStatus::Waiting,
            pending_move: None,
            outgoing_request: None,
            incoming_request: None,
            outbox: outbox_tx,
            events: event_rx,
            config,
            mirror: Arc::new(Mutex::new(SessionMirror::default())),
        }
    }

    /// 快速匹配（hub 中继）：后台线程连接 hub 并排队，匹配成功后转房主或客户端。
    ///
    /// 中继模式下房主无需公网可达；配对后双方在同一条 hub 连接上完成握手与对局。
    /// 匹配期间 `peer` 为 [`PeerStatus::Matching`]，角色未知；失败时发送
    /// [`OnlineEvent::MatchFailed`]。
    #[must_use]
    pub fn quick_match(hub_addr: String, name: Option<String>) -> Self {
        Self::quick_match_inner(hub_addr, name, None)
    }

    /// 快速匹配，并在正式握手前用设备身份完成签名认证。
    #[must_use]
    pub fn quick_match_authenticated(
        hub_addr: String,
        name: Option<String>,
        identity: Identity,
    ) -> Self {
        Self::quick_match_inner(hub_addr, name, Some(identity))
    }

    /// 以一条已配对的中继连接开始对局。
    ///
    /// `identity` 为 `Some` 时先做签名认证；房主使用开局局面，客户端从房主同步。
    #[must_use]
    pub fn relay_peer(
        conn: Connection,
        role: OnlineRole,
        name: Option<String>,
        identity: Option<Identity>,
    ) -> Self {
        let session = GameSession::new(Position::startpos());
        let mirror = Arc::new(Mutex::new(SessionMirror::from_session(&session)));
        let config = OnlineConfig::default();
        let (event_tx, event_rx) = mpsc::channel();
        let (outbox_tx, outbox_rx) = mpsc::channel();
        let replies = outbox_tx.clone();
        let setup = RelaySetup {
            role,
            name,
            identity,
            mirror: Arc::clone(&mirror),
        };
        let _ = thread::spawn(move || {
            run_relay_peer(
                conn,
                setup,
                SessionChannels {
                    events: event_tx,
                    outbox: outbox_rx,
                    replies,
                    config,
                },
            );
        });

        Self {
            session,
            role: Some(role),
            my_color: Some(role.color()),
            peer: PeerStatus::Waiting,
            pending_move: None,
            outgoing_request: None,
            incoming_request: None,
            outbox: outbox_tx,
            events: event_rx,
            config,
            mirror,
        }
    }

    fn quick_match_inner(
        hub_addr: String,
        name: Option<String>,
        identity: Option<Identity>,
    ) -> Self {
        let config = OnlineConfig::default();
        let session = GameSession::new(Position::startpos());
        let mirror = Arc::new(Mutex::new(SessionMirror::from_session(&session)));
        let host_mirror = Arc::clone(&mirror);
        let (event_tx, event_rx) = mpsc::channel();
        let (outbox_tx, outbox_rx) = mpsc::channel();
        let replies = outbox_tx.clone();
        let _ = thread::spawn(move || match quick_match_relay(&hub_addr, name.clone()) {
            Ok(RelayMatch::Host(peer)) => {
                if event_tx
                    .send(OnlineEvent::RoleAssigned(OnlineRole::Host))
                    .is_err()
                {
                    return;
                }
                run_relay_peer(
                    peer.conn,
                    RelaySetup {
                        role: OnlineRole::Host,
                        name,
                        identity,
                        mirror: host_mirror,
                    },
                    SessionChannels {
                        events: event_tx,
                        outbox: outbox_rx,
                        replies,
                        config,
                    },
                );
            }
            Ok(RelayMatch::Client(peer)) => {
                if event_tx
                    .send(OnlineEvent::RoleAssigned(OnlineRole::Client))
                    .is_err()
                {
                    return;
                }
                run_relay_peer(
                    peer.conn,
                    RelaySetup {
                        role: OnlineRole::Client,
                        name,
                        identity,
                        mirror: host_mirror,
                    },
                    SessionChannels {
                        events: event_tx,
                        outbox: outbox_rx,
                        replies,
                        config,
                    },
                );
            }
            Err(err) => {
                let _ = event_tx.send(OnlineEvent::MatchFailed(err.to_string()));
            }
        });

        Self {
            session,
            role: None,
            my_color: None,
            peer: PeerStatus::Matching,
            pending_move: None,
            outgoing_request: None,
            incoming_request: None,
            outbox: outbox_tx,
            events: event_rx,
            config,
            mirror,
        }
    }

    /// 由已有通道构造，不启动网络线程，供测试注入事件与消息。
    ///
    /// 视为对端已连接，便于直接验证走子状态机。
    #[must_use]
    pub fn with_channels(
        role: OnlineRole,
        my_color: Color,
        events: Receiver<OnlineEvent>,
        outbox: Sender<Message>,
    ) -> Self {
        Self::with_channels_config(role, my_color, events, outbox, OnlineConfig::default())
    }

    /// 由已有通道与心跳配置构造，不启动网络线程。
    ///
    /// 配置可供需要固定心跳间隔的测试记录与复用。
    #[must_use]
    pub fn with_channels_config(
        role: OnlineRole,
        my_color: Color,
        events: Receiver<OnlineEvent>,
        outbox: Sender<Message>,
        config: OnlineConfig,
    ) -> Self {
        Self {
            session: GameSession::new(Position::startpos()),
            role: Some(role),
            my_color: Some(my_color),
            peer: PeerStatus::Connected,
            pending_move: None,
            outgoing_request: None,
            incoming_request: None,
            outbox,
            events,
            config,
            mirror: Arc::new(Mutex::new(SessionMirror::default())),
        }
    }

    /// 非阻塞地取出一个事件并更新本地状态；没有事件时返回 `None`。
    pub fn poll(&mut self) -> Option<OnlineEvent> {
        loop {
            let event = self.events.try_recv().ok()?;
            // 防御：握手完成前的走子事件不应影响局面。
            if self.peer != PeerStatus::Connected
                && matches!(
                    event,
                    OnlineEvent::MoveRequested(_)
                        | OnlineEvent::MoveAccepted { .. }
                        | OnlineEvent::MoveRejected { .. }
                        | OnlineEvent::UndoRequested
                        | OnlineEvent::RestartRequested
                        | OnlineEvent::UndoAccepted { .. }
                        | OnlineEvent::UndoRejected(_)
                        | OnlineEvent::RestartAccepted { .. }
                        | OnlineEvent::RestartRejected(_)
                )
            {
                continue;
            }
            // 防御：确认/拒绝只能由房主产生，房主收到这些消息说明对端违约。
            if self.role == Some(OnlineRole::Host)
                && matches!(
                    event,
                    OnlineEvent::MoveAccepted { .. }
                        | OnlineEvent::MoveRejected { .. }
                        | OnlineEvent::UndoAccepted { .. }
                        | OnlineEvent::UndoRejected(_)
                        | OnlineEvent::RestartAccepted { .. }
                        | OnlineEvent::RestartRejected(_)
                )
            {
                return Some(OnlineEvent::Error(
                    "收到客户端发来的确认/拒绝消息，房主已忽略".to_string(),
                ));
            }
            // 防御：悔棋/重开请求只能由客户端发出，客户端收到说明房主违约。
            if self.role == Some(OnlineRole::Client)
                && matches!(
                    event,
                    OnlineEvent::UndoRequested | OnlineEvent::RestartRequested
                )
            {
                return Some(OnlineEvent::Error(
                    "收到房主发来的请求消息，客户端已忽略".to_string(),
                ));
            }

            match event {
                OnlineEvent::RoleAssigned(role) => {
                    self.role = Some(role);
                    self.my_color = Some(role.color());
                    self.peer = PeerStatus::Waiting;
                    return Some(OnlineEvent::RoleAssigned(role));
                }
                OnlineEvent::Connected { fen } => {
                    self.peer = PeerStatus::Connected;
                    self.pending_move = None;
                    self.outgoing_request = None;
                    self.incoming_request = None;
                    // 仅在尚未走过任何一手时采用握手局面，避免重放事件清空已有棋谱。
                    if self.session.cursor() == 0 {
                        match parse_xiangqi_fen(&fen) {
                            Ok(position) => self.session = GameSession::new(position),
                            Err(err) => {
                                return Some(OnlineEvent::Error(format!(
                                    "开局局面解析失败：{err}"
                                )));
                            }
                        }
                    }
                    return Some(OnlineEvent::Connected { fen });
                }
                OnlineEvent::StateRestored { initial_fen, moves } => {
                    if let Err(message) = self.restore(&initial_fen, &moves) {
                        return Some(OnlineEvent::Error(message));
                    }
                    return Some(OnlineEvent::StateRestored { initial_fen, moves });
                }
                OnlineEvent::Reconnecting(reason) => {
                    self.peer = PeerStatus::Reconnecting;
                    self.pending_move = None;
                    self.outgoing_request = None;
                    self.incoming_request = None;
                    return Some(OnlineEvent::Reconnecting(reason));
                }
                OnlineEvent::MoveRequested(mv) => return Some(OnlineEvent::MoveRequested(mv)),
                OnlineEvent::MoveAccepted { mv, fen } => {
                    let parsed = match mv.parse::<Move>() {
                        Ok(parsed) => parsed,
                        Err(err) => {
                            self.pending_move = None;
                            return Some(OnlineEvent::Error(format!(
                                "对手返回的走法无法解析：{err}"
                            )));
                        }
                    };
                    let expected = if fen.is_empty() {
                        None
                    } else {
                        match parse_xiangqi_fen(&fen) {
                            Ok(position) => Some(position),
                            Err(err) => {
                                self.pending_move = None;
                                return Some(OnlineEvent::Error(format!(
                                    "对手返回的局面无法解析：{err}"
                                )));
                            }
                        }
                    };
                    // 先在局面副本上重放并核对房主下发的局面，避免带病落地。
                    let mut next = self.session.position();
                    if let Err(err) = next.make_move(parsed) {
                        self.pending_move = None;
                        return Some(OnlineEvent::Error(format!("应用对手走子失败：{err}")));
                    }
                    if let Some(expected) = expected
                        && (expected.board() != next.board()
                            || expected.side_to_move() != next.side_to_move())
                    {
                        self.pending_move = None;
                        return Some(OnlineEvent::Error(
                            "对手返回的局面与本地重放结果不一致".to_string(),
                        ));
                    }
                    if let Err(err) = self.session.play(parsed) {
                        self.pending_move = None;
                        return Some(OnlineEvent::Error(format!("应用对手走子失败：{err}")));
                    }
                    self.pending_move = None;
                    return Some(OnlineEvent::MoveAccepted { mv, fen });
                }
                OnlineEvent::MoveRejected { mv, reason } => {
                    self.pending_move = None;
                    return Some(OnlineEvent::MoveRejected { mv, reason });
                }
                OnlineEvent::UndoRequested => {
                    if self.incoming_request.is_some() || self.outgoing_request.is_some() {
                        return Some(OnlineEvent::Error(
                            "已有待处理的请求，已忽略新的悔棋请求".to_string(),
                        ));
                    }
                    self.incoming_request = Some(RequestKind::Undo);
                    return Some(OnlineEvent::UndoRequested);
                }
                OnlineEvent::RestartRequested => {
                    if self.incoming_request.is_some() || self.outgoing_request.is_some() {
                        return Some(OnlineEvent::Error(
                            "已有待处理的请求，已忽略新的重开请求".to_string(),
                        ));
                    }
                    self.incoming_request = Some(RequestKind::Restart);
                    return Some(OnlineEvent::RestartRequested);
                }
                OnlineEvent::UndoAccepted { fen } => {
                    if self.outgoing_request == Some(RequestKind::Restart) {
                        return Some(OnlineEvent::Error(
                            "收到悔棋确认，但本端请求的是重开".to_string(),
                        ));
                    }
                    let mut next = self.session.clone();
                    if !next.undo() {
                        self.outgoing_request = None;
                        return Some(OnlineEvent::Error("没有可悔的棋".to_string()));
                    }
                    if !fen.is_empty() {
                        match parse_xiangqi_fen(&fen) {
                            Ok(expected)
                                if expected.board() == next.position().board()
                                    && expected.side_to_move()
                                        == next.position().side_to_move() => {}
                            Ok(_) => {
                                self.outgoing_request = None;
                                return Some(OnlineEvent::Error(
                                    "对手返回的悔棋局面与本地重放结果不一致".to_string(),
                                ));
                            }
                            Err(err) => {
                                self.outgoing_request = None;
                                return Some(OnlineEvent::Error(format!(
                                    "对手返回的悔棋局面无法解析：{err}"
                                )));
                            }
                        }
                    }
                    self.session = next;
                    self.pending_move = None;
                    self.outgoing_request = None;
                    return Some(OnlineEvent::UndoAccepted { fen });
                }
                OnlineEvent::UndoRejected(reason) => match self.outgoing_request {
                    Some(RequestKind::Undo) => {
                        self.outgoing_request = None;
                        return Some(OnlineEvent::UndoRejected(reason));
                    }
                    Some(RequestKind::Restart) => {
                        return Some(OnlineEvent::Error(
                            "收到悔棋拒绝，但本端请求的是重开".to_string(),
                        ));
                    }
                    None => {
                        return Some(OnlineEvent::Error("收到未请求的悔棋拒绝".to_string()));
                    }
                },
                OnlineEvent::RestartAccepted { fen } => {
                    if self.outgoing_request == Some(RequestKind::Undo) {
                        return Some(OnlineEvent::Error(
                            "收到重开确认，但本端请求的是悔棋".to_string(),
                        ));
                    }
                    match parse_xiangqi_fen(&fen) {
                        Ok(position) => {
                            self.session = GameSession::new(position);
                            self.pending_move = None;
                            self.outgoing_request = None;
                            return Some(OnlineEvent::RestartAccepted { fen });
                        }
                        Err(err) => {
                            self.outgoing_request = None;
                            return Some(OnlineEvent::Error(format!(
                                "对手返回的重开局面无法解析：{err}"
                            )));
                        }
                    }
                }
                OnlineEvent::RestartRejected(reason) => match self.outgoing_request {
                    Some(RequestKind::Restart) => {
                        self.outgoing_request = None;
                        return Some(OnlineEvent::RestartRejected(reason));
                    }
                    Some(RequestKind::Undo) => {
                        return Some(OnlineEvent::Error(
                            "收到重开拒绝，但本端请求的是悔棋".to_string(),
                        ));
                    }
                    None => {
                        return Some(OnlineEvent::Error("收到未请求的重开拒绝".to_string()));
                    }
                },
                OnlineEvent::Disconnected(reason) => {
                    self.peer = PeerStatus::Disconnected(reason.clone());
                    self.pending_move = None;
                    self.outgoing_request = None;
                    self.incoming_request = None;
                    return Some(OnlineEvent::Disconnected(reason));
                }
                OnlineEvent::MatchFailed(reason) => {
                    self.peer = PeerStatus::Idle;
                    self.pending_move = None;
                    self.outgoing_request = None;
                    self.incoming_request = None;
                    return Some(OnlineEvent::MatchFailed(reason));
                }
                OnlineEvent::Error(message) => return Some(OnlineEvent::Error(message)),
            }
        }
    }

    /// 走一手：房主校验并广播，客户端只发送请求。
    ///
    /// 返回 `false` 表示未连接、未轮到本端、已有在途走子或发送失败。
    pub fn play(&mut self, mv: Move) -> bool {
        if !self.is_my_turn() {
            return false;
        }
        match self.role {
            Some(OnlineRole::Host) => {
                if self.session.play(mv).is_err() {
                    return false;
                }
                self.sync_mirror();
                let message = Message::MoveAccepted {
                    mv: mv.to_string(),
                    fen: self.session.fen(),
                    status: net_status(self.session.status()),
                };
                self.outbox.send(message).is_ok()
            }
            Some(OnlineRole::Client) => {
                let message = Message::MoveRequest { mv: mv.to_string() };
                if self.outbox.send(message).is_err() {
                    return false;
                }
                self.pending_move = Some(mv);
                true
            }
            None => false,
        }
    }

    /// 房主处理一手来自客户端的走子请求。
    ///
    /// 合法则落地并广播 `MoveAccepted`，否则回 `MoveRejected`；
    /// 返回的事件供上层显示。房主只接受对端（客户端）该走的那一手。
    pub fn handle_request(&mut self, mv_text: &str) -> OnlineEvent {
        if self.role != Some(OnlineRole::Host) {
            return self.reject_request(mv_text, "只有房主可以处理走子请求".to_string());
        }
        if self.peer != PeerStatus::Connected {
            return self.reject_request(mv_text, "对手尚未连接".to_string());
        }
        if self.incoming_request.is_some() {
            return self.reject_request(mv_text, "正在处理对手的请求".to_string());
        }

        let mv = match mv_text.parse::<Move>() {
            Ok(mv) => mv,
            Err(err) => {
                return self.reject_request(mv_text, format!("走法无法解析：{err}"));
            }
        };
        if Some(self.session.position().side_to_move()) != self.my_color.map(Color::opposite) {
            return self.reject_request(mv_text, "还没轮到你走子".to_string());
        }

        match self.session.play(mv) {
            Ok(()) => {
                self.sync_mirror();
                let fen = self.session.fen();
                let _ = self.outbox.send(Message::MoveAccepted {
                    mv: mv.to_string(),
                    fen: fen.clone(),
                    status: net_status(self.session.status()),
                });
                OnlineEvent::MoveAccepted {
                    mv: mv.to_string(),
                    fen,
                }
            }
            Err(err) => self.reject_request(mv_text, err.to_string()),
        }
    }

    /// 回绝一手请求并发回 `MoveRejected`。
    fn reject_request(&mut self, mv_text: &str, reason: String) -> OnlineEvent {
        let _ = self.outbox.send(Message::MoveRejected {
            mv: mv_text.to_string(),
            reason: reason.clone(),
        });
        OnlineEvent::MoveRejected {
            mv: mv_text.to_string(),
            reason,
        }
    }

    /// 本地对局会话。
    #[must_use]
    pub fn session(&self) -> &GameSession {
        &self.session
    }

    /// 当前局面 FEN。
    #[must_use]
    pub fn fen(&self) -> String {
        self.session.fen()
    }

    /// 本端执方；快速匹配期间为 `None`。
    #[must_use]
    pub const fn my_color(&self) -> Option<Color> {
        self.my_color
    }

    /// 对端连接状态。
    #[must_use]
    pub fn peer(&self) -> &PeerStatus {
        &self.peer
    }

    /// 客户端等待确认的走子；房主始终为 `None`。
    #[must_use]
    pub const fn pending(&self) -> Option<Move> {
        self.pending_move
    }

    /// 本端角色；快速匹配期间为 `None`。
    #[must_use]
    pub const fn role(&self) -> Option<OnlineRole> {
        self.role
    }

    /// 当前联机线程的心跳配置。
    #[must_use]
    pub const fn config(&self) -> OnlineConfig {
        self.config
    }

    /// 本端已发出、等待对端答复的请求。
    #[must_use]
    pub const fn outgoing_request(&self) -> Option<RequestKind> {
        self.outgoing_request
    }

    /// 对端发来、等待本端答复的请求（仅房主）。
    #[must_use]
    pub const fn incoming_request(&self) -> Option<RequestKind> {
        self.incoming_request
    }

    /// 是否轮到本端落子。
    #[must_use]
    pub fn is_my_turn(&self) -> bool {
        self.peer == PeerStatus::Connected
            && self.pending_move.is_none()
            && self.outgoing_request.is_none()
            && self.incoming_request.is_none()
            && Some(self.session.position().side_to_move()) == self.my_color
    }

    /// 客户端请求悔棋：发送请求并等待房主答复。
    pub fn send_undo_request(&mut self) -> Result<(), String> {
        self.send_request(RequestKind::Undo)
    }

    /// 客户端请求重开：发送请求并等待房主答复。
    pub fn send_restart_request(&mut self) -> Result<(), String> {
        self.send_request(RequestKind::Restart)
    }

    /// 房主执行悔棋并广播新局面。
    ///
    /// 客户端由 [`OnlineGame::poll`] 应用房主下发的 `UndoAccepted`。
    pub fn apply_undo(&mut self) -> Result<String, String> {
        self.require_connected()?;
        if self.pending_move.is_some() {
            return Err("有走子在途，无法悔棋".to_string());
        }
        if self.session.cursor() == 0 {
            return Err("没有可悔的棋".to_string());
        }
        self.session.undo();
        self.sync_mirror();
        let fen = self.session.fen();
        self.incoming_request = None;
        self.outgoing_request = None;
        let _ = self.outbox.send(Message::UndoAccepted {
            fen: fen.clone(),
            status: net_status(self.session.status()),
        });
        Ok(fen)
    }

    /// 房主重开一局并广播开局局面。
    pub fn apply_restart(&mut self) -> Result<String, String> {
        self.require_connected()?;
        let initial = self
            .session
            .record()
            .initial_position()
            .map_err(|err| format!("初始局面无法解析：{err}"))?;
        self.session = GameSession::new(initial);
        self.sync_mirror();
        let fen = self.session.fen();
        self.pending_move = None;
        self.outgoing_request = None;
        self.incoming_request = None;
        let _ = self.outbox.send(Message::RestartAccepted {
            fen: fen.clone(),
            status: net_status(self.session.status()),
        });
        Ok(fen)
    }

    /// 房主同意对端请求：执行并广播结果。
    ///
    /// 若请求在当前局面下无法执行，会自动回绝对端并返回错误原因。
    pub fn accept_incoming(&mut self) -> Result<(RequestKind, String), String> {
        if self.role != Some(OnlineRole::Host) {
            return Err("只有房主可以确认请求".to_string());
        }
        let kind = self
            .incoming_request
            .ok_or_else(|| "没有待处理的请求".to_string())?;
        let result = match kind {
            RequestKind::Undo => self.apply_undo(),
            RequestKind::Restart => self.apply_restart(),
        };
        match result {
            Ok(fen) => Ok((kind, fen)),
            Err(reason) => {
                self.incoming_request = None;
                let _ = self.outbox.send(match kind {
                    RequestKind::Undo => Message::UndoRejected {
                        reason: reason.clone(),
                    },
                    RequestKind::Restart => Message::RestartRejected {
                        reason: reason.clone(),
                    },
                });
                Err(reason)
            }
        }
    }

    /// 房主回绝对端请求并通知原因。
    pub fn decline_incoming(&mut self) -> Result<RequestKind, String> {
        if self.role != Some(OnlineRole::Host) {
            return Err("只有房主可以回绝请求".to_string());
        }
        let kind = self
            .incoming_request
            .ok_or_else(|| "没有待处理的请求".to_string())?;
        self.incoming_request = None;
        let _ = self.outbox.send(match kind {
            RequestKind::Undo => Message::UndoRejected {
                reason: String::new(),
            },
            RequestKind::Restart => Message::RestartRejected {
                reason: String::new(),
            },
        });
        Ok(kind)
    }

    /// 发送一条请求消息并记录在途状态；仅客户端可用。
    fn send_request(&mut self, kind: RequestKind) -> Result<(), String> {
        if self.role != Some(OnlineRole::Client) {
            return Err("房主可直接执行悔棋或重开".to_string());
        }
        self.require_connected()?;
        if self.pending_move.is_some() {
            return Err("有走子在途，无法发起请求".to_string());
        }
        if self.outgoing_request.is_some() {
            return Err("已发起请求，等待对手答复".to_string());
        }
        if self.incoming_request.is_some() {
            return Err("请先处理对手的请求".to_string());
        }
        let message = match kind {
            RequestKind::Undo => Message::UndoRequest,
            RequestKind::Restart => Message::RestartRequest,
        };
        self.outbox
            .send(message)
            .map_err(|_| "发送请求失败，连接已断开".to_string())?;
        self.outgoing_request = Some(kind);
        Ok(())
    }

    /// 依据对端下发的初始局面与着法重建本地棋谱。
    ///
    /// `initial_fen` 为空表示没有可恢复的状态，直接返回成功。
    fn restore(&mut self, initial_fen: &str, moves: &[String]) -> Result<(), String> {
        if initial_fen.is_empty() {
            return Ok(());
        }
        let initial = parse_xiangqi_fen(initial_fen)
            .map_err(|err| format!("恢复对局失败：初始局面无法解析：{err}"))?;
        let mut session = GameSession::new(initial);
        for (index, text) in moves.iter().enumerate() {
            let mv = text
                .parse::<Move>()
                .map_err(|err| format!("恢复对局失败：第 {} 手无法解析：{err}", index + 1))?;
            session
                .play(mv)
                .map_err(|err| format!("恢复对局失败：第 {} 手无法重放：{err}", index + 1))?;
        }
        self.session = session;
        self.pending_move = None;
        Ok(())
    }

    /// 把本地会话同步到房主侧状态镜像。
    fn sync_mirror(&self) {
        if let Ok(mut state) = self.mirror.lock() {
            *state = SessionMirror::from_session(&self.session);
        }
    }

    fn require_connected(&self) -> Result<(), String> {
        if self.peer == PeerStatus::Connected {
            Ok(())
        } else {
            Err("连接已断开".to_string())
        }
    }

    /// 主动离开对局：通知对端结束对局并清空在途状态。
    ///
    /// 发送协议生命周期消息 `leave`，对端据此进入断线态；写线程发送后退出，
    /// 本地立即置为断线并禁止继续落子。
    pub fn leave(&mut self) {
        let _ = self.outbox.send(Message::Leave);
        self.peer = PeerStatus::Disconnected(PEER_LEFT.to_string());
        self.pending_move = None;
    }
}

/// 普通消息发送失败时的断线原因。
const WRITE_FAILED: &str = "发送失败，连接已断开";

/// 房主握手线程主体：首次接入后进入常驻监督循环，断线时保留席位等待重连。
fn run_host(
    listener: HostListener,
    name: Option<String>,
    events: Sender<OnlineEvent>,
    outbox: Receiver<Message>,
    replies: Sender<Message>,
    config: OnlineConfig,
    mirror: SharedMirror,
) {
    let mut conn = match listener.accept() {
        Ok(conn) => conn,
        Err(err) => {
            let _ = events.send(OnlineEvent::Disconnected(format!(
                "等待对手连接失败：{err}"
            )));
            return;
        }
    };
    let _ = conn.set_read_timeout(Some(HANDSHAKE_TIMEOUT));
    let state = read_mirror(&mirror);
    if let Err(err) = accept_client_with_state(
        &mut conn,
        &state.fen,
        &state.initial_fen,
        &state.moves,
        name.clone(),
    ) {
        report_failure(&events, &err);
        return;
    }
    if !announce_state(&events, &state) {
        return;
    }
    supervise_host(
        listener,
        name,
        SessionChannels {
            events,
            outbox,
            replies,
            config,
        },
        mirror,
        conn,
    );
}

/// 房主侧监督循环：管理读写线程的代次，处理断线与重连。
fn supervise_host(
    listener: HostListener,
    name: Option<String>,
    channels: SessionChannels,
    mirror: SharedMirror,
    conn: Connection,
) {
    let SessionChannels {
        events,
        outbox,
        replies,
        config,
    } = channels;
    let (signal_tx, signal_rx) = mpsc::channel();
    let ctx = IoContext {
        events: events.clone(),
        outbox: Arc::new(Mutex::new(outbox)),
        replies,
        heartbeat: config.heartbeat,
        signals: signal_tx,
    };
    let mut generation = 0u64;
    let mut stop = Arc::new(AtomicBool::new(false));
    let mut writer = match spawn_generation(conn, generation, &ctx, &stop) {
        Ok(handle) => handle,
        Err(err) => {
            report_failure(&events, &err);
            return;
        }
    };

    loop {
        let signal = match signal_rx.recv() {
            Ok(signal) => signal,
            Err(_) => return,
        };
        if signal.generation != generation {
            continue;
        }
        if events
            .send(OnlineEvent::Reconnecting(signal.reason))
            .is_err()
        {
            return;
        }
        stop.store(true, Ordering::Relaxed);
        let _ = writer.join();

        if let Err(err) = listener.set_nonblocking(true) {
            let _ = events.send(OnlineEvent::Disconnected(format!("无法等待重连：{err}")));
            return;
        }
        let deadline = Instant::now() + config.reconnect_window;
        let mut next = None;
        while Instant::now() < deadline {
            match listener.try_accept() {
                Ok(Some(mut conn)) => {
                    let _ = conn.set_nonblocking(false);
                    let _ = conn.set_read_timeout(Some(HANDSHAKE_TIMEOUT));
                    let state = read_mirror(&mirror);
                    match accept_client_with_state(
                        &mut conn,
                        &state.fen,
                        &state.initial_fen,
                        &state.moves,
                        name.clone(),
                    ) {
                        Ok(_) => {
                            let _ = conn.set_read_timeout(None);
                            next = Some(conn);
                            break;
                        }
                        Err(err) => {
                            let _ = events.send(OnlineEvent::Error(err.to_string()));
                        }
                    }
                }
                Ok(None) => thread::sleep(RECONNECT_INTERVAL),
                Err(err) => {
                    let _ = events.send(OnlineEvent::Error(err.to_string()));
                    thread::sleep(RECONNECT_INTERVAL);
                }
            }
        }

        let Some(conn) = next else {
            let _ = events.send(OnlineEvent::Disconnected(RECONNECT_TIMEOUT.to_string()));
            return;
        };
        drain_outbox(&ctx.outbox);
        generation += 1;
        let state = read_mirror(&mirror);
        if !announce_state(&events, &state) {
            return;
        }
        stop = Arc::new(AtomicBool::new(false));
        writer = match spawn_generation(conn, generation, &ctx, &stop) {
            Ok(handle) => handle,
            Err(err) => {
                report_failure(&events, &err);
                return;
            }
        };
    }
}

/// 客户端握手线程主体：首次握手后进入常驻监督循环，断线自动重连。
fn run_client(
    conn: Connection,
    name: Option<String>,
    events: Sender<OnlineEvent>,
    outbox: Receiver<Message>,
    replies: Sender<Message>,
    config: OnlineConfig,
) {
    let addr = conn
        .peer_addr()
        .map_or_else(|_| String::new(), |addr| addr.to_string());
    let mut conn = conn;
    let _ = conn.set_read_timeout(Some(HANDSHAKE_TIMEOUT));
    let info = match join_game(&mut conn, name.clone()) {
        Ok(info) => info,
        Err(err) => {
            report_failure(&events, &err);
            return;
        }
    };
    let state = SessionMirror {
        fen: info.fen,
        initial_fen: info.initial_fen,
        moves: info.moves,
    };
    if !announce_state(&events, &state) {
        return;
    }
    supervise_client(
        addr,
        name,
        SessionChannels {
            events,
            outbox,
            replies,
            config,
        },
        conn,
    );
}

/// 中继对局：在已配对的连接上完成认证与握手，随后进入无重连的收发循环。
fn run_relay_peer(mut conn: Connection, setup: RelaySetup, channels: SessionChannels) {
    let RelaySetup {
        role,
        name,
        identity,
        mirror,
    } = setup;
    let events = &channels.events;
    if let Some(identity) = identity.as_ref() {
        let result = match role {
            OnlineRole::Host => authenticate_host(&mut conn, identity),
            OnlineRole::Client => authenticate_client(&mut conn, identity),
        };
        if let Err(err) = result {
            report_failure(events, &err);
            return;
        }
    }

    let state = match role {
        OnlineRole::Host => {
            let state = read_mirror(&mirror);
            if let Err(err) = accept_client_with_state(
                &mut conn,
                &state.fen,
                &state.initial_fen,
                &state.moves,
                name,
            ) {
                report_failure(events, &err);
                return;
            }
            state
        }
        OnlineRole::Client => {
            let info = match join_game(&mut conn, name) {
                Ok(info) => info,
                Err(err) => {
                    report_failure(events, &err);
                    return;
                }
            };
            SessionMirror {
                fen: info.fen,
                initial_fen: info.initial_fen,
                moves: info.moves,
            }
        }
    };
    if !announce_state(events, &state) {
        return;
    }
    run_without_reconnect(channels, conn);
}

/// 中继模式不支持跨连接恢复：任一代次断开即上报断线。
fn run_without_reconnect(channels: SessionChannels, conn: Connection) {
    let SessionChannels {
        events,
        outbox,
        replies,
        config,
    } = channels;
    let (signal_tx, signal_rx) = mpsc::channel();
    let ctx = IoContext {
        events: events.clone(),
        outbox: Arc::new(Mutex::new(outbox)),
        replies,
        heartbeat: config.heartbeat,
        signals: signal_tx,
    };
    let stop = Arc::new(AtomicBool::new(false));
    if let Err(err) = spawn_generation(conn, 0, &ctx, &stop) {
        report_failure(&events, &err);
        return;
    }
    // 释放本函数持有的发送端：读写线程都退出后 `recv` 才会返回错误。
    drop(ctx);
    match signal_rx.recv() {
        Ok(signal) if signal.generation == 0 => {
            let _ = events.send(OnlineEvent::Disconnected(signal.reason));
        }
        Ok(_) | Err(_) => {}
    }
}

/// 客户端侧监督循环：断线后按固定间隔重连，成功后由房主恢复棋谱。
fn supervise_client(
    addr: String,
    name: Option<String>,
    channels: SessionChannels,
    conn: Connection,
) {
    let SessionChannels {
        events,
        outbox,
        replies,
        config,
    } = channels;
    let (signal_tx, signal_rx) = mpsc::channel();
    let ctx = IoContext {
        events: events.clone(),
        outbox: Arc::new(Mutex::new(outbox)),
        replies,
        heartbeat: config.heartbeat,
        signals: signal_tx,
    };
    let mut generation = 0u64;
    let mut stop = Arc::new(AtomicBool::new(false));
    let mut writer = match spawn_generation(conn, generation, &ctx, &stop) {
        Ok(handle) => handle,
        Err(err) => {
            report_failure(&events, &err);
            return;
        }
    };

    loop {
        let signal = match signal_rx.recv() {
            Ok(signal) => signal,
            Err(_) => return,
        };
        if signal.generation != generation {
            continue;
        }
        if events
            .send(OnlineEvent::Reconnecting(signal.reason))
            .is_err()
        {
            return;
        }
        stop.store(true, Ordering::Relaxed);
        let _ = writer.join();

        let deadline = Instant::now() + config.reconnect_window;
        let mut next = None;
        while Instant::now() < deadline {
            if addr.is_empty() {
                break;
            }
            match connect(addr.as_str()) {
                Ok(mut conn) => {
                    let remaining = deadline
                        .saturating_duration_since(Instant::now())
                        .clamp(Duration::from_millis(50), HANDSHAKE_TIMEOUT);
                    let _ = conn.set_read_timeout(Some(remaining));
                    match join_game(&mut conn, name.clone()) {
                        Ok(info) => {
                            let _ = conn.set_read_timeout(None);
                            next = Some((conn, info));
                            break;
                        }
                        Err(err) => {
                            let _ = events.send(OnlineEvent::Error(err.to_string()));
                            thread::sleep(RECONNECT_INTERVAL);
                        }
                    }
                }
                Err(_) => thread::sleep(RECONNECT_INTERVAL),
            }
        }

        let Some((conn, info)) = next else {
            let _ = events.send(OnlineEvent::Disconnected(RECONNECT_TIMEOUT.to_string()));
            return;
        };
        drain_outbox(&ctx.outbox);
        generation += 1;
        let state = SessionMirror {
            fen: info.fen,
            initial_fen: info.initial_fen,
            moves: info.moves,
        };
        if !announce_state(&events, &state) {
            return;
        }
        stop = Arc::new(AtomicBool::new(false));
        writer = match spawn_generation(conn, generation, &ctx, &stop) {
            Ok(handle) => handle,
            Err(err) => {
                report_failure(&events, &err);
                return;
            }
        };
    }
}

/// 通知上层当前对局状态，并进入已连接态；发送失败表示界面已关闭。
fn announce_state(events: &Sender<OnlineEvent>, state: &SessionMirror) -> bool {
    if events
        .send(OnlineEvent::StateRestored {
            initial_fen: state.initial_fen.clone(),
            moves: state.moves.clone(),
        })
        .is_err()
    {
        return false;
    }
    events
        .send(OnlineEvent::Connected {
            fen: state.fen.clone(),
        })
        .is_ok()
}

/// 丢弃重连前积压的出站消息，避免在恢复后的连接上重复下发。
fn drain_outbox(outbox: &Arc<Mutex<Receiver<Message>>>) {
    if let Ok(receiver) = outbox.lock() {
        while receiver.try_recv().is_ok() {}
    }
}

/// 握手失败：先报错误，再报断开，保证上层能退出连接态。
fn report_failure(tx: &Sender<OnlineEvent>, err: &NetError) {
    let reason = err.to_string();
    let _ = tx.send(OnlineEvent::Error(reason.clone()));
    let _ = tx.send(OnlineEvent::Disconnected(reason));
}

/// 读侧静默上限：心跳间隔的三倍，至少 1 秒。
///
/// 超过该时长没有收到任何消息即视为半开连接，由读线程上报重连信号。
fn silence_timeout(heartbeat: Duration) -> Duration {
    heartbeat.saturating_mul(3).max(Duration::from_secs(1))
}

/// 为一连接代次启动一读一写两个后台线程，返回写线程句柄。
fn spawn_generation(
    conn: Connection,
    generation: u64,
    ctx: &IoContext,
    stop: &Arc<AtomicBool>,
) -> Result<thread::JoinHandle<()>, NetError> {
    conn.set_read_timeout(Some(silence_timeout(ctx.heartbeat)))?;
    let writer_conn = conn.try_clone()?;

    let reader_events = ctx.events.clone();
    let reader_replies = ctx.replies.clone();
    let reader_signals = ctx.signals.clone();
    let reader_stop = Arc::clone(stop);
    let _ = thread::spawn(move || {
        let mut conn = conn;
        run_reader(
            &mut conn,
            reader_events,
            reader_replies,
            generation,
            reader_signals,
            reader_stop,
        );
    });

    let writer_outbox = Arc::clone(&ctx.outbox);
    let writer_signals = ctx.signals.clone();
    let writer_stop = Arc::clone(stop);
    let heartbeat = ctx.heartbeat;
    Ok(thread::spawn(move || {
        let mut writer_conn = writer_conn;
        run_writer(
            &mut writer_conn,
            writer_outbox,
            heartbeat,
            generation,
            writer_signals,
            writer_stop,
        );
    }))
}

/// 写线程：转发 `outbox` 消息，空闲超时发送心跳，`leave` / `close` 后退出。
///
/// 发送失败时通过 `signals` 上报当前代次，由监督线程决定是否重连。
fn run_writer<T: Transport>(
    writer: &mut T,
    outbox: Arc<Mutex<Receiver<Message>>>,
    heartbeat: Duration,
    generation: u64,
    signals: Sender<IoSignal>,
    stop: Arc<AtomicBool>,
) {
    let slice = heartbeat
        .min(Duration::from_millis(100))
        .max(Duration::from_millis(1));
    let mut idle = Duration::ZERO;
    loop {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        let received = {
            let receiver = match outbox.lock() {
                Ok(receiver) => receiver,
                Err(poisoned) => poisoned.into_inner(),
            };
            receiver.recv_timeout(slice)
        };
        match received {
            Ok(Message::Leave) => {
                let _ = writer.send(&Message::Leave);
                return;
            }
            Ok(Message::Close) => {
                let _ = writer.send(&Message::Close);
                return;
            }
            Ok(message) => {
                idle = Duration::ZERO;
                if writer.send(&message).is_err() {
                    let _ = signals.send(IoSignal {
                        generation,
                        reason: WRITE_FAILED.to_string(),
                    });
                    return;
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                idle += slice;
                if idle >= heartbeat {
                    idle = Duration::ZERO;
                    if writer.send(&Message::Ping).is_err() {
                        let _ = signals.send(IoSignal {
                            generation,
                            reason: HEARTBEAT_FAILED.to_string(),
                        });
                        return;
                    }
                }
            }
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

/// 读线程：把对端消息翻译成上层事件，并即时回复心跳。
///
/// 传输错误通过 `signals` 上报当前代次，由监督线程决定是否重连；
/// 对端主动 `leave` / `close` 仍直接上报断线。
fn run_reader<T: Transport>(
    conn: &mut T,
    events: Sender<OnlineEvent>,
    replies: Sender<Message>,
    generation: u64,
    signals: Sender<IoSignal>,
    stop: Arc<AtomicBool>,
) {
    loop {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        let received = conn.recv();
        // 监督线程可能已切换到新连接：旧代次不得再注入事件。
        if stop.load(Ordering::Relaxed) {
            return;
        }
        match received {
            Ok(Message::Ping) => {
                if replies.send(Message::Pong).is_err() {
                    break;
                }
            }
            Ok(Message::Pong) => {}
            Ok(Message::MoveRequest { mv }) => {
                if events.send(OnlineEvent::MoveRequested(mv)).is_err() {
                    break;
                }
            }
            Ok(Message::MoveAccepted { mv, fen, .. }) => {
                if events.send(OnlineEvent::MoveAccepted { mv, fen }).is_err() {
                    break;
                }
            }
            Ok(Message::MoveRejected { mv, reason }) => {
                if events
                    .send(OnlineEvent::MoveRejected { mv, reason })
                    .is_err()
                {
                    break;
                }
            }
            Ok(Message::UndoRequest) => {
                if events.send(OnlineEvent::UndoRequested).is_err() {
                    break;
                }
            }
            Ok(Message::UndoAccepted { fen, .. }) => {
                if events.send(OnlineEvent::UndoAccepted { fen }).is_err() {
                    break;
                }
            }
            Ok(Message::UndoRejected { reason }) => {
                if events.send(OnlineEvent::UndoRejected(reason)).is_err() {
                    break;
                }
            }
            Ok(Message::RestartRequest) => {
                if events.send(OnlineEvent::RestartRequested).is_err() {
                    break;
                }
            }
            Ok(Message::RestartAccepted { fen, .. }) => {
                if events.send(OnlineEvent::RestartAccepted { fen }).is_err() {
                    break;
                }
            }
            Ok(Message::RestartRejected { reason }) => {
                if events.send(OnlineEvent::RestartRejected(reason)).is_err() {
                    break;
                }
            }
            Ok(Message::Error { message }) => {
                // 对局开始后的 error 只用于「对端离开」，据此进入断线态。
                let event = if message == PEER_LEFT {
                    OnlineEvent::Disconnected(message)
                } else {
                    OnlineEvent::Error(message)
                };
                if events.send(event).is_err() {
                    break;
                }
            }
            Ok(Message::Leave) => {
                if events
                    .send(OnlineEvent::Disconnected(PEER_LEFT.to_string()))
                    .is_err()
                {
                    break;
                }
            }
            Ok(Message::Close) => {
                let _ = events.send(OnlineEvent::Disconnected(PEER_CLOSED.to_string()));
                break;
            }
            Ok(other) => {
                let message = format!("收到意外消息：{other:?}");
                if events.send(OnlineEvent::Error(message)).is_err() {
                    break;
                }
            }
            Err(NetError::Timeout) => {
                // 半开连接：对端长时间静默。交给监督线程按既有流程重连。
                let _ = signals.send(IoSignal {
                    generation,
                    reason: HEARTBEAT_TIMEOUT.to_string(),
                });
                break;
            }
            Err(err @ NetError::MessageTooLarge { .. }) => {
                // 超长消息属于不可恢复的协议错误：直接断线，不触发重连。
                let _ = events.send(OnlineEvent::Disconnected(format!("对端消息过大：{err}")));
                break;
            }
            Err(err) => {
                let _ = signals.send(IoSignal {
                    generation,
                    reason: err.to_string(),
                });
                break;
            }
        }
    }
}

/// 规则层状态转换为网络层状态。
fn net_status(status: Status) -> GameStatus {
    match status {
        Status::Ongoing => GameStatus::Ongoing,
        Status::Check => GameStatus::Check,
        Status::Checkmate { winner } => GameStatus::Checkmate {
            winner: net_side(winner),
        },
        Status::Stalemate { winner } => GameStatus::Stalemate {
            winner: net_side(winner),
        },
        Status::Draw { reason } => GameStatus::Draw {
            reason: match reason {
                DrawReason::InsufficientMaterial => NetDrawReason::InsufficientMaterial,
                DrawReason::SixtyMoveRule => NetDrawReason::SixtyMoveRule,
                DrawReason::ThreefoldRepetition => NetDrawReason::ThreefoldRepetition,
                DrawReason::MutualProhibitedMoves => NetDrawReason::MutualProhibitedMoves,
                DrawReason::Agreement => NetDrawReason::Agreement,
            },
        },
        Status::Forfeit { winner, reason } => GameStatus::Forfeit {
            winner: net_side(winner),
            reason: match reason {
                ForfeitReason::PerpetualCheck => NetForfeitReason::PerpetualCheck,
                ForfeitReason::PerpetualMateThreat => NetForfeitReason::PerpetualMateThreat,
                ForfeitReason::PerpetualChase => NetForfeitReason::PerpetualChase,
                ForfeitReason::PerpetualCheckAndChase => NetForfeitReason::PerpetualCheckAndChase,
                ForfeitReason::PerpetualCheckAndMateThreat => {
                    NetForfeitReason::PerpetualCheckAndMateThreat
                }
                ForfeitReason::PerpetualMateThreatAndChase => {
                    NetForfeitReason::PerpetualMateThreatAndChase
                }
                ForfeitReason::Resignation => NetForfeitReason::Resignation,
                ForfeitReason::Timeout => NetForfeitReason::Timeout,
            },
        },
    }
}

/// 规则层阵营转换为网络层阵营。
fn net_side(color: Color) -> Side {
    match color {
        Color::Red => Side::Red,
        Color::Black => Side::Black,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;
    use std::sync::mpsc::{self, Receiver, Sender};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use xq_core::{Position, Square};

    use super::*;

    const WAIT: Duration = Duration::from_secs(2);

    fn square(text: &str) -> Square {
        text.parse().expect("测试坐标合法")
    }

    /// 构造一对注入通道，避免启动任何网络线程。
    fn online(
        role: OnlineRole,
        my_color: Color,
    ) -> (OnlineGame, Sender<OnlineEvent>, Receiver<Message>) {
        let (event_tx, event_rx) = mpsc::channel();
        let (outbox_tx, outbox_rx) = mpsc::channel();
        (
            OnlineGame::with_channels(role, my_color, event_rx, outbox_tx),
            event_tx,
            outbox_rx,
        )
    }

    #[test]
    fn net_status_maps_all_draw_reasons_exactly() {
        let cases = [
            (
                DrawReason::InsufficientMaterial,
                NetDrawReason::InsufficientMaterial,
            ),
            (DrawReason::SixtyMoveRule, NetDrawReason::SixtyMoveRule),
            (
                DrawReason::ThreefoldRepetition,
                NetDrawReason::ThreefoldRepetition,
            ),
            (
                DrawReason::MutualProhibitedMoves,
                NetDrawReason::MutualProhibitedMoves,
            ),
            (DrawReason::Agreement, NetDrawReason::Agreement),
        ];

        for (local, expected) in cases {
            assert_eq!(
                net_status(Status::Draw { reason: local }),
                GameStatus::Draw { reason: expected },
                "和棋原因 {local:?} 应精确映射为 {expected:?}"
            );
        }
    }

    #[test]
    fn net_status_maps_all_forfeit_reasons_exactly() {
        let cases = [
            (
                ForfeitReason::PerpetualCheck,
                NetForfeitReason::PerpetualCheck,
            ),
            (
                ForfeitReason::PerpetualMateThreat,
                NetForfeitReason::PerpetualMateThreat,
            ),
            (
                ForfeitReason::PerpetualChase,
                NetForfeitReason::PerpetualChase,
            ),
            (
                ForfeitReason::PerpetualCheckAndChase,
                NetForfeitReason::PerpetualCheckAndChase,
            ),
            (
                ForfeitReason::PerpetualCheckAndMateThreat,
                NetForfeitReason::PerpetualCheckAndMateThreat,
            ),
            (
                ForfeitReason::PerpetualMateThreatAndChase,
                NetForfeitReason::PerpetualMateThreatAndChase,
            ),
            (ForfeitReason::Resignation, NetForfeitReason::Resignation),
            (ForfeitReason::Timeout, NetForfeitReason::Timeout),
        ];

        for (local, expected) in cases {
            assert_eq!(
                net_status(Status::Forfeit {
                    winner: Color::Red,
                    reason: local
                }),
                GameStatus::Forfeit {
                    winner: Side::Red,
                    reason: expected
                },
                "判负原因 {local:?} 应精确映射为 {expected:?}"
            );
        }
    }

    /// 联机路径必须传递精确判负原因，而不是只验证映射函数本身。
    #[test]
    fn online_path_preserves_perpetual_chase_reason() {
        // 黑马 e6、红车 e4，黑方先行；红车循环追捉黑马。
        let initial =
            parse_xiangqi_fen("3k5/9/9/4n4/9/4R4/9/9/9/K8 b - - 0 1").expect("测试 FEN 合法");
        let mut session = GameSession::new(initial);
        for _ in 0..2 {
            for text in ["e6g7", "e4g4", "g7e6", "g4e4"] {
                let mv = text.parse::<Move>().expect("循环着法坐标合法");
                session.play(mv).expect("循环着法必须合法");
            }
        }

        assert_eq!(
            session.status(),
            Status::Forfeit {
                winner: Color::Black,
                reason: ForfeitReason::PerpetualChase,
            }
        );
        assert_eq!(
            net_status(session.status()),
            GameStatus::Forfeit {
                winner: Side::Black,
                reason: NetForfeitReason::PerpetualChase,
            }
        );
    }

    /// 长杀同样必须经联机路径传递精确原因。
    #[test]
    fn online_path_preserves_perpetual_mate_threat_reason() {
        // 红马 h0↔g2 每手不将军，但红方始终存在一步杀，构成红方长杀。
        let initial = parse_xiangqi_fen("3nkn3/3nn4/9/9/n8/9/9/9/4R4/3KRR1N1 w - - 0 1")
            .expect("测试 FEN 合法");
        let mut session = GameSession::new(initial);
        for _ in 0..2 {
            for text in ["h0g2", "a5b7", "g2h0", "b7a5"] {
                let mv = text.parse::<Move>().expect("循环着法坐标合法");
                session.play(mv).expect("循环着法必须合法");
            }
        }

        assert_eq!(
            session.status(),
            Status::Forfeit {
                winner: Color::Black,
                reason: ForfeitReason::PerpetualMateThreat,
            }
        );
        assert_eq!(
            net_status(session.status()),
            GameStatus::Forfeit {
                winner: Side::Black,
                reason: NetForfeitReason::PerpetualMateThreat,
            }
        );
    }

    #[test]
    fn host_applies_legal_request_and_broadcasts_accepted() {
        let (mut game, _events, outbox) = online(OnlineRole::Host, Color::Red);

        // 房主先走红方，之后才是客户端（黑方）的回合。
        let red = Move::new(square("a3"), square("a4"));
        assert!(game.play(red));
        assert!(matches!(
            outbox.try_recv().expect("房主走子应广播"),
            Message::MoveAccepted { .. }
        ));

        let event = game.handle_request("a9a8");
        match event {
            OnlineEvent::MoveAccepted { mv, fen } => {
                assert_eq!(mv, "a9a8");
                assert_eq!(fen, game.session().fen());
            }
            other => panic!("合法请求应被接受，实际 {other:?}"),
        }
        assert_eq!(game.session().record().moves, ["a3a4", "a9a8"]);
        assert_eq!(game.session().cursor(), 2);

        match outbox.try_recv().expect("应广播确认") {
            Message::MoveAccepted { mv, fen, .. } => {
                assert_eq!(mv, "a9a8");
                assert_eq!(fen, game.session().fen());
            }
            other => panic!("应广播 move_accepted，实际 {other:?}"),
        }
    }

    #[test]
    fn host_rejects_request_for_host_side_even_if_board_legal() {
        let (mut game, _events, outbox) = online(OnlineRole::Host, Color::Red);
        let before = game.session().position();

        // a3a4 本身合法，但开局轮到房主（红方），客户端无权替房主落子。
        let event = game.handle_request("a3a4");
        match event {
            OnlineEvent::MoveRejected { mv, reason } => {
                assert_eq!(mv, "a3a4");
                assert!(reason.contains("轮"), "拒绝原因应说明轮次：{reason}");
            }
            other => panic!("越权请求应被拒绝，实际 {other:?}"),
        }
        assert_eq!(game.session().position(), before, "局面不得改变");
        assert_eq!(game.session().cursor(), 0);
        match outbox.try_recv().expect("应回拒绝消息") {
            Message::MoveRejected { mv, .. } => assert_eq!(mv, "a3a4"),
            other => panic!("应回 move_rejected，实际 {other:?}"),
        }
    }

    #[test]
    fn host_rejects_request_after_peer_disconnected() {
        let (mut game, events, outbox) = online(OnlineRole::Host, Color::Red);
        let red = Move::new(square("a3"), square("a4"));
        assert!(game.play(red));
        let _ = outbox.try_recv().expect("房主走子应广播");

        events
            .send(OnlineEvent::Disconnected("对端关闭".to_string()))
            .expect("注入断线");
        assert!(game.poll().is_some());
        let before = game.session().position();

        let event = game.handle_request("a9a8");
        match event {
            OnlineEvent::MoveRejected { reason, .. } => {
                assert!(reason.contains("尚未"), "应说明未连接：{reason}");
            }
            other => panic!("断线后的请求应被拒绝，实际 {other:?}"),
        }
        assert_eq!(game.session().position(), before);
        assert_eq!(game.session().cursor(), 1);
    }

    #[test]
    fn host_rejects_illegal_or_unparsable_request_without_changing_position() {
        for text in ["a0b0", "zzzz"] {
            let (mut game, _events, outbox) = online(OnlineRole::Host, Color::Red);
            let before = game.session().position();

            let event = game.handle_request(text);
            match event {
                OnlineEvent::MoveRejected { mv, reason } => {
                    assert_eq!(mv, text);
                    assert!(!reason.is_empty(), "拒绝原因不应为空");
                }
                other => panic!("非法请求应被拒绝，实际 {other:?}"),
            }
            assert_eq!(game.session().position(), before, "局面不得改变");
            assert_eq!(game.session().cursor(), 0);
            match outbox.try_recv().expect("应回拒绝消息") {
                Message::MoveRejected { mv, .. } => assert_eq!(mv, text),
                other => panic!("应回 move_rejected，实际 {other:?}"),
            }
        }
    }

    #[test]
    fn client_play_only_sends_request_and_is_rejected_while_pending() {
        let (mut game, events, outbox) = online(OnlineRole::Client, Color::Black);
        assert!(!game.is_my_turn(), "开局轮到红方");

        // 模拟房主确认红方 a3a4，轮到黑方。
        events
            .send(OnlineEvent::MoveAccepted {
                mv: "a3a4".to_string(),
                fen: String::new(),
            })
            .expect("注入事件");
        let event = game.poll().expect("应返回确认事件");
        assert!(matches!(event, OnlineEvent::MoveAccepted { .. }));
        assert_eq!(game.session().cursor(), 1);
        assert!(game.is_my_turn());

        let mv = Move::new(square("a9"), square("a8"));
        assert!(game.play(mv));
        assert_eq!(game.session().cursor(), 1, "客户端不得本地落子");
        assert_eq!(game.pending(), Some(mv));
        match outbox.try_recv().expect("应发送走子请求") {
            Message::MoveRequest { mv: text } => assert_eq!(text, "a9a8"),
            other => panic!("应发送 move_request，实际 {other:?}"),
        }

        let again = Move::new(square("b9"), square("b8"));
        assert!(!game.play(again), "等待确认期间再次走子应被拒绝");
        assert!(outbox.try_recv().is_err(), "不得重复发送请求");
    }

    #[test]
    fn accepted_event_lands_move_and_clears_pending() {
        let (mut game, events, _outbox) = online(OnlineRole::Client, Color::Black);
        events
            .send(OnlineEvent::MoveAccepted {
                mv: "a3a4".to_string(),
                fen: String::new(),
            })
            .expect("注入红方走子");
        assert!(game.poll().is_some());

        let mv = Move::new(square("a9"), square("a8"));
        assert!(game.play(mv));
        assert!(game.pending().is_some());

        events
            .send(OnlineEvent::MoveAccepted {
                mv: "a9a8".to_string(),
                fen: String::new(),
            })
            .expect("注入确认");
        let event = game.poll().expect("应返回确认事件");
        assert!(matches!(event, OnlineEvent::MoveAccepted { .. }));
        assert_eq!(game.session().cursor(), 2);
        assert_eq!(game.session().record().moves, ["a3a4", "a9a8"]);
        assert_eq!(game.pending(), None);
        assert!(!game.is_my_turn(), "轮到红方，不是黑方");
    }

    #[test]
    fn disconnected_event_blocks_further_moves() {
        let (mut game, events, _outbox) = online(OnlineRole::Host, Color::Red);
        assert!(game.is_my_turn());

        events
            .send(OnlineEvent::Disconnected("对端关闭".to_string()))
            .expect("注入断线");
        let event = game.poll().expect("应返回断线事件");
        assert!(matches!(event, OnlineEvent::Disconnected(_)));
        assert!(matches!(game.peer(), PeerStatus::Disconnected(_)));
        assert!(!game.is_my_turn());
        assert!(!game.play(Move::new(square("a3"), square("a4"))));
    }

    #[test]
    fn move_events_before_connected_are_ignored() {
        let (mut game, events, outbox) = online(OnlineRole::Client, Color::Black);
        // 先把状态置为未连接（with_channels 默认已连接）。
        events
            .send(OnlineEvent::Disconnected("尚未连接".to_string()))
            .expect("注入断线");
        assert!(game.poll().is_some());
        assert!(matches!(game.peer(), PeerStatus::Disconnected(_)));

        events
            .send(OnlineEvent::MoveAccepted {
                mv: "a3a4".to_string(),
                fen: String::new(),
            })
            .expect("注入走子");
        assert!(game.poll().is_none(), "未连接时的走子事件应被忽略");
        assert_eq!(game.session().cursor(), 0);
        assert!(outbox.try_recv().is_err());
    }

    #[test]
    fn connected_event_loads_custom_start_position() {
        let fen = "4k4/9/9/9/9/9/9/9/9/4K4 w - - 0 1";
        let (mut game, events, _outbox) = online(OnlineRole::Client, Color::Black);
        events
            .send(OnlineEvent::Connected {
                fen: fen.to_string(),
            })
            .expect("注入连接事件");

        let event = game.poll().expect("应返回连接事件");
        assert!(matches!(event, OnlineEvent::Connected { .. }));
        assert_eq!(game.peer(), &PeerStatus::Connected);
        assert_eq!(
            game.session().position(),
            parse_xiangqi_fen(fen).expect("自定义 FEN 合法")
        );
    }

    #[test]
    fn connected_event_does_not_clear_played_moves() {
        let (mut game, events, _outbox) = online(OnlineRole::Client, Color::Black);
        events
            .send(OnlineEvent::MoveAccepted {
                mv: "a3a4".to_string(),
                fen: String::new(),
            })
            .expect("注入红方走子");
        assert!(game.poll().is_some());
        assert_eq!(game.session().cursor(), 1);

        // 握手事件晚到：不得把已走的着法清空。
        events
            .send(OnlineEvent::Connected {
                fen: Position::startpos().to_fen(),
            })
            .expect("注入握手事件");
        assert!(matches!(game.poll(), Some(OnlineEvent::Connected { .. })));
        assert_eq!(game.session().cursor(), 1);
        assert_eq!(game.session().record().moves, ["a3a4"]);
    }

    #[test]
    fn malformed_accepted_move_clears_pending_and_keeps_position() {
        let (mut game, events, _outbox) = online(OnlineRole::Client, Color::Black);
        events
            .send(OnlineEvent::MoveAccepted {
                mv: "a3a4".to_string(),
                fen: String::new(),
            })
            .expect("注入红方走子");
        assert!(game.poll().is_some());

        let mv = Move::new(square("a9"), square("a8"));
        assert!(game.play(mv));
        assert!(game.pending().is_some());

        events
            .send(OnlineEvent::MoveAccepted {
                mv: "zzzz".to_string(),
                fen: String::new(),
            })
            .expect("注入坏着法");
        assert!(matches!(game.poll(), Some(OnlineEvent::Error(_))));
        assert_eq!(game.pending(), None, "坏着法也不得让客户端永久等待");
        assert_eq!(game.session().cursor(), 1, "坏着法不得落地");
        assert!(game.is_my_turn(), "清空在途状态后应允许重试");
    }

    #[test]
    fn accepted_move_with_bad_or_mismatched_fen_is_rejected() {
        for fen in ["这不是 FEN".to_string(), Position::startpos().to_fen()] {
            let (mut game, events, _outbox) = online(OnlineRole::Client, Color::Black);
            events
                .send(OnlineEvent::MoveAccepted {
                    mv: "a3a4".to_string(),
                    fen: String::new(),
                })
                .expect("注入红方走子");
            assert!(game.poll().is_some());
            let mv = Move::new(square("a9"), square("a8"));
            assert!(game.play(mv));

            events
                .send(OnlineEvent::MoveAccepted {
                    mv: "a9a8".to_string(),
                    fen: fen.to_string(),
                })
                .expect("注入可疑确认");
            assert!(
                matches!(game.poll(), Some(OnlineEvent::Error(_))),
                "FEN `{fen}` 应被拒绝"
            );
            assert_eq!(game.pending(), None);
            assert_eq!(game.session().cursor(), 1, "可疑确认不得落地");
        }
    }

    #[test]
    fn accepted_move_with_matching_fen_lands_normally() {
        let fen = game_after(&["a3a4", "a9a8"]);
        let (mut game, events, _outbox) = online(OnlineRole::Client, Color::Black);
        events
            .send(OnlineEvent::MoveAccepted {
                mv: "a3a4".to_string(),
                fen: game_after(&["a3a4"]),
            })
            .expect("注入红方走子");
        assert!(game.poll().is_some());
        assert!(game.play(Move::new(square("a9"), square("a8"))));

        events
            .send(OnlineEvent::MoveAccepted {
                mv: "a9a8".to_string(),
                fen,
            })
            .expect("注入确认");
        assert!(matches!(
            game.poll(),
            Some(OnlineEvent::MoveAccepted { .. })
        ));
        assert_eq!(game.session().cursor(), 2);
    }

    #[test]
    fn host_ignores_accepted_or_rejected_events_from_client() {
        for event in [
            OnlineEvent::MoveAccepted {
                mv: "a3a4".to_string(),
                fen: String::new(),
            },
            OnlineEvent::MoveRejected {
                mv: "a3a4".to_string(),
                reason: "敌方伪造".to_string(),
            },
        ] {
            let (mut game, events, _outbox) = online(OnlineRole::Host, Color::Red);
            events.send(event).expect("注入伪造事件");
            assert!(matches!(game.poll(), Some(OnlineEvent::Error(_))));
            assert_eq!(game.session().cursor(), 0, "房主不得被客户端改写局面");
        }
    }

    #[test]
    fn client_undo_and_restart_requests_are_pending() {
        let (mut game, _events, outbox) = online(OnlineRole::Client, Color::Black);
        game.send_undo_request().expect("客户端可请求悔棋");
        assert_eq!(game.outgoing_request(), Some(RequestKind::Undo));
        assert_eq!(outbox.try_recv().expect("应发送请求"), Message::UndoRequest);
        assert!(
            game.send_undo_request().is_err(),
            "已有在途请求时不得重复发送"
        );
        assert!(game.send_restart_request().is_err());
        assert!(!game.is_my_turn(), "有在途请求时不得落子");
    }

    #[test]
    fn host_apply_undo_restores_position_and_broadcasts() {
        let (mut game, _events, outbox) = online(OnlineRole::Host, Color::Red);
        assert!(game.apply_undo().is_err(), "空棋谱不能悔棋");

        game.play(Move::new(square("a3"), square("a4")));
        let _ = outbox.try_recv().expect("房主走子应广播");
        assert_eq!(game.session().cursor(), 1);

        let fen = game.apply_undo().expect("有棋可悔");
        assert_eq!(fen, Position::startpos().to_fen());
        assert_eq!(game.session().cursor(), 0);
        match outbox.try_recv().expect("应广播悔棋") {
            Message::UndoAccepted { fen: accepted, .. } => assert_eq!(accepted, fen),
            other => panic!("应广播 undo_accepted，实际 {other:?}"),
        }
    }

    #[test]
    fn host_accepts_peer_undo_request_and_declines_when_empty() {
        let (mut game, events, outbox) = online(OnlineRole::Host, Color::Red);
        game.play(Move::new(square("a3"), square("a4")));
        let _ = outbox.try_recv().expect("房主走子应广播");

        events
            .send(OnlineEvent::UndoRequested)
            .expect("注入悔棋请求");
        assert!(matches!(game.poll(), Some(OnlineEvent::UndoRequested)));
        assert_eq!(game.incoming_request(), Some(RequestKind::Undo));
        assert!(!game.is_my_turn(), "待确认请求期间不得落子");

        let (kind, fen) = game.accept_incoming().expect("同意悔棋");
        assert_eq!(kind, RequestKind::Undo);
        assert_eq!(fen, Position::startpos().to_fen());
        assert_eq!(game.session().cursor(), 0);
        assert!(matches!(
            outbox.try_recv().expect("应广播同意"),
            Message::UndoAccepted { .. }
        ));

        events
            .send(OnlineEvent::UndoRequested)
            .expect("再次注入悔棋请求");
        assert!(game.poll().is_some());
        assert!(game.accept_incoming().is_err(), "空棋谱无法同意悔棋");
        assert!(matches!(
            outbox.try_recv().expect("应回绝"),
            Message::UndoRejected { .. }
        ));
    }

    #[test]
    fn client_applies_accepted_undo_and_rejects_mismatched_fen() {
        let (mut game, events, _outbox) = online(OnlineRole::Client, Color::Black);
        events
            .send(OnlineEvent::MoveAccepted {
                mv: "a3a4".to_string(),
                fen: String::new(),
            })
            .expect("注入红方走子");
        assert!(game.poll().is_some());
        assert_eq!(game.session().cursor(), 1);

        events
            .send(OnlineEvent::UndoAccepted {
                fen: Position::startpos().to_fen(),
            })
            .expect("注入同意悔棋");
        assert!(matches!(
            game.poll(),
            Some(OnlineEvent::UndoAccepted { .. })
        ));
        assert_eq!(game.session().cursor(), 0);

        // 局面不一致时不得落地。
        events
            .send(OnlineEvent::MoveAccepted {
                mv: "a3a4".to_string(),
                fen: String::new(),
            })
            .expect("注入红方走子");
        assert!(game.poll().is_some());
        let other_fen = "4k4/9/9/9/9/9/9/9/9/4K4 w - - 0 1";
        events
            .send(OnlineEvent::UndoAccepted {
                fen: other_fen.to_string(),
            })
            .expect("注入可疑悔棋");
        assert!(matches!(game.poll(), Some(OnlineEvent::Error(_))));
        assert_eq!(game.session().cursor(), 1, "可疑悔棋不得落地");
    }

    #[test]
    fn host_restart_resets_and_client_follows() {
        let (mut host, _events, outbox) = online(OnlineRole::Host, Color::Red);
        host.play(Move::new(square("a3"), square("a4")));
        let _ = outbox.try_recv().expect("房主走子应广播");
        let fen = host.apply_restart().expect("重开成功");
        assert_eq!(fen, Position::startpos().to_fen());
        assert_eq!(host.session().cursor(), 0);
        match outbox.try_recv().expect("应广播重开") {
            Message::RestartAccepted { .. } => {}
            other => panic!("应广播 restart_accepted，实际 {other:?}"),
        }

        let (mut client, events, _outbox) = online(OnlineRole::Client, Color::Black);
        events
            .send(OnlineEvent::MoveAccepted {
                mv: "a3a4".to_string(),
                fen: String::new(),
            })
            .expect("注入红方走子");
        assert!(client.poll().is_some());
        events
            .send(OnlineEvent::RestartAccepted {
                fen: Position::startpos().to_fen(),
            })
            .expect("注入重开");
        assert!(matches!(
            client.poll(),
            Some(OnlineEvent::RestartAccepted { .. })
        ));
        assert_eq!(client.session().cursor(), 0);
    }

    #[test]
    fn request_messages_from_wrong_side_are_ignored() {
        let (mut host, events, _outbox) = online(OnlineRole::Host, Color::Red);
        events
            .send(OnlineEvent::UndoAccepted { fen: String::new() })
            .expect("注入违约消息");
        assert!(matches!(host.poll(), Some(OnlineEvent::Error(_))));

        let (mut client, events, _outbox) = online(OnlineRole::Client, Color::Black);
        events
            .send(OnlineEvent::RestartRequested)
            .expect("注入违约消息");
        assert!(matches!(client.poll(), Some(OnlineEvent::Error(_))));
    }

    #[test]
    fn leaving_notifies_peer_as_disconnected() {
        let listener = HostListener::bind(("127.0.0.1", 0)).expect("可监听");
        let addr = listener.local_addr().expect("可读地址");
        let mut host = OnlineGame::host(listener, Position::startpos().to_fen(), None);
        let mut client = OnlineGame::client(xq_net::connect(addr).expect("可连接房主"), None);

        let deadline = Instant::now() + WAIT;
        while !(host.peer() == &PeerStatus::Connected && client.peer() == &PeerStatus::Connected) {
            pump(&mut host);
            pump(&mut client);
            assert!(Instant::now() < deadline, "等待握手中超时");
            thread::sleep(Duration::from_millis(5));
        }

        host.leave();
        drop(host);

        let deadline = Instant::now() + WAIT;
        loop {
            while let Some(event) = client.poll() {
                if let OnlineEvent::Disconnected(reason) = event {
                    assert!(reason.contains("离开"), "应说明对手离开：{reason}");
                    client.leave();
                    drop(client);
                    return;
                }
            }
            assert!(Instant::now() < deadline, "对端应收到断线事件");
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn reader_answers_ping_with_pong() {
        let (mut local, mut peer) = xq_net::memory_pair();
        let (event_tx, event_rx) = mpsc::channel();
        let (reply_tx, reply_rx) = mpsc::channel();
        let (signal_tx, _signal_rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let handle =
            thread::spawn(move || run_reader(&mut local, event_tx, reply_tx, 0, signal_tx, stop));

        peer.send(&Message::Ping).expect("注入心跳");
        assert_eq!(
            reply_rx.recv_timeout(WAIT).expect("应通过 outbox 回 pong"),
            Message::Pong
        );
        assert!(event_rx.try_recv().is_err(), "心跳不应上报事件");

        drop(peer);
        handle.join().expect("读线程应退出");
    }

    /// 只会返回超长消息错误的假传输。
    struct TooLargeTransport;

    impl Transport for TooLargeTransport {
        fn send(&mut self, _message: &Message) -> Result<(), NetError> {
            Ok(())
        }

        fn recv(&mut self) -> Result<Message, NetError> {
            Err(NetError::MessageTooLarge {
                limit: xq_net::MAX_MESSAGE_BYTES,
            })
        }
    }

    #[test]
    fn reader_reports_oversized_message_as_disconnect_without_reconnect() {
        let (event_tx, event_rx) = mpsc::channel();
        let (reply_tx, _reply_rx) = mpsc::channel();
        let (signal_tx, signal_rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let handle = thread::spawn(move || {
            let mut transport = TooLargeTransport;
            run_reader(&mut transport, event_tx, reply_tx, 0, signal_tx, stop);
        });

        match event_rx.recv_timeout(WAIT).expect("应上报断线") {
            OnlineEvent::Disconnected(reason) => {
                assert!(reason.contains("过大"), "原因应说明消息过大：{reason}");
            }
            other => panic!("超长消息应映射为断线，实际 {other:?}"),
        }
        assert!(signal_rx.try_recv().is_err(), "超长消息不得触发重连信号");
        handle.join().expect("读线程应退出");
    }

    /// 始终返回读超时的假传输，用于模拟半开连接。
    struct SilentTransport;

    impl Transport for SilentTransport {
        fn send(&mut self, _message: &Message) -> Result<(), NetError> {
            Ok(())
        }

        fn recv(&mut self) -> Result<Message, NetError> {
            Err(NetError::Timeout)
        }
    }

    #[test]
    fn reader_reports_silence_timeout_as_reconnect_signal() {
        let (event_tx, event_rx) = mpsc::channel();
        let (reply_tx, _reply_rx) = mpsc::channel();
        let (signal_tx, signal_rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let mut transport = SilentTransport;
        run_reader(&mut transport, event_tx, reply_tx, 0, signal_tx, stop);

        let signal = signal_rx.recv_timeout(WAIT).expect("应上报重连信号");
        assert_eq!(signal.generation, 0);
        assert!(
            signal.reason.contains("心跳超时"),
            "原因应说明心跳超时：{}",
            signal.reason
        );
        assert!(event_rx.try_recv().is_err(), "静默超时不得直接上报断线");
    }

    #[test]
    fn reader_maps_leave_and_close_to_disconnected() {
        for (message, expected) in [(Message::Leave, PEER_LEFT), (Message::Close, PEER_CLOSED)] {
            let (mut local, mut peer) = xq_net::memory_pair();
            let (event_tx, event_rx) = mpsc::channel();
            let (reply_tx, _reply_rx) = mpsc::channel();
            let (signal_tx, _signal_rx) = mpsc::channel();
            let stop = Arc::new(AtomicBool::new(false));
            let handle = thread::spawn(move || {
                run_reader(&mut local, event_tx, reply_tx, 0, signal_tx, stop)
            });

            peer.send(&message).expect("注入生命周期消息");
            match event_rx.recv_timeout(WAIT).expect("应上报断线") {
                OnlineEvent::Disconnected(reason) => {
                    assert_eq!(reason, expected, "断线原因应与协议语义一致");
                }
                other => panic!("{message:?} 应映射为断线，实际 {other:?}"),
            }

            drop(peer);
            handle.join().expect("读线程应退出");
        }
    }

    #[test]
    fn writer_sends_ping_when_outbox_is_idle() {
        let (mut local, mut peer) = xq_net::memory_pair();
        let (outbox_tx, outbox_rx) = mpsc::channel();
        let outbox = Arc::new(Mutex::new(outbox_rx));
        let (signal_tx, _signal_rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let (done_tx, done_rx) = mpsc::channel();
        let handle = thread::spawn(move || {
            run_writer(
                &mut local,
                outbox,
                Duration::from_millis(20),
                0,
                signal_tx,
                stop,
            );
            let _ = done_tx.send(());
        });

        let (message_tx, message_rx) = mpsc::channel();
        let peer_handle = thread::spawn(move || {
            let _ = message_tx.send(peer.recv());
        });
        let received = message_rx
            .recv_timeout(WAIT)
            .expect("写线程应在 2s 内发出心跳");
        assert_eq!(received.expect("应收到消息"), Message::Ping);

        // 关闭 outbox 让写线程退出，避免测试结束后残留线程。
        drop(outbox_tx);
        done_rx.recv_timeout(WAIT).expect("写线程应退出");
        handle.join().expect("写线程正常结束");
        peer_handle.join().expect("对端读取线程正常结束");
    }

    #[test]
    fn writer_exits_after_leave_or_close() {
        for message in [Message::Leave, Message::Close] {
            let (mut local, mut peer) = xq_net::memory_pair();
            let (outbox_tx, outbox_rx) = mpsc::channel();
            let outbox = Arc::new(Mutex::new(outbox_rx));
            let (signal_tx, _signal_rx) = mpsc::channel();
            let stop = Arc::new(AtomicBool::new(false));
            let (done_tx, done_rx) = mpsc::channel();
            let handle = thread::spawn(move || {
                run_writer(
                    &mut local,
                    outbox,
                    Duration::from_millis(20),
                    0,
                    signal_tx,
                    stop,
                );
                let _ = done_tx.send(());
            });

            outbox_tx.send(message.clone()).expect("投递生命周期消息");
            assert_eq!(peer.recv().expect("对端应收到消息"), message);
            done_rx.recv_timeout(WAIT).expect("写线程应在发送后退出");
            handle.join().expect("写线程正常结束");
            assert!(
                outbox_tx.send(Message::Pong).is_err(),
                "写线程退出后 outbox 接收端应关闭"
            );
        }
    }

    #[test]
    fn leave_sends_leave_message_and_marks_disconnected() {
        let (mut game, _events, outbox) = online(OnlineRole::Host, Color::Red);
        assert!(game.is_my_turn());

        game.leave();
        assert_eq!(
            outbox.try_recv().expect("应发送 leave"),
            Message::Leave,
            "主动离开应使用协议生命周期消息"
        );
        assert!(matches!(game.peer(), PeerStatus::Disconnected(_)));
        assert!(!game.is_my_turn());
    }

    #[test]
    fn peer_close_enters_reconnecting_then_disconnects() {
        let config = OnlineConfig {
            heartbeat: Duration::from_millis(50),
            reconnect_window: Duration::from_millis(200),
        };
        let listener = HostListener::bind(("127.0.0.1", 0)).expect("可监听");
        let addr = listener.local_addr().expect("可读地址");
        let mut host =
            OnlineGame::host_with_config(listener, Position::startpos().to_fen(), None, config);
        let mut conn = xq_net::connect(addr).expect("可连接房主");
        xq_net::join_game(&mut conn, None).expect("握手成功");
        wait_connected(&mut host);

        // 对端关闭套接字：先进入重连态，期间彻底禁止落子。
        drop(conn);
        let deadline = Instant::now() + WAIT;
        while host.peer() != &PeerStatus::Reconnecting {
            pump(&mut host);
            assert!(Instant::now() < deadline, "应进入重连态");
            thread::sleep(Duration::from_millis(5));
        }
        assert!(!host.is_my_turn());
        assert!(!host.play(Move::new(square("a3"), square("a4"))));

        // 重连窗口结束后转为断线。
        let deadline = Instant::now() + WAIT;
        loop {
            while let Some(event) = host.poll() {
                if matches!(event, OnlineEvent::Disconnected(_)) {
                    assert!(matches!(host.peer(), PeerStatus::Disconnected(_)));
                    assert!(!host.is_my_turn());
                    return;
                }
            }
            assert!(Instant::now() < deadline, "重连窗口结束后应断线");
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn host_thread_accepts_client_and_exchanges_one_move() {
        // 真实回环：直接使用 HostListener，不依赖 hub。
        let listener = HostListener::bind(("127.0.0.1", 0)).expect("可监听");
        let addr = listener.local_addr().expect("可读地址");
        let mut host = OnlineGame::host(listener, Position::startpos().to_fen(), None);
        let client_conn = xq_net::connect(addr).expect("可连接房主");
        let mut client = OnlineGame::client(client_conn, None);

        // 等待双方握手完成。
        let deadline = Instant::now() + WAIT;
        loop {
            pump(&mut host);
            pump(&mut client);
            if host.peer() == &PeerStatus::Connected && client.peer() == &PeerStatus::Connected {
                break;
            }
            assert!(Instant::now() < deadline, "等待握手中超时");
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(host.my_color(), Some(Color::Red));
        assert_eq!(client.my_color(), Some(Color::Black));
        assert!(host.is_my_turn());

        // 房主走 a3a4，客户端收到并落地。
        assert!(host.play(Move::new(square("a3"), square("a4"))));
        let after_red = game_after(&["a3a4"]);
        let deadline = Instant::now() + WAIT;
        loop {
            pump(&mut host);
            pump(&mut client);
            if client.session().position().to_fen() == after_red {
                break;
            }
            assert!(Instant::now() < deadline, "等待红方走子超时");
            thread::sleep(Duration::from_millis(5));
        }
        assert!(client.is_my_turn());

        // 客户端请求黑方 a9a8，房主校验后广播，客户端落地。
        assert!(client.play(Move::new(square("a9"), square("a8"))));
        let after_black = game_after(&["a3a4", "a9a8"]);
        let deadline = Instant::now() + WAIT;
        loop {
            pump(&mut host);
            pump(&mut client);
            if host.session().position().to_fen() == after_black
                && client.session().position().to_fen() == after_black
            {
                break;
            }
            assert!(Instant::now() < deadline, "等待黑方走子超时");
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(host.session().record().moves, ["a3a4", "a9a8"]);
        assert_eq!(client.session().record().moves, ["a3a4", "a9a8"]);
    }

    #[test]
    fn reconnecting_state_blocks_moves_until_restored() {
        let (mut game, events, outbox) = online(OnlineRole::Client, Color::Black);
        events
            .send(OnlineEvent::Reconnecting("网络抖动".to_string()))
            .expect("注入重连事件");
        assert!(matches!(game.poll(), Some(OnlineEvent::Reconnecting(_))));
        assert_eq!(game.peer(), &PeerStatus::Reconnecting);
        assert!(!game.is_my_turn(), "重连期间不得落子");
        assert!(outbox.try_recv().is_err());

        events
            .send(OnlineEvent::StateRestored {
                initial_fen: Position::startpos().to_fen(),
                moves: vec!["a3a4".to_string()],
            })
            .expect("注入状态恢复");
        assert!(matches!(
            game.poll(),
            Some(OnlineEvent::StateRestored { .. })
        ));
        assert_eq!(game.session().record().moves, ["a3a4"]);

        events
            .send(OnlineEvent::Connected {
                fen: game_after(&["a3a4"]),
            })
            .expect("注入恢复连接");
        assert!(matches!(game.poll(), Some(OnlineEvent::Connected { .. })));
        assert_eq!(game.peer(), &PeerStatus::Connected);
        assert!(game.is_my_turn(), "恢复后轮到黑方");
    }

    #[test]
    fn state_restored_can_reset_to_empty_record() {
        let (mut game, events, _outbox) = online(OnlineRole::Client, Color::Black);
        events
            .send(OnlineEvent::StateRestored {
                initial_fen: Position::startpos().to_fen(),
                moves: vec!["a3a4".to_string()],
            })
            .expect("注入状态");
        assert!(game.poll().is_some());
        assert_eq!(game.session().cursor(), 1);

        // 房主重开后棋谱为空：恢复事件必须把本地棋谱清空。
        events
            .send(OnlineEvent::StateRestored {
                initial_fen: Position::startpos().to_fen(),
                moves: Vec::new(),
            })
            .expect("注入重开状态");
        assert!(game.poll().is_some());
        assert_eq!(game.session().cursor(), 0);
        assert_eq!(game.session().position(), Position::startpos());
    }

    /// 等待一端进入已连接态，房主会自动处理对手走子请求。
    fn wait_connected(game: &mut OnlineGame) {
        let deadline = Instant::now() + WAIT;
        while game.peer() != &PeerStatus::Connected {
            pump(game);
            assert!(Instant::now() < deadline, "等待连接超时");
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn host_restores_game_state_after_client_reconnects() {
        let config = OnlineConfig {
            heartbeat: Duration::from_millis(50),
            reconnect_window: Duration::from_secs(3),
        };
        let listener = HostListener::bind(("127.0.0.1", 0)).expect("可监听");
        let addr = listener.local_addr().expect("可读地址");
        let start = Position::startpos().to_fen();
        let mut host = OnlineGame::host_with_config(listener, start.clone(), None, config);

        let mut first = xq_net::connect(addr).expect("可连接房主");
        let info = xq_net::join_game(&mut first, None).expect("首次握手成功");
        assert_eq!(info.initial_fen, start);
        assert!(info.moves.is_empty(), "首局棋谱应为空");
        wait_connected(&mut host);

        assert!(host.play(Move::new(square("a3"), square("a4"))));
        assert_eq!(host.session().record().moves, ["a3a4"]);

        // 模拟网络中断：直接关闭底层连接。
        drop(first);
        let deadline = Instant::now() + WAIT;
        while host.peer() != &PeerStatus::Reconnecting {
            pump(&mut host);
            assert!(Instant::now() < deadline, "房主应进入重连态");
            thread::sleep(Duration::from_millis(5));
        }

        let mut second = xq_net::connect(addr).expect("可重连房主");
        let info = xq_net::join_game(&mut second, None).expect("重连握手成功");
        assert_eq!(info.initial_fen, start);
        assert_eq!(info.moves, ["a3a4"], "重连应恢复完整棋谱");
        assert_eq!(info.fen, game_after(&["a3a4"]), "重连应恢复当前局面");

        wait_connected(&mut host);
        assert_eq!(host.session().record().moves, ["a3a4"]);

        // 恢复后的连接应能继续对局。
        second
            .send(&Message::MoveRequest {
                mv: "a9a8".to_string(),
            })
            .expect("发送走子请求");
        let deadline = Instant::now() + WAIT;
        while host.session().cursor() == 1 {
            pump(&mut host);
            assert!(Instant::now() < deadline, "重连后应能继续走子");
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(host.session().record().moves, ["a3a4", "a9a8"]);
    }

    #[test]
    fn host_reports_disconnected_after_reconnect_window() {
        let config = OnlineConfig {
            heartbeat: Duration::from_millis(50),
            reconnect_window: Duration::from_millis(300),
        };
        let listener = HostListener::bind(("127.0.0.1", 0)).expect("可监听");
        let addr = listener.local_addr().expect("可读地址");
        let mut host =
            OnlineGame::host_with_config(listener, Position::startpos().to_fen(), None, config);

        let mut client = xq_net::connect(addr).expect("可连接房主");
        xq_net::join_game(&mut client, None).expect("握手成功");
        wait_connected(&mut host);

        drop(client);
        let deadline = Instant::now() + WAIT;
        loop {
            while let Some(event) = host.poll() {
                if matches!(event, OnlineEvent::Disconnected(_)) {
                    assert!(matches!(host.peer(), PeerStatus::Disconnected(_)));
                    assert!(!host.is_my_turn());
                    return;
                }
            }
            assert!(Instant::now() < deadline, "重连窗口结束后应断线");
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn client_auto_reconnects_and_restores_state() {
        let listener = HostListener::bind(("127.0.0.1", 0)).expect("可监听");
        let addr = listener.local_addr().expect("可读地址");
        let start = Position::startpos().to_fen();
        let after = game_after(&["a3a4"]);

        // 假房主：第一次握手后断开，等待客户端重连并下发已恢复的棋谱。
        let fake_start = start.clone();
        let fake_after = after.clone();
        let fake_host = thread::spawn(move || {
            let mut first = listener.accept().expect("首次接入");
            accept_client_with_state(&mut first, &fake_start, &fake_start, &[], None)
                .expect("首次握手");
            thread::sleep(Duration::from_millis(150));
            drop(first);

            let mut second = listener.accept().expect("重连接入");
            accept_client_with_state(
                &mut second,
                &fake_after,
                &fake_start,
                &["a3a4".to_string()],
                None,
            )
            .expect("重连握手");
            thread::sleep(Duration::from_millis(500));
        });

        let config = OnlineConfig {
            heartbeat: Duration::from_millis(50),
            reconnect_window: Duration::from_secs(3),
        };
        let mut client = OnlineGame::client_with_config(
            xq_net::connect(addr).expect("可连接房主"),
            None,
            config,
        );

        let deadline = Instant::now() + WAIT;
        while client.session().record().moves.is_empty() {
            while let Some(_event) = client.poll() {}
            assert!(Instant::now() < deadline, "客户端应自动重连并恢复棋谱");
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(client.session().record().moves, ["a3a4"]);
        assert_eq!(client.peer(), &PeerStatus::Connected);

        fake_host.join().expect("假房主线程正常结束");
    }

    /// 排空一端的网络事件；房主自动处理走子请求，模拟上层行为。
    fn pump(game: &mut OnlineGame) {
        while let Some(event) = game.poll() {
            if let OnlineEvent::MoveRequested(text) = event {
                game.handle_request(&text);
            }
        }
    }

    /// 按顺序走完这些着法后的局面 FEN。
    fn game_after(moves: &[&str]) -> String {
        let mut position = Position::startpos();
        for text in moves {
            position
                .make_move(text.parse().expect("测试着法合法"))
                .expect("测试着法合法");
        }
        position.to_fen()
    }
}
