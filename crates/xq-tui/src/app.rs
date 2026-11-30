//! 对局状态与按键处理，不依赖真实终端，便于单元测试直接驱动。
//!
//! 局面、棋谱、游标与联机状态全部由 [`Play`] 的只读快照提供；本层只保留
//! 光标、选中、合法落点等纯界面状态。

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use xq_core::{
    Color, DrawReason, ForfeitReason, Move, Position, Square, Status, parse_xiangqi_fen,
};
use xq_play::{Command, OnlineRole, PeerStatus, Play, PlayEvent, Snapshot};

/// 对局的运行方式。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// 本地双人同屏。
    Local,
    /// 局域网房主，固定执红。
    Host,
    /// 局域网客户端，固定执黑。
    Client,
}

/// 提示信息的级别。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MessageKind {
    /// 普通提示。
    Info,
    /// 非法操作或需要注意的提醒。
    Error,
}

/// 信息栏中的一条提示。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    /// 提示文本。
    pub text: String,
    /// 提示级别。
    pub kind: MessageKind,
}

/// 一手棋的记录。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MoveRecord {
    /// 回合号（红方走子前的回合数）。
    pub number: u32,
    /// 走子方。
    pub side: Color,
    /// 走法。
    pub mv: Move,
}

impl MoveRecord {
    /// 坐标记谱：红方为 `1. a3a4`，黑方为 `1... a9a8`。
    #[must_use]
    pub fn notation(self) -> String {
        match self.side {
            Color::Red => format!("{}. {}", self.number, self.mv),
            Color::Black => format!("{}... {}", self.number, self.mv),
        }
    }
}

/// 终端界面对局状态：持有统一 [`Play`]，其余为界面专用状态。
pub struct AppState {
    /// 统一对局门面（本地或联机）。
    play: Play,
    /// 光标所在坐标。
    cursor: Square,
    /// 已选中的棋子坐标。
    selected: Option<Square>,
    /// 选中棋子的全部合法落点。
    legal_targets: Vec<Square>,
    /// 信息栏提示。
    message: Option<Message>,
}

impl AppState {
    /// 以统一对局门面创建界面状态。
    #[must_use]
    pub fn new(play: Play) -> Self {
        Self {
            play,
            cursor: Square { file: 4, rank: 4 },
            selected: None,
            legal_targets: Vec::new(),
            message: None,
        }
    }

    /// 当前对局快照。
    #[must_use]
    pub fn snapshot(&self) -> Snapshot {
        self.play.snapshot()
    }

    /// 当前运行方式。
    #[must_use]
    pub fn role(&self) -> Role {
        role_of(self.play.snapshot().role)
    }

    /// 联机时本机执子颜色；人机对局返回人类执方。
    #[must_use]
    pub fn my_color(&self) -> Option<Color> {
        self.play.snapshot().my_color
    }

    /// 当前是否为人机对局。
    #[must_use]
    pub fn is_ai(&self) -> bool {
        let snapshot = self.play.snapshot();
        snapshot.role.is_none() && snapshot.my_color.is_some()
    }

    /// 房主监听地址；非房主为 `None`。
    #[must_use]
    pub fn local_addr(&self) -> Option<String> {
        self.play.snapshot().local_addr
    }

    /// 信息栏「模式」一行的文本。
    #[must_use]
    pub fn net_mode_text(&self) -> &'static str {
        if self.is_ai() {
            return "人机";
        }
        match self.role() {
            Role::Local => "本地双人",
            Role::Host => "房主",
            Role::Client => "客户端",
        }
    }

    /// 信息栏「连接」一行的文本。
    #[must_use]
    pub fn net_status_text(&self) -> &'static str {
        if self.is_ai() {
            return if self.play.snapshot().thinking {
                "AI 思考中…"
            } else {
                "人机对局"
            };
        }
        if self.role() == Role::Local {
            return "单机";
        }
        match self.play.snapshot().peer {
            PeerStatus::Connected => "已连接",
            PeerStatus::Reconnecting => "重连中…",
            PeerStatus::Disconnected(_) => "已断开",
            PeerStatus::Matching => "匹配中…",
            PeerStatus::Waiting => "等待连接…",
            PeerStatus::Idle => "未连接",
        }
    }

    /// 联机轮次提示；本地对局返回 `None`。
    #[must_use]
    pub fn turn_hint(&self) -> Option<String> {
        let snapshot = self.play.snapshot();
        if self.is_ai() {
            if snapshot.status.is_over() {
                return Some("对局已结束".to_string());
            }
            return Some(
                self.block_reason(&snapshot)
                    .unwrap_or_else(|| "轮到你走子".to_string()),
            );
        }
        snapshot.role?;
        if snapshot.status.is_over() {
            return Some("对局已结束".to_string());
        }
        Some(
            self.block_reason(&snapshot)
                .unwrap_or_else(|| "轮到你走子".to_string()),
        )
    }

    /// 当前局面。
    #[must_use]
    pub fn position(&self) -> Position {
        self.play.snapshot().position
    }

    /// 光标坐标。
    #[must_use]
    pub fn cursor(&self) -> Square {
        self.cursor
    }

    /// 已选中的棋子坐标。
    #[must_use]
    pub fn selected(&self) -> Option<Square> {
        self.selected
    }

    /// 选中棋子的合法落点。
    #[must_use]
    pub fn legal_targets(&self) -> &[Square] {
        &self.legal_targets
    }

    /// 当前提示。
    #[must_use]
    pub fn message(&self) -> Option<&Message> {
        self.message.as_ref()
    }

    /// 走子记录，由快照的棋谱与初始局面推导。
    #[must_use]
    pub fn move_log(&self) -> Vec<MoveRecord> {
        let snapshot = self.play.snapshot();
        let initial =
            parse_xiangqi_fen(&snapshot.initial_fen).unwrap_or_else(|_| Position::startpos());
        let start_side = initial.side_to_move();
        let start_number = initial.fullmove_number();
        snapshot
            .moves
            .iter()
            .enumerate()
            .filter_map(|(index, text)| {
                let mv = text.parse::<Move>().ok()?;
                let side = if index % 2 == 0 {
                    start_side
                } else {
                    start_side.opposite()
                };
                let number = start_number + (index / 2) as u32;
                Some(MoveRecord { number, side, mv })
            })
            .collect()
    }

    /// 当前对局状态。
    #[must_use]
    pub fn status(&self) -> Status {
        self.play.snapshot().status
    }

    /// 处理一次按键；返回 `true` 表示应退出程序。
    pub fn handle_key(&mut self, key: KeyEvent) -> bool {
        if key.modifiers.contains(KeyModifiers::CONTROL)
            && matches!(key.code, KeyCode::Char('c' | 'C'))
        {
            return true;
        }

        match key.code {
            KeyCode::Char('q' | 'Q') => true,
            KeyCode::Esc => {
                if self.selected.is_some() {
                    self.clear_selection();
                    self.set_info("已取消选择");
                    false
                } else {
                    true
                }
            }
            KeyCode::Left | KeyCode::Char('a' | 'A') => {
                self.move_cursor(-1, 0);
                false
            }
            KeyCode::Right | KeyCode::Char('d' | 'D') => {
                self.move_cursor(1, 0);
                false
            }
            KeyCode::Up | KeyCode::Char('w' | 'W') => {
                self.move_cursor(0, 1);
                false
            }
            KeyCode::Down | KeyCode::Char('s' | 'S') => {
                self.move_cursor(0, -1);
                false
            }
            KeyCode::Enter | KeyCode::Char(' ') => {
                self.confirm();
                false
            }
            KeyCode::Char('u' | 'U') => {
                self.undo();
                false
            }
            KeyCode::Char('r' | 'R') => {
                self.restart();
                false
            }
            KeyCode::Char('y' | 'Y') => {
                self.accept_request();
                false
            }
            KeyCode::Char('n' | 'N') => {
                self.decline_request();
                false
            }
            _ => false,
        }
    }

    /// 排空后台事件并更新提示与选中状态；每轮渲染前调用。
    pub fn poll(&mut self) {
        let before = self.play.snapshot().position;
        let events = self.play.poll();
        let changed = self.play.snapshot().position != before;
        self.apply_events(events);
        if changed {
            self.clear_selection();
        }
    }

    /// 光标移动，坐标被限制在 0..=8 × 0..=9。
    fn move_cursor(&mut self, dx: i16, dy: i16) {
        self.cursor.file = (i16::from(self.cursor.file) + dx).clamp(0, 8) as u8;
        self.cursor.rank = (i16::from(self.cursor.rank) + dy).clamp(0, 9) as u8;
    }

    /// `Enter` / `Space` 的语义：选子、落子、改选或提示。
    fn confirm(&mut self) {
        let snapshot = self.play.snapshot();
        if snapshot.status.is_over() {
            let hint = self.game_over_hint();
            self.set_error(hint);
            return;
        }

        if let Some(reason) = self.block_reason(&snapshot) {
            self.set_error(reason);
            return;
        }

        let Some(from) = self.selected else {
            self.try_select(&snapshot);
            return;
        };

        if self.legal_targets.contains(&self.cursor) {
            self.play_move(from, self.cursor);
            return;
        }

        match snapshot.position.board().get(self.cursor) {
            Some(piece) if piece.color == snapshot.position.side_to_move() => {
                // 目标处是另一枚己方棋子：改选该子。
                self.select(self.cursor, &snapshot);
            }
            Some(_) => self.set_error("非法着法：该目标无法落子"),
            None => self.set_error("非法着法"),
        }
    }

    /// 未选中棋子时尝试选中光标处的己方棋子。
    fn try_select(&mut self, snapshot: &Snapshot) {
        match snapshot.position.board().get(self.cursor) {
            Some(piece) if piece.color == snapshot.position.side_to_move() => {
                self.select(self.cursor, snapshot);
            }
            _ => self.set_error("请选择己方棋子"),
        }
    }

    /// 选中指定棋子并计算其全部合法落点。
    fn select(&mut self, square: Square, snapshot: &Snapshot) {
        let targets: Vec<Square> = snapshot
            .position
            .legal_moves()
            .into_iter()
            .filter(|mv| mv.from == square)
            .map(|mv| mv.to)
            .collect();
        self.selected = Some(square);
        if targets.is_empty() {
            self.set_error("该棋子无合法着法");
            self.legal_targets.clear();
        } else {
            self.message = None;
            self.legal_targets = targets;
        }
    }

    /// 联机与人机走子的前置条件；本地模式永远放行。
    fn block_reason(&self, snapshot: &Snapshot) -> Option<String> {
        if self.is_ai() {
            if snapshot.thinking {
                return Some("AI 正在思考…".to_string());
            }
            if !snapshot.can_move {
                return Some("现在轮到 AI 走子".to_string());
            }
            return None;
        }
        snapshot.role?;
        match &snapshot.peer {
            PeerStatus::Connected => {}
            PeerStatus::Matching | PeerStatus::Waiting => {
                return Some("等待对手连接…".to_string());
            }
            PeerStatus::Reconnecting => {
                return Some("连接中断，正在重连…".to_string());
            }
            PeerStatus::Idle | PeerStatus::Disconnected(_) => {
                return Some("连接已断开".to_string());
            }
        }
        if snapshot.request.is_some() {
            return Some("请先处理对手的请求".to_string());
        }
        if let Some(kind) = snapshot.pending_request {
            return Some(format!("已请求{}，等待对手确认", kind.name()));
        }
        if snapshot.pending {
            return Some("已发送走子，等待对手确认".to_string());
        }
        if snapshot.my_color != Some(snapshot.position.side_to_move()) {
            return Some("现在轮到对手走子".to_string());
        }
        None
    }

    /// 执行落子：统一交给 [`Play::dispatch`]，客户端只发送请求。
    fn play_move(&mut self, from: Square, to: Square) {
        let mv = Move::new(from, to);
        let events = self.play.dispatch(Command::Move(mv));
        if events.is_empty() {
            if self.play.snapshot().pending {
                self.clear_selection();
                self.set_info(format!("已发送走子 {mv}，等待对手确认"));
            }
            return;
        }
        self.apply_events(events);
    }

    /// 悔棋：命令交给 [`Play`]，局面变化时同步清空选择。
    fn undo(&mut self) {
        if self.role() != Role::Local {
            let events = self.play.dispatch(Command::Undo);
            self.apply_events(events);
            return;
        }
        let before = self.play.snapshot().position;
        let events = self.play.dispatch(Command::Undo);
        let after = self.play.snapshot();
        let changed = after.position != before;
        self.apply_events(events);
        if changed {
            self.clear_selection();
            self.set_info(format!(
                "已悔棋，轮到{}",
                color_name(after.position.side_to_move())
            ));
        }
    }

    /// 重开：命令交给 [`Play`]，并清空本地选择。
    fn restart(&mut self) {
        let events = self.play.dispatch(Command::Restart);
        self.clear_selection();
        self.apply_events(events);
    }

    /// 同意对手的悔棋或重开请求。
    fn accept_request(&mut self) {
        if self.play.snapshot().request.is_none() {
            self.set_info("当前没有待确认的请求");
            return;
        }
        let events = self.play.dispatch(Command::AcceptRequest);
        self.clear_selection();
        self.apply_events(events);
    }

    /// 回绝对手的悔棋或重开请求。
    fn decline_request(&mut self) {
        if self.play.snapshot().request.is_none() {
            self.set_info("当前没有待确认的请求");
            return;
        }
        let events = self.play.dispatch(Command::DeclineRequest);
        self.apply_events(events);
    }

    /// 处理 [`Play`] 返回的事件，维护信息栏提示。
    fn apply_events(&mut self, events: Vec<PlayEvent>) {
        let mut applied = false;
        let mut finished = false;
        for event in events {
            match event {
                PlayEvent::MoveApplied { .. } => applied = true,
                PlayEvent::MoveRejected { reason, .. } => {
                    self.set_error(format!("走子被拒绝：{reason}"));
                }
                PlayEvent::Message(text) => self.set_info(text),
                PlayEvent::Error(text) => self.set_error(text),
                PlayEvent::PeerState {
                    status, my_color, ..
                } => match status {
                    PeerStatus::Connected => {
                        let text = match my_color {
                            Some(color) => format!("对手已连接，你执{}", color_name(color)),
                            None => "对手已连接".to_string(),
                        };
                        self.set_info(text);
                    }
                    PeerStatus::Matching => self.set_info("正在匹配对手…"),
                    PeerStatus::Waiting => self.set_info("等待对手连接…"),
                    PeerStatus::Reconnecting => self.set_info("连接中断，正在重连…"),
                    PeerStatus::Disconnected(reason) => {
                        self.set_error(format!("连接已断开：{reason}"));
                    }
                    PeerStatus::Idle => self.set_info("未连接"),
                },
                PlayEvent::MatchFailed(reason) => {
                    self.set_error(format!("联机失败：{reason}"));
                }
                PlayEvent::RequestReceived { kind } => {
                    self.set_info(format!("对手请求{}：按 y 同意，按 n 拒绝", kind.name()));
                }
                PlayEvent::UndoApplied { .. } => {
                    self.clear_selection();
                    self.set_info("已悔棋");
                }
                PlayEvent::Restarted { .. } => {
                    self.clear_selection();
                    self.set_info("已重新开始");
                }
                PlayEvent::Finished { .. } => finished = true,
                PlayEvent::Thinking(thinking) => {
                    if thinking {
                        self.set_info("AI 正在思考…");
                    } else {
                        self.message = None;
                    }
                }
                PlayEvent::Hint { .. } | PlayEvent::Solved | PlayEvent::DrawOffered { .. } => {}
            }
        }

        if applied || finished {
            self.clear_selection();
            let snapshot = self.play.snapshot();
            if snapshot.status.is_over() {
                let hint = self.end_hint();
                self.set_info(format!("对局结束：{}{hint}", status_text(snapshot.status)));
            } else if snapshot.status == Status::Check {
                self.set_info("将军！");
            } else if applied {
                self.message = None;
            }
        }
    }

    /// 终局提示。
    fn game_over_hint(&self) -> &'static str {
        "对局已结束，按 u 悔棋或 r 重开"
    }

    /// 终局信息末尾的补充提示。
    fn end_hint(&self) -> &'static str {
        "。按 u 悔棋或 r 重开"
    }

    fn clear_selection(&mut self) {
        self.selected = None;
        self.legal_targets.clear();
    }

    fn set_info(&mut self, text: impl Into<String>) {
        self.message = Some(Message {
            text: text.into(),
            kind: MessageKind::Info,
        });
    }

    fn set_error(&mut self, text: impl Into<String>) {
        self.message = Some(Message {
            text: text.into(),
            kind: MessageKind::Error,
        });
    }
}

/// 由联机角色推导界面运行方式。
fn role_of(role: Option<OnlineRole>) -> Role {
    match role {
        None => Role::Local,
        Some(OnlineRole::Host) => Role::Host,
        Some(OnlineRole::Client) => Role::Client,
    }
}

/// 颜色对应的中文名称。
#[must_use]
pub fn color_name(color: Color) -> &'static str {
    match color {
        Color::Red => "红方",
        Color::Black => "黑方",
    }
}

/// 对局状态的中文描述。
#[must_use]
pub fn status_text(status: Status) -> String {
    match status {
        Status::Ongoing => "进行中".to_string(),
        Status::Check => "将军！".to_string(),
        Status::Checkmate { winner } => format!("将死·{}胜", color_name(winner)),
        Status::Stalemate { winner } => format!("困毙·{}胜", color_name(winner)),
        Status::Draw { reason } => match reason {
            DrawReason::InsufficientMaterial => "和棋·子力不足".to_string(),
            DrawReason::SixtyMoveRule => "和棋·60 回合无吃子".to_string(),
            DrawReason::ThreefoldRepetition => "和棋·三次重复局面".to_string(),
            DrawReason::MutualProhibitedMoves => "和棋·双方禁止着法".to_string(),
            DrawReason::Agreement => "和棋·双方协议".to_string(),
        },
        Status::Forfeit { winner, reason } => match reason {
            ForfeitReason::PerpetualCheck => format!("长将判负·{}胜", color_name(winner)),
            ForfeitReason::PerpetualChase => format!("长捉判负·{}胜", color_name(winner)),
            ForfeitReason::PerpetualCheckAndChase => {
                format!("一将一捉判负·{}胜", color_name(winner))
            }
            ForfeitReason::PerpetualMateThreat => {
                format!("长杀判负·{}胜", color_name(winner))
            }
            ForfeitReason::PerpetualCheckAndMateThreat => {
                format!("一将一杀判负·{}胜", color_name(winner))
            }
            ForfeitReason::PerpetualMateThreatAndChase => {
                format!("一杀一捉判负·{}胜", color_name(winner))
            }
            ForfeitReason::Resignation => format!("认输·{}胜", color_name(winner)),
            ForfeitReason::Timeout => format!("超时判负·{}胜", color_name(winner)),
        },
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use super::*;
    use xq_core::{START_FEN, parse_xiangqi_fen};
    use xq_play::{
        AiWorker, Engine, EngineError, MatchConfig, Message as NetMessage, Mode as PlayMode,
        OnlineEvent, OnlineRole, Play, SearchLimits, StrengthLevel,
    };

    /// 测试用引擎：始终返回首个合法着法，避免依赖外部专业引擎。
    struct FirstLegalEngine;

    impl Engine for FirstLegalEngine {
        fn name(&self) -> &'static str {
            "first-legal"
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
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn press(state: &mut AppState, code: KeyCode) {
        assert!(!state.handle_key(key(code)), "该按键不应退出程序");
    }

    fn move_cursor_to(state: &mut AppState, file: u8, rank: u8) {
        while state.cursor().file > file {
            press(state, KeyCode::Left);
        }
        while state.cursor().file < file {
            press(state, KeyCode::Right);
        }
        while state.cursor().rank > rank {
            press(state, KeyCode::Down);
        }
        while state.cursor().rank < rank {
            press(state, KeyCode::Up);
        }
    }

    fn square(text: &str) -> Square {
        text.parse().expect("测试坐标合法")
    }

    fn local_state(initial: Position) -> AppState {
        let play = Play::new(MatchConfig {
            mode: PlayMode::Local,
            initial,
        })
        .expect("创建本地对局");
        AppState::new(play)
    }

    fn start_state() -> AppState {
        local_state(Position::startpos())
    }

    /// 构造一个注入通道齐全的联机状态。
    fn online_state(
        role: OnlineRole,
        my_color: Color,
    ) -> (
        AppState,
        mpsc::Sender<OnlineEvent>,
        mpsc::Receiver<NetMessage>,
    ) {
        let (event_tx, event_rx) = mpsc::channel();
        let (outbox_tx, outbox_rx) = mpsc::channel();
        let play = Play::online_with_channels(role, my_color, event_rx, outbox_tx);
        (AppState::new(play), event_tx, outbox_rx)
    }

    /// 投递一条联机事件并立即轮询。
    fn inject(state: &mut AppState, events: &mpsc::Sender<OnlineEvent>, event: OnlineEvent) {
        events.send(event).expect("可发送联机事件");
        state.poll();
    }

    fn recv_net(outbox: &mpsc::Receiver<NetMessage>) -> NetMessage {
        outbox.try_recv().expect("应收到网络消息")
    }

    /// 按顺序走完这些着法后的局面 FEN。
    fn fen_after(moves: &[&str]) -> String {
        let mut position = Position::startpos();
        for text in moves {
            position
                .make_move(text.parse().expect("走法合法"))
                .expect("测试着法应合法");
        }
        position.to_fen()
    }

    fn play_move(state: &mut AppState, from: &str, to: &str) {
        let from: Square = from.parse().expect("起点合法");
        let to: Square = to.parse().expect("终点合法");
        move_cursor_to(state, from.file, from.rank);
        press(state, KeyCode::Enter);
        move_cursor_to(state, to.file, to.rank);
        press(state, KeyCode::Enter);
    }

    fn checkmate_state() -> AppState {
        let position =
            parse_xiangqi_fen("R3k3R/9/9/9/9/9/9/4R4/9/4K4 b - - 0 1").expect("将死 FEN 合法");
        local_state(position)
    }

    fn mate_in_one_state() -> AppState {
        let fen = "4k4/R8/9/9/9/9/9/9/9/1R1K5 w - - 0 1";
        local_state(parse_xiangqi_fen(fen).expect("一步杀 FEN 合法"))
    }

    #[test]
    fn selecting_pawn_offers_only_forward_square_then_plays() {
        let mut state = start_state();
        move_cursor_to(&mut state, 0, 3);
        press(&mut state, KeyCode::Enter);

        assert_eq!(state.selected(), Some(square("a3")));
        assert_eq!(state.legal_targets(), &[square("a4")]);

        // 光标移到唯一落点后落子。
        press(&mut state, KeyCode::Up);
        press(&mut state, KeyCode::Enter);

        let snapshot = state.snapshot();
        assert_eq!(snapshot.position.side_to_move(), Color::Black);
        assert_eq!(state.selected(), None);
        assert_eq!(snapshot.cursor, 1);
        assert_eq!(snapshot.moves, ["a3a4"]);
        let log = state.move_log();
        assert_eq!(log.len(), 1);
        assert_eq!(log[0].mv.to_string(), "a3a4");
        assert_eq!(log[0].notation(), "1. a3a4");
        assert_eq!(
            snapshot.position.to_fen(),
            "rnbakabnr/9/1c5c1/p1p1p1p1p/9/P8/2P1P1P1P/1C5C1/9/RNBAKABNR b - - 1 1"
        );
    }

    #[test]
    fn illegal_target_keeps_position_and_selection() {
        let mut state = start_state();
        move_cursor_to(&mut state, 0, 3);
        press(&mut state, KeyCode::Enter);
        let fen_before = state.position().to_fen();

        move_cursor_to(&mut state, 0, 5);
        press(&mut state, KeyCode::Enter);

        assert_eq!(state.position().to_fen(), fen_before);
        assert_eq!(state.selected(), Some(square("a3")));
        assert!(state.legal_targets().contains(&square("a4")));
        let message = state.message().expect("非法目标应产生提示");
        assert_eq!(message.kind, MessageKind::Error);
        assert!(!message.text.is_empty());
    }

    #[test]
    fn selecting_opponent_piece_is_rejected() {
        let mut state = start_state();
        move_cursor_to(&mut state, 4, 9);
        press(&mut state, KeyCode::Enter);

        assert_eq!(state.selected(), None);
        let message = state.message().expect("应提示选择己方棋子");
        assert_eq!(message.kind, MessageKind::Error);
        assert!(message.text.contains("己方"));
        assert_eq!(state.position().to_fen(), START_FEN);
    }

    #[test]
    fn two_undos_restore_start_position_and_clear_log() {
        let mut state = start_state();

        play_move(&mut state, "a3", "a4");
        play_move(&mut state, "a9", "a8");

        let log = state.move_log();
        assert_eq!(log.len(), 2);
        assert_eq!(log[1].notation(), "1... a9a8");

        press(&mut state, KeyCode::Char('u'));
        assert_eq!(state.position().side_to_move(), Color::Black);
        press(&mut state, KeyCode::Char('u'));

        let snapshot = state.snapshot();
        assert_eq!(snapshot.position.to_fen(), START_FEN);
        assert!(snapshot.moves.is_empty());
        assert_eq!(snapshot.cursor, 0);
        assert_eq!(snapshot.position.side_to_move(), Color::Red);
    }

    #[test]
    fn restart_returns_to_custom_initial_fen() {
        let fen = "4k4/9/9/9/4P4/9/9/9/9/4K4 w - - 0 1";
        let mut state = local_state(parse_xiangqi_fen(fen).expect("自定义 FEN 合法"));
        assert_eq!(state.position().to_fen(), fen);

        move_cursor_to(&mut state, 4, 5);
        press(&mut state, KeyCode::Enter);
        assert!(state.legal_targets().contains(&square("e6")));
        press(&mut state, KeyCode::Up);
        press(&mut state, KeyCode::Enter);
        assert_ne!(state.position().to_fen(), fen);

        press(&mut state, KeyCode::Char('r'));
        let snapshot = state.snapshot();
        assert_eq!(snapshot.position.to_fen(), fen);
        assert!(snapshot.moves.is_empty());
        assert_eq!(snapshot.cursor, 0);
    }

    #[test]
    fn checkmate_position_reports_winner_and_blocks_moves() {
        let mut state = checkmate_state();
        assert!(state.status().is_over());
        let text = status_text(state.status());
        assert!(text.contains("将死"));
        assert!(text.contains("红方"));

        let fen_before = state.position().to_fen();
        press(&mut state, KeyCode::Enter);
        assert_eq!(state.position().to_fen(), fen_before);
        let message = state.message().expect("结束局面应提示");
        assert!(message.text.contains("结束"));
        assert!(message.text.contains("悔棋"), "本地模式应提示可悔棋");
    }

    #[test]
    fn status_text_covers_new_draw_and_forfeit_reasons() {
        assert_eq!(
            status_text(Status::Draw {
                reason: DrawReason::MutualProhibitedMoves
            }),
            "和棋·双方禁止着法"
        );
        assert_eq!(
            status_text(Status::Forfeit {
                winner: Color::Red,
                reason: ForfeitReason::PerpetualChase
            }),
            "长捉判负·红方胜"
        );
        assert_eq!(
            status_text(Status::Forfeit {
                winner: Color::Black,
                reason: ForfeitReason::PerpetualCheckAndChase
            }),
            "一将一捉判负·黑方胜"
        );
        assert_eq!(
            status_text(Status::Forfeit {
                winner: Color::Red,
                reason: ForfeitReason::PerpetualMateThreat
            }),
            "长杀判负·红方胜"
        );
        assert_eq!(
            status_text(Status::Forfeit {
                winner: Color::Black,
                reason: ForfeitReason::PerpetualCheckAndMateThreat
            }),
            "一将一杀判负·黑方胜"
        );
        assert_eq!(
            status_text(Status::Forfeit {
                winner: Color::Red,
                reason: ForfeitReason::PerpetualMateThreatAndChase
            }),
            "一杀一捉判负·红方胜"
        );
    }

    #[test]
    fn net_mode_game_over_hint_mentions_undo_and_restart() {
        let fen = "R3k3R/9/9/9/9/9/9/4R4/9/4K4 b - - 0 1";
        let (mut state, events, _outbox) = online_state(OnlineRole::Host, Color::Red);
        inject(
            &mut state,
            &events,
            OnlineEvent::Connected {
                fen: fen.to_string(),
            },
        );
        assert!(state.status().is_over());

        press(&mut state, KeyCode::Enter);
        let message = state.message().expect("结束局面应提示");
        assert!(message.text.contains("结束"));
        assert!(message.text.contains("悔棋"), "联机模式应提示悔棋");
        assert!(message.text.contains("重开"), "联机模式应提示重开");
    }

    #[test]
    fn host_net_mode_mate_message_mentions_undo_hint() {
        let fen = "4k4/R8/9/9/9/9/9/9/9/1R1K5 w - - 0 1";
        let (mut state, events, _outbox) = online_state(OnlineRole::Host, Color::Red);
        inject(
            &mut state,
            &events,
            OnlineEvent::Connected {
                fen: fen.to_string(),
            },
        );

        play_move(&mut state, "b0", "b9");
        assert_eq!(state.status(), Status::Checkmate { winner: Color::Red });
        let message = state.message().expect("将死后应提示");
        assert!(message.text.contains("将死"));
        assert!(message.text.contains("悔棋"), "联机模式应提示悔棋");
    }

    #[test]
    fn escape_cancels_selection_before_quitting() {
        let mut state = start_state();
        move_cursor_to(&mut state, 0, 3);
        press(&mut state, KeyCode::Enter);
        assert!(state.selected().is_some());

        assert!(!state.handle_key(key(KeyCode::Esc)));
        assert_eq!(state.selected(), None);
        assert!(state.handle_key(key(KeyCode::Esc)));
    }

    #[test]
    fn undo_after_checkmate_restores_and_allows_replay() {
        let initial_fen = "4k4/R8/9/9/9/9/9/9/9/1R1K5 w - - 0 1";
        let mut state = mate_in_one_state();

        play_move(&mut state, "b0", "b9");
        assert_eq!(state.status(), Status::Checkmate { winner: Color::Red });
        let message = state.message().expect("将死后应提示");
        assert_eq!(message.kind, MessageKind::Info);
        assert!(message.text.contains("将死"));
        assert!(message.text.contains("红方"));

        press(&mut state, KeyCode::Char('u'));
        let snapshot = state.snapshot();
        assert!(!snapshot.status.is_over());
        assert_eq!(snapshot.position.to_fen(), initial_fen);
        assert_eq!(snapshot.position.side_to_move(), Color::Red);
        assert!(snapshot.moves.is_empty());
        assert_eq!(snapshot.cursor, 0);

        // 悔棋后可以继续走同一手，再次将死。
        play_move(&mut state, "b0", "b9");
        assert_eq!(state.status(), Status::Checkmate { winner: Color::Red });

        // r 回到加载时的 FEN。
        press(&mut state, KeyCode::Char('r'));
        let snapshot = state.snapshot();
        assert_eq!(snapshot.position.to_fen(), initial_fen);
        assert!(!snapshot.status.is_over());
        assert!(snapshot.moves.is_empty());
        assert_eq!(snapshot.cursor, 0);
    }

    #[test]
    fn piece_without_legal_moves_prompts_and_escape_cancels() {
        let mut state = local_state(
            parse_xiangqi_fen("3k5/9/9/9/9/9/9/9/P8/NP2K4 w - - 0 1").expect("无路可走 FEN 合法"),
        );
        move_cursor_to(&mut state, 0, 0);
        press(&mut state, KeyCode::Enter);

        assert_eq!(state.selected(), Some(square("a0")));
        assert!(state.legal_targets().is_empty());
        let message = state.message().expect("应提示该棋子无合法着法");
        assert_eq!(message.kind, MessageKind::Error);
        assert!(message.text.contains("无合法着法"));

        assert!(!state.handle_key(key(KeyCode::Esc)));
        assert_eq!(state.selected(), None);
    }

    #[test]
    fn arbitrary_key_sequences_do_not_panic_and_keep_fen_parseable() {
        let codes = [
            KeyCode::Left,
            KeyCode::Right,
            KeyCode::Up,
            KeyCode::Down,
            KeyCode::Enter,
            KeyCode::Char(' '),
            KeyCode::Char('u'),
            KeyCode::Char('U'),
            KeyCode::Char('r'),
            KeyCode::Char('q'),
            KeyCode::Esc,
            KeyCode::Tab,
            KeyCode::Char('a'),
            KeyCode::Char('d'),
            KeyCode::Char('w'),
            KeyCode::Char('s'),
            KeyCode::Home,
            KeyCode::End,
        ];

        let mut state = start_state();
        let mut seed: u64 = 0x5eed_1234_abcd_0001;
        for step in 0..500 {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            let index = (seed >> 33) as usize % codes.len();
            let event = if step % 37 == 0 {
                KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)
            } else {
                KeyEvent::new(codes[index], KeyModifiers::NONE)
            };

            if state.handle_key(event) {
                // 模拟退出后重新启动，继续驱动状态机。
                state = start_state();
            }
            state.poll();

            let snapshot = state.snapshot();
            let fen = snapshot.position.to_fen();
            let parsed = parse_xiangqi_fen(&fen).expect("局面 FEN 必须可解析");
            assert_eq!(parsed.to_fen(), fen);
            assert!(state.cursor().file < 9);
            assert!(state.cursor().rank < 10);
            assert!(snapshot.cursor <= snapshot.moves.len());
        }
    }

    #[test]
    fn cursor_stays_inside_the_board() {
        let mut state = start_state();
        for _ in 0..20 {
            press(&mut state, KeyCode::Left);
            press(&mut state, KeyCode::Down);
        }
        assert_eq!((state.cursor().file, state.cursor().rank), (0, 0));

        for _ in 0..20 {
            press(&mut state, KeyCode::Right);
            press(&mut state, KeyCode::Up);
        }
        assert_eq!((state.cursor().file, state.cursor().rank), (8, 9));
    }

    #[test]
    fn host_plays_red_pawn_and_broadcasts_accepted() {
        let (mut state, _events, outbox) = online_state(OnlineRole::Host, Color::Red);

        play_move(&mut state, "a3", "a4");

        let snapshot = state.snapshot();
        assert_eq!(snapshot.position.side_to_move(), Color::Black);
        assert_eq!(snapshot.moves.len(), 1);
        match recv_net(&outbox) {
            NetMessage::MoveAccepted { mv, fen, .. } => {
                assert_eq!(mv, "a3a4");
                assert_eq!(fen, snapshot.position.to_fen());
            }
            other => panic!("应为 MoveAccepted，实际 {other:?}"),
        }
    }

    #[test]
    fn host_rejects_illegal_move_request_and_keeps_position() {
        let (mut state, events, outbox) = online_state(OnlineRole::Host, Color::Red);
        let fen_before = state.position().to_fen();

        // 红方走子时客户端却发来黑方着法，房主必须拒绝。
        inject(
            &mut state,
            &events,
            OnlineEvent::MoveRequested("a6a5".to_string()),
        );

        assert_eq!(state.position().to_fen(), fen_before);
        assert!(state.snapshot().moves.is_empty());
        match recv_net(&outbox) {
            NetMessage::MoveRejected { mv, reason } => {
                assert_eq!(mv, "a6a5");
                assert!(!reason.is_empty());
            }
            other => panic!("应为 MoveRejected，实际 {other:?}"),
        }
        assert_eq!(
            state.message().expect("应提示拒绝").kind,
            MessageKind::Error
        );
    }

    #[test]
    fn host_applies_legal_client_move_and_broadcasts() {
        let (mut state, events, outbox) = online_state(OnlineRole::Host, Color::Red);

        // 房主先走一步，轮到黑方。
        play_move(&mut state, "a3", "a4");
        let _ = recv_net(&outbox);

        inject(
            &mut state,
            &events,
            OnlineEvent::MoveRequested("a9a8".to_string()),
        );

        let snapshot = state.snapshot();
        assert_eq!(snapshot.position.side_to_move(), Color::Red);
        assert_eq!(snapshot.moves, ["a3a4", "a9a8"]);
        assert_eq!(snapshot.cursor, 2);
        match recv_net(&outbox) {
            NetMessage::MoveAccepted { mv, fen, .. } => {
                assert_eq!(mv, "a9a8");
                assert_eq!(fen, snapshot.position.to_fen());
            }
            other => panic!("应为 MoveAccepted，实际 {other:?}"),
        }
    }

    #[test]
    fn host_waits_for_opponent_before_moving() {
        let (mut state, events, _outbox) = online_state(OnlineRole::Host, Color::Red);
        inject(
            &mut state,
            &events,
            OnlineEvent::RoleAssigned(OnlineRole::Host),
        );
        assert!(!state.snapshot().can_move);

        play_move(&mut state, "a3", "a4");

        assert_eq!(state.position().to_fen(), START_FEN);
        assert!(state.snapshot().moves.is_empty());
        assert!(
            state
                .message()
                .expect("应提示等待")
                .text
                .contains("等待对手")
        );
    }

    #[test]
    fn client_requests_move_and_waits_for_confirmation() {
        let (mut state, events, outbox) = online_state(OnlineRole::Client, Color::Black);
        let red_fen = fen_after(&["a3a4"]);

        // 房主接受红方首着，轮到客户端执黑。
        inject(
            &mut state,
            &events,
            OnlineEvent::MoveAccepted {
                mv: "a3a4".to_string(),
                fen: String::new(),
            },
        );
        assert_eq!(state.position().to_fen(), red_fen);
        assert_eq!(state.position().side_to_move(), Color::Black);
        assert_eq!(state.snapshot().moves.len(), 1);

        // 执黑走子只发请求，不本地落子。
        play_move(&mut state, "a9", "a8");
        assert_eq!(state.position().to_fen(), red_fen);
        assert!(state.snapshot().pending, "客户端应记录待确认走子");
        match recv_net(&outbox) {
            NetMessage::MoveRequest { mv } => assert_eq!(mv, "a9a8"),
            other => panic!("应为 MoveRequest，实际 {other:?}"),
        }

        // 再次 Enter 被「等待对手确认」拦截。
        press(&mut state, KeyCode::Enter);
        assert_eq!(state.position().to_fen(), red_fen);
        assert!(
            state
                .message()
                .expect("应提示等待确认")
                .text
                .contains("等待对手确认")
        );

        // 房主确认后局面更新、pending 清空、记录追加。
        let black_fen = fen_after(&["a3a4", "a9a8"]);
        inject(
            &mut state,
            &events,
            OnlineEvent::MoveAccepted {
                mv: "a9a8".to_string(),
                fen: black_fen.clone(),
            },
        );
        assert_eq!(state.position().to_fen(), black_fen);
        assert!(!state.snapshot().pending);
        assert_eq!(state.snapshot().moves.len(), 2);
        assert_eq!(state.snapshot().cursor, 2);
    }

    #[test]
    fn client_move_rejection_clears_pending_and_keeps_position() {
        let (mut state, events, outbox) = online_state(OnlineRole::Client, Color::Black);
        let red_fen = fen_after(&["a3a4"]);
        inject(
            &mut state,
            &events,
            OnlineEvent::MoveAccepted {
                mv: "a3a4".to_string(),
                fen: String::new(),
            },
        );

        play_move(&mut state, "a9", "a8");
        let _ = recv_net(&outbox);
        assert!(state.snapshot().pending);

        inject(
            &mut state,
            &events,
            OnlineEvent::MoveRejected {
                mv: "a9a8".to_string(),
                reason: "该走法不合法".to_string(),
            },
        );

        assert_eq!(state.position().to_fen(), red_fen);
        assert!(!state.snapshot().pending);
        let message = state.message().expect("应提示拒绝");
        assert_eq!(message.kind, MessageKind::Error);
        assert!(message.text.contains("拒绝"));
    }

    #[test]
    fn client_cannot_move_on_opponents_turn() {
        let (mut state, _events, outbox) = online_state(OnlineRole::Client, Color::Black);

        // 开局红方先行，客户端执黑不能动子。
        play_move(&mut state, "a9", "a8");
        assert_eq!(state.position().to_fen(), START_FEN);
        assert!(state.snapshot().moves.is_empty());
        assert!(
            state
                .message()
                .expect("应提示等待轮次")
                .text
                .contains("轮到对手")
        );
        assert!(outbox.try_recv().is_err(), "被拦截时不应发送任何消息");
    }

    #[test]
    fn disconnect_blocks_moves_and_reports_reason() {
        let (mut state, events, _outbox) = online_state(OnlineRole::Host, Color::Red);

        inject(
            &mut state,
            &events,
            OnlineEvent::Disconnected("对端已断开连接".to_string()),
        );

        assert!(matches!(state.snapshot().peer, PeerStatus::Disconnected(_)));
        assert_eq!(state.net_status_text(), "已断开");
        let message = state.message().expect("应提示断开");
        assert_eq!(message.kind, MessageKind::Error);
        assert!(message.text.contains("断开"));

        let fen_before = state.position().to_fen();
        press(&mut state, KeyCode::Enter);
        assert_eq!(state.position().to_fen(), fen_before);
        assert_eq!(state.message().expect("应提示").kind, MessageKind::Error);
    }

    #[test]
    fn host_undo_after_move_restores_position_and_broadcasts() {
        let (mut state, _events, outbox) = online_state(OnlineRole::Host, Color::Red);
        play_move(&mut state, "a3", "a4");
        assert_eq!(state.move_log().len(), 1);
        let _ = outbox.try_recv().expect("房主走子应广播");

        press(&mut state, KeyCode::Char('u'));
        assert_eq!(state.move_log().len(), 0, "房主悔棋应回退一手");
        assert_eq!(state.position(), Position::startpos());
        assert!(
            state
                .message()
                .is_some_and(|message| message.text.contains("悔棋")),
            "应提示悔棋结果：{:?}",
            state.message()
        );
        match outbox.try_recv().expect("房主悔棋应广播") {
            xq_play::Message::UndoAccepted { .. } => {}
            other => panic!("应广播 undo_accepted，实际 {other:?}"),
        }
    }

    #[test]
    fn client_undo_sends_request_and_waits() {
        let (mut state, events, outbox) = online_state(OnlineRole::Client, Color::Black);
        inject(
            &mut state,
            &events,
            OnlineEvent::MoveAccepted {
                mv: "a3a4".to_string(),
                fen: String::new(),
            },
        );
        assert_eq!(state.move_log().len(), 1);

        press(&mut state, KeyCode::Char('u'));
        assert_eq!(state.move_log().len(), 1, "客户端不得本地悔棋");
        match outbox.try_recv().expect("应发送悔棋请求") {
            xq_play::Message::UndoRequest => {}
            other => panic!("应发送 undo_request，实际 {other:?}"),
        }
        press(&mut state, KeyCode::Char('u'));
        assert!(
            state
                .message()
                .is_some_and(|message| message.text.contains("等待"))
        );
    }

    #[test]
    fn host_accepts_peer_undo_request_with_y() {
        let (mut state, events, outbox) = online_state(OnlineRole::Host, Color::Red);
        play_move(&mut state, "a3", "a4");
        let _ = outbox.try_recv().expect("房主走子应广播");

        inject(&mut state, &events, OnlineEvent::UndoRequested);
        assert!(state.snapshot().request.is_some());

        press(&mut state, KeyCode::Char('y'));
        assert_eq!(state.move_log().len(), 0, "同意后应回退一手");
        match outbox.try_recv().expect("同意后应广播") {
            xq_play::Message::UndoAccepted { .. } => {}
            other => panic!("应广播 undo_accepted，实际 {other:?}"),
        }

        inject(&mut state, &events, OnlineEvent::UndoRequested);
        press(&mut state, KeyCode::Char('n'));
        match outbox.try_recv().expect("拒绝后应回复") {
            xq_play::Message::UndoRejected { .. } => {}
            other => panic!("应发送 undo_rejected，实际 {other:?}"),
        }
    }

    #[test]
    fn ai_mode_moves_for_black_and_reports_thinking() {
        let worker = AiWorker::with_engine_strength(Box::new(FirstLegalEngine), StrengthLevel::L3);
        let play = Play::new_with_worker(Position::startpos(), Color::Black, None, worker)
            .expect("创建人机对局");
        let mut state = AppState::new(play);
        assert!(state.is_ai());
        assert_eq!(state.net_mode_text(), "人机");
        assert_eq!(state.turn_hint().as_deref(), Some("轮到你走子"));

        move_cursor_to(&mut state, 0, 3);
        press(&mut state, KeyCode::Enter);
        move_cursor_to(&mut state, 0, 4);
        press(&mut state, KeyCode::Enter);
        assert_eq!(state.move_log().len(), 1, "人类着法应落地");

        let deadline = Instant::now() + Duration::from_secs(10);
        while state.move_log().len() < 2 {
            state.poll();
            assert!(Instant::now() < deadline, "AI 应在时限内完成走子");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(state.move_log().len(), 2);
        assert_eq!(state.turn_hint().as_deref(), Some("轮到你走子"));
    }

    #[test]
    fn local_poll_is_noop() {
        let mut state = start_state();
        state.poll();

        assert_eq!(state.position().to_fen(), START_FEN);
        assert!(state.message().is_none());
        assert_eq!(state.role(), Role::Local);
        assert_eq!(state.net_mode_text(), "本地双人");
        assert_eq!(state.net_status_text(), "单机");
        assert!(state.turn_hint().is_none());
    }

    #[test]
    fn client_disconnect_while_pending_clears_pending_and_blocks_moves() {
        let (mut state, events, _outbox) = online_state(OnlineRole::Client, Color::Black);
        let red_fen = fen_after(&["a3a4"]);
        inject(
            &mut state,
            &events,
            OnlineEvent::MoveAccepted {
                mv: "a3a4".to_string(),
                fen: String::new(),
            },
        );

        play_move(&mut state, "a9", "a8");
        assert!(state.snapshot().pending, "客户端应记录待确认着法");

        inject(
            &mut state,
            &events,
            OnlineEvent::Disconnected("对端已断开连接".to_string()),
        );

        assert!(!state.snapshot().pending, "断线后必须清空 pending");
        assert!(matches!(state.snapshot().peer, PeerStatus::Disconnected(_)));
        assert!(state.message().expect("应提示断开").text.contains("断开"));

        // 断线后走子被拦截且局面不变。
        let fen_before = state.position().to_fen();
        play_move(&mut state, "a9", "a8");
        assert_eq!(state.position().to_fen(), fen_before);
        assert_eq!(state.position().to_fen(), red_fen);
        assert_eq!(
            state.message().expect("应提示等待对手").kind,
            MessageKind::Error
        );
    }

    #[test]
    fn move_accepted_with_invalid_move_keeps_position() {
        let (mut state, events, _outbox) = online_state(OnlineRole::Client, Color::Black);
        inject(
            &mut state,
            &events,
            OnlineEvent::MoveAccepted {
                mv: "zz9".to_string(),
                fen: fen_after(&["a3a4"]),
            },
        );

        assert_eq!(state.position().to_fen(), START_FEN);
        assert!(state.snapshot().moves.is_empty());
        let message = state.message().expect("应提示非法走法");
        assert_eq!(message.kind, MessageKind::Error);
        assert!(message.text.contains("走法"));
    }

    #[test]
    fn move_accepted_with_invalid_fen_keeps_position() {
        let (mut state, events, _outbox) = online_state(OnlineRole::Client, Color::Black);
        inject(
            &mut state,
            &events,
            OnlineEvent::MoveAccepted {
                mv: "a3a4".to_string(),
                fen: "这不是一个 FEN".to_string(),
            },
        );

        assert_eq!(state.position().to_fen(), START_FEN);
        assert!(state.snapshot().moves.is_empty());
        let message = state.message().expect("应提示非法局面");
        assert_eq!(message.kind, MessageKind::Error);
        assert!(message.text.contains("局面"));
    }

    #[test]
    fn move_accepted_without_pending_applies_normally() {
        let (mut state, events, _outbox) = online_state(OnlineRole::Client, Color::Black);
        let red_fen = fen_after(&["a3a4"]);
        assert!(!state.snapshot().pending);

        inject(
            &mut state,
            &events,
            OnlineEvent::MoveAccepted {
                mv: "a3a4".to_string(),
                fen: String::new(),
            },
        );

        let snapshot = state.snapshot();
        assert_eq!(snapshot.position.to_fen(), red_fen);
        assert_eq!(snapshot.position.side_to_move(), Color::Black);
        assert_eq!(snapshot.moves, ["a3a4"]);
        assert!(!snapshot.pending);
    }

    #[test]
    fn move_accepted_for_other_move_clears_stale_pending() {
        let (mut state, events, _outbox) = online_state(OnlineRole::Client, Color::Black);
        inject(
            &mut state,
            &events,
            OnlineEvent::MoveAccepted {
                mv: "a3a4".to_string(),
                fen: String::new(),
            },
        );

        play_move(&mut state, "a9", "a8");
        assert!(state.snapshot().pending, "客户端应记录待确认着法");

        // 房主广播了另一手：仍需应用并清空 pending，避免永久卡死。
        let other_fen = fen_after(&["a3a4", "a6a5"]);
        inject(
            &mut state,
            &events,
            OnlineEvent::MoveAccepted {
                mv: "a6a5".to_string(),
                fen: other_fen.clone(),
            },
        );

        assert_eq!(state.position().to_fen(), other_fen);
        assert_eq!(state.snapshot().moves.len(), 2);
        assert!(!state.snapshot().pending, "收到确认后必须清空 pending");
    }

    #[test]
    fn host_ignores_move_request_before_connection() {
        let (mut state, events, outbox) = online_state(OnlineRole::Host, Color::Red);
        inject(
            &mut state,
            &events,
            OnlineEvent::RoleAssigned(OnlineRole::Host),
        );

        inject(
            &mut state,
            &events,
            OnlineEvent::MoveRequested("a6a5".to_string()),
        );

        assert_eq!(state.position().to_fen(), START_FEN);
        assert!(state.snapshot().moves.is_empty());
        assert!(
            state
                .message()
                .expect("应提示等待对手")
                .text
                .contains("等待对手")
        );
        assert!(outbox.try_recv().is_err(), "未连接时不应向网络发送任何消息");
    }

    #[test]
    fn client_ignores_move_accepted_before_join() {
        let (mut state, events, _outbox) = online_state(OnlineRole::Client, Color::Black);
        inject(
            &mut state,
            &events,
            OnlineEvent::Disconnected("尚未连接".to_string()),
        );

        inject(
            &mut state,
            &events,
            OnlineEvent::MoveAccepted {
                mv: "a3a4".to_string(),
                fen: fen_after(&["a3a4"]),
            },
        );

        assert_eq!(state.position().to_fen(), START_FEN);
        assert!(state.snapshot().moves.is_empty());
        let message = state.message().expect("应提示断开");
        assert_eq!(message.kind, MessageKind::Error);
        assert!(message.text.contains("断开"));
    }

    /// 联机模式下持续投递随机按键与网络事件，验证不变量始终成立。
    fn run_net_fuzz(role: OnlineRole) {
        let (mut state, events, _outbox) = online_state(role, role.color());

        let codes = [
            KeyCode::Left,
            KeyCode::Right,
            KeyCode::Up,
            KeyCode::Down,
            KeyCode::Enter,
            KeyCode::Char(' '),
            KeyCode::Char('u'),
            KeyCode::Char('r'),
            KeyCode::Char('q'),
            KeyCode::Esc,
            KeyCode::Tab,
            KeyCode::Char('a'),
            KeyCode::Char('d'),
            KeyCode::Char('w'),
            KeyCode::Char('s'),
            KeyCode::Home,
            KeyCode::End,
        ];
        let mut seed: u64 = match role {
            OnlineRole::Host => 0x1234_5678_9abc_def1,
            OnlineRole::Client => 0x0fed_cba9_8765_4321,
        };

        for step in 0..400 {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);

            if step % 11 == 0 {
                let pick = (seed >> 40) as usize;
                let event = match role {
                    OnlineRole::Host => match pick % 6 {
                        0 | 3 => OnlineEvent::MoveRequested("a9a8".to_string()),
                        1 => OnlineEvent::MoveRequested("zz".to_string()),
                        2 => OnlineEvent::Error("网络抖动".to_string()),
                        4 => OnlineEvent::RoleAssigned(OnlineRole::Host),
                        _ => OnlineEvent::Connected {
                            fen: START_FEN.to_string(),
                        },
                    },
                    OnlineRole::Client => match pick % 6 {
                        0 => OnlineEvent::MoveAccepted {
                            mv: "a3a4".to_string(),
                            fen: String::new(),
                        },
                        1 => OnlineEvent::MoveAccepted {
                            mv: "zz".to_string(),
                            fen: String::new(),
                        },
                        2 => OnlineEvent::MoveAccepted {
                            mv: "a9a8".to_string(),
                            fen: "not a fen".to_string(),
                        },
                        3 => OnlineEvent::Disconnected("测试断开".to_string()),
                        4 => OnlineEvent::Connected {
                            fen: START_FEN.to_string(),
                        },
                        _ => OnlineEvent::MoveRejected {
                            mv: "a9a8".to_string(),
                            reason: "测试".to_string(),
                        },
                    },
                };
                events.send(event).expect("可发送事件");
                state.poll();
            }

            let index = (seed >> 33) as usize % codes.len();
            let modifiers = if step % 53 == 0 {
                KeyModifiers::CONTROL
            } else {
                KeyModifiers::NONE
            };
            let _ = state.handle_key(KeyEvent::new(codes[index], modifiers));
            state.poll();

            let snapshot = state.snapshot();
            let fen = snapshot.position.to_fen();
            let parsed = parse_xiangqi_fen(&fen).expect("联机局面 FEN 必须可解析");
            assert_eq!(parsed.to_fen(), fen);
            assert!(state.cursor().file < 9, "step {step} 光标列越界");
            assert!(state.cursor().rank < 10, "step {step} 光标行越界");
            assert!(
                snapshot.cursor <= snapshot.moves.len(),
                "step {step} 游标越过棋谱长度"
            );
        }
    }

    #[test]
    fn host_mode_arbitrary_keys_and_events_do_not_panic() {
        run_net_fuzz(OnlineRole::Host);
    }

    #[test]
    fn client_mode_arbitrary_keys_and_events_do_not_panic() {
        run_net_fuzz(OnlineRole::Client);
    }

    #[test]
    fn lan_host_reports_listening_address() {
        let play = Play::lan_host(0, START_FEN.to_string(), None).expect("端口 0 应可监听");
        let state = AppState::new(play);
        let snapshot = state.snapshot();

        assert_eq!(snapshot.role, Some(OnlineRole::Host));
        assert_eq!(snapshot.peer, PeerStatus::Waiting);
        assert_eq!(snapshot.my_color, Some(Color::Red));
        let addr = state.local_addr().expect("房主应提供监听地址");
        assert!(addr.contains(':'), "地址应包含端口：{addr}");
        assert_eq!(state.net_mode_text(), "房主");
    }

    #[test]
    fn lan_host_rejects_occupied_port() {
        let occupied = std::net::TcpListener::bind(("0.0.0.0", 0)).expect("占位监听应成功");
        let port = occupied.local_addr().expect("可读占位地址").port();

        let err = match Play::lan_host(port, START_FEN.to_string(), None) {
            Ok(_) => panic!("端口被占用时不应成功监听"),
            Err(err) => err,
        };
        assert!(err.to_string().contains("端口"), "错误应说明端口：{err}");
    }

    #[test]
    fn lan_join_connect_failure_reports_disconnected() {
        // 端口 0 不是合法目标，连接会立即失败，避免与其他测试争用端口。
        let mut state = AppState::new(Play::lan_join("127.0.0.1:0".to_string(), None));
        let deadline = Instant::now() + Duration::from_secs(2);
        while !matches!(state.snapshot().peer, PeerStatus::Disconnected(_)) {
            state.poll();
            assert!(Instant::now() < deadline, "等待连接失败超时");
            std::thread::sleep(Duration::from_millis(5));
        }

        assert!(!state.snapshot().can_move);
        assert_eq!(state.net_status_text(), "已断开");
        let message = state.message().expect("应提示断开");
        assert_eq!(message.kind, MessageKind::Error);
        assert!(message.text.contains("断开"));

        let fen_before = state.position().to_fen();
        press(&mut state, KeyCode::Enter);
        assert_eq!(state.position().to_fen(), fen_before);
        assert_eq!(state.message().expect("应提示").kind, MessageKind::Error);
    }

    #[test]
    fn online_connected_event_loads_custom_start_fen() {
        let (mut state, events, _outbox) = online_state(OnlineRole::Client, Color::Black);
        let fen = "4k4/9/9/9/9/9/9/9/9/4K4 w - - 0 1";
        inject(
            &mut state,
            &events,
            OnlineEvent::Connected {
                fen: fen.to_string(),
            },
        );

        let snapshot = state.snapshot();
        assert_eq!(snapshot.position.to_fen(), fen);
        assert_eq!(snapshot.role, Some(OnlineRole::Client));
        assert_eq!(snapshot.my_color, Some(Color::Black));
        assert_eq!(snapshot.peer, PeerStatus::Connected);
    }

    #[test]
    fn online_handshake_error_then_disconnect_blocks_moves() {
        let (mut state, events, _outbox) = online_state(OnlineRole::Host, Color::Red);
        inject(
            &mut state,
            &events,
            OnlineEvent::Disconnected("对端关闭".to_string()),
        );
        inject(
            &mut state,
            &events,
            OnlineEvent::Error("版本不匹配".to_string()),
        );

        assert!(matches!(state.snapshot().peer, PeerStatus::Disconnected(_)));
        let message = state.message().expect("应保留握手错误");
        assert_eq!(message.kind, MessageKind::Error);
        assert!(message.text.contains("版本不匹配"));

        let fen_before = state.position().to_fen();
        press(&mut state, KeyCode::Enter);
        assert_eq!(state.position().to_fen(), fen_before);
        assert_eq!(state.message().expect("应提示").kind, MessageKind::Error);
    }
}
