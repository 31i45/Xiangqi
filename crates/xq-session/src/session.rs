//! 对局会话：在棋谱之上维护当前局面与复盘游标。

use xq_core::{
    Board, Color, DrawReason, ForfeitReason, Move, MoveAnalysis, MoveNature, PieceKind, Position,
    Status, analyze_move,
};

use crate::error::SessionError;
use crate::notation;
use crate::record::GameRecord;

/// 重复局面判定键：只关心棋盘与走子方，忽略半回合/回合计数。
#[derive(Clone, Debug, PartialEq, Eq)]
struct RepetitionKey {
    board: Board,
    side: Color,
}

impl RepetitionKey {
    fn of(position: Position) -> Self {
        Self {
            board: *position.board(),
            side: position.side_to_move(),
        }
    }
}

/// 一个循环内单方的着法模式统计。
#[derive(Clone, Copy, Debug, Default)]
struct CycleSide {
    checks: u32,
    mates: u32,
    chases: u32,
    idles: u32,
    /// 循环内存在捉车或捉无根/少根子。
    severe: bool,
}

impl CycleSide {
    /// 是否属于规则禁止的着法（循环内没有闲着，且每手都是将、杀或捉）。
    fn prohibited(self) -> bool {
        self.idles == 0 && (self.checks > 0 || self.mates > 0 || self.chases > 0)
    }

    /// 是否严重：捉车/捉无根子、含杀（长杀/一将一杀/一杀一捉），或纯长将。
    fn is_severe(self) -> bool {
        self.severe || self.mates > 0 || (self.checks > 0 && self.chases == 0 && self.mates == 0)
    }

    /// 单方禁止着法对应的判负原因，按「将 > 杀 > 捉」从重命名。
    fn reason(self) -> ForfeitReason {
        if self.checks > 0 {
            if self.mates > 0 {
                ForfeitReason::PerpetualCheckAndMateThreat
            } else if self.chases > 0 {
                ForfeitReason::PerpetualCheckAndChase
            } else {
                ForfeitReason::PerpetualCheck
            }
        } else if self.mates > 0 {
            if self.chases > 0 {
                ForfeitReason::PerpetualMateThreatAndChase
            } else {
                ForfeitReason::PerpetualMateThreat
            }
        } else {
            ForfeitReason::PerpetualChase
        }
    }
}

/// 在 `keys[0..=cursor]` 中寻找使当前局面重复的最小周期。
///
/// 周期 `p` 需满足 `keys[cursor] == keys[cursor-p] == keys[cursor-2*p]`。
/// 每方都走了偶数手，因此找不到 `p` 即代表非连续三次同局面。
fn minimal_period(keys: &[RepetitionKey], cursor: usize) -> Option<usize> {
    let current = keys.get(cursor)?;
    for period in 1..=cursor / 2 {
        let one = keys.get(cursor - period);
        let two = keys.get(cursor - 2 * period);
        if one == Some(current) && two == Some(current) {
            return Some(period);
        }
    }
    None
}

/// 根据循环内双方的模式裁决最终状态。
///
/// 单方禁止则禁止方负；双方均禁止时严重一方负，轻重相当判和；
/// 双方均允许（循环内有闲着）时按三次重复判和。
fn adjudicate_cycle(first: (Color, CycleSide), second: (Color, CycleSide)) -> Status {
    let (first_side, first_stats) = first;
    let (second_side, second_stats) = second;
    match (first_stats.prohibited(), second_stats.prohibited()) {
        (true, false) => Status::Forfeit {
            winner: second_side,
            reason: first_stats.reason(),
        },
        (false, true) => Status::Forfeit {
            winner: first_side,
            reason: second_stats.reason(),
        },
        (true, true) => {
            if first_stats.is_severe() && !second_stats.is_severe() {
                Status::Forfeit {
                    winner: second_side,
                    reason: first_stats.reason(),
                }
            } else if second_stats.is_severe() && !first_stats.is_severe() {
                Status::Forfeit {
                    winner: first_side,
                    reason: second_stats.reason(),
                }
            } else {
                Status::Draw {
                    reason: DrawReason::MutualProhibitedMoves,
                }
            }
        }
        (false, false) => Status::Draw {
            reason: DrawReason::ThreefoldRepetition,
        },
    }
}

/// 一局可落子、可复盘的对局会话。
///
/// `cursor` 表示已经应用到 `position` 的着法数。`record.moves` 可以长于
/// `cursor`（正在复盘），从历史位置落子会截断游标之后的旧着法。
///
/// `keys` 记录完整棋谱每一步的局面摘要（棋盘与走子方），`analyses` 记录每手
/// 「将 / 捉 / 闲」的规则定性；`keys` 始终与 `record.moves` 同步
/// （`keys.len()` 等于着法数加一），`analyses.len()` 等于着法数。三次重复与
/// 长将/长捉判定都基于 `keys` 与 `analyses`。
#[derive(Clone, Debug)]
pub struct GameSession {
    record: GameRecord,
    position: Position,
    cursor: usize,
    keys: Vec<RepetitionKey>,
    /// 每手棋的规则定性，长度始终等于 `record.moves.len()`。
    analyses: Vec<MoveAnalysis>,
    /// 由认输、超时或协议和棋声明的终局；不改变棋盘。
    declared: Option<Status>,
}

impl GameSession {
    /// 由初始局面创建空会话。
    #[must_use]
    pub fn new(initial: Position) -> Self {
        Self {
            record: GameRecord::new(initial),
            position: initial,
            cursor: 0,
            keys: vec![RepetitionKey::of(initial)],
            analyses: Vec::new(),
            declared: None,
        }
    }

    /// 由完整棋谱恢复会话，游标置于末尾，局面为终局。
    ///
    /// 只做一次线性重放：逐手解析、定性并走子，同时构建重复判定历史。
    pub fn from_record(record: GameRecord) -> Result<Self, SessionError> {
        let mut position = record.initial_position()?;
        let mut keys = Vec::with_capacity(record.moves.len() + 1);
        let mut analyses = Vec::with_capacity(record.moves.len());
        keys.push(RepetitionKey::of(position));

        for (ply, text) in record.moves.iter().enumerate() {
            let mv = text.parse::<Move>().map_err(|err| {
                SessionError::Parse(format!("第 {ply} 手着法 `{text}` 无法解析：{err}"))
            })?;
            let analysis = analyze_move(&position, mv).unwrap_or_else(MoveAnalysis::idle);
            position
                .make_move(mv)
                .map_err(|err| SessionError::IllegalMove {
                    ply,
                    mv: text.clone(),
                    reason: err.to_string(),
                })?;
            keys.push(RepetitionKey::of(position));
            analyses.push(analysis);
        }

        let cursor = record.moves.len();
        Ok(Self {
            record,
            position,
            cursor,
            keys,
            analyses,
            declared: None,
        })
    }

    /// 当前局面。
    #[must_use]
    pub fn position(&self) -> Position {
        self.position
    }

    /// 已应用的着法数。
    #[must_use]
    pub fn cursor(&self) -> usize {
        self.cursor
    }

    /// 完整棋谱。
    #[must_use]
    pub fn record(&self) -> &GameRecord {
        &self.record
    }

    /// 在当前局面走一手；若处于复盘位置，先截断游标之后的旧着法。
    ///
    /// 非法着法不会改变会话状态。
    pub fn play(&mut self, mv: Move) -> Result<(), SessionError> {
        if self.status().is_over() {
            return Err(SessionError::GameOver);
        }
        let mut next = self.position;
        next.make_move(mv)
            .map_err(|err| SessionError::IllegalMove {
                ply: self.cursor,
                mv: mv.to_string(),
                reason: err.to_string(),
            })?;
        let analysis = analyze_move(&self.position, mv).unwrap_or_else(MoveAnalysis::idle);

        if self.cursor < self.record.moves.len() {
            self.record.moves.truncate(self.cursor);
        }
        self.keys.truncate(self.cursor + 1);
        self.analyses.truncate(self.cursor);
        // 从认输/超时后的终局位置分叉出新分支时，旧的终局声明必须失效。
        self.declared = None;
        self.record.result = None;
        self.record.push(mv);
        self.position = next;
        self.cursor += 1;
        self.keys.push(RepetitionKey::of(next));
        self.analyses.push(analysis);
        Ok(())
    }

    /// 回退一手；已在棋谱起点时返回 `false`。
    pub fn step_back(&mut self) -> bool {
        if self.cursor == 0 {
            return false;
        }
        match self.record.position_at(self.cursor - 1) {
            Ok(position) => {
                self.cursor -= 1;
                self.position = position;
                true
            }
            Err(_) => false,
        }
    }

    /// 前进一手；已在棋谱末尾时返回 `false`。
    pub fn step_forward(&mut self) -> bool {
        if self.cursor >= self.record.moves.len() {
            return false;
        }
        match self.record.position_at(self.cursor + 1) {
            Ok(position) => {
                self.cursor += 1;
                self.position = position;
                true
            }
            Err(_) => false,
        }
    }

    /// 跳转到重放 `ply` 手后的局面；越界返回错误且不改变会话。
    pub fn goto(&mut self, ply: usize) -> Result<(), SessionError> {
        let position = self.record.position_at(ply)?;
        self.position = position;
        self.cursor = ply;
        Ok(())
    }

    /// 跳到棋谱起点。
    pub fn first(&mut self) -> Result<(), SessionError> {
        self.goto(0)
    }

    /// 跳到棋谱末尾。
    pub fn last(&mut self) -> Result<(), SessionError> {
        self.goto(self.record.moves.len())
    }

    /// 悔棋：删除最后一手并回到上一局面；没有已应用的着法时返回 `false`。
    ///
    /// 若游标不在末尾，先截断游标之后的着法，再删除最后一手。
    pub fn undo(&mut self) -> bool {
        if self.cursor == 0 {
            return false;
        }
        if self.cursor < self.record.moves.len() {
            self.record.moves.truncate(self.cursor);
        }
        // 悔棋使认输/超时/协议和棋的终局失效。
        self.declared = None;
        self.record.result = None;
        let _ = self.record.moves.pop();
        self.cursor = self.record.moves.len();
        let history_len = self.cursor + 1;
        self.keys.truncate(history_len);
        self.analyses.truncate(self.cursor);
        match self.record.position_at(self.cursor) {
            Ok(position) => {
                self.position = position;
                true
            }
            Err(_) => false,
        }
    }

    /// 当前对局状态。
    ///
    /// 在基础状态之上叠加会话历史裁决。同一局面第三次出现时，取最近一个等距
    /// 循环的最小周期，按循环内该方的着法模式判定：
    ///
    /// - 长将：循环内该方每手都是将军；
    /// - 长杀：每手都是杀（一步杀威胁）；
    /// - 长捉：每手都是捉；
    /// - 一将一杀：将/杀交替且循环内无闲着；
    /// - 一将一捉：将/捉交替；
    /// - 一杀一捉：杀/捉交替；
    /// - 三者混合且无闲着：判负原因按「将 > 杀 > 捉」从重命名；
    /// - 循环内任一闲着（长兑、长跟等按闲处理）：允许，不判负。
    ///
    /// 双方均被禁止时比较严重程度（含杀、捉车/捉无根子、纯长将更重），严重
    /// 一方负，轻重相当判和；双方均允许时判三次重复和棋。若无法证明等距循环
    /// （非连续三次同局面），回退为三次重复和棋。
    ///
    /// 本版不实现自毙、献兼捉、多步将军得子、深远杀等复合规则；这类循环按其中
    /// 各着法的现有单步定性（将/杀/捉/闲）参与上述判定，可能漏判，不会误判。
    #[must_use]
    pub fn status(&self) -> Status {
        self.status_at(self.cursor)
    }

    /// 预览一手棋后的状态，不改变当前会话；非法着法返回错误。
    ///
    /// 供 AI 自陷护栏与测试使用：可据此判断某手是否会立即触发重复局面判负。
    pub fn preview(&self, mv: Move) -> Result<Status, SessionError> {
        let mut probe = self.clone();
        probe.play(mv)?;
        Ok(probe.status())
    }

    /// 在棋谱第 `cursor` 手之后的局面计算带历史裁决的状态。
    ///
    /// 调用方保证 `cursor < keys.len()`。
    ///
    /// 游标指向当前局面时直接读取 `self.position`，避免每帧 `status()` 都
    /// 全量重放棋谱（`position_at` 会逐步 `make_move` 并做合法校验）；只有
    /// 导出等低频、非当前游标的路径才重放。
    fn status_at(&self, cursor: usize) -> Status {
        // 认输/超时/协议和棋只作用于棋谱末尾；复盘到中间位置时按实际局面判定。
        if cursor == self.record.moves.len()
            && let Some(declared) = self.declared
        {
            return declared;
        }
        let base = if cursor == self.cursor {
            self.position.status()
        } else {
            self.record
                .position_at(cursor)
                .map_or_else(|_| self.position.status(), |position| position.status())
        };
        if base.is_over() {
            return base;
        }
        let Some(current) = self.keys.get(cursor) else {
            return base;
        };
        let occurrences = self
            .keys
            .iter()
            .take(cursor + 1)
            .filter(|key| *key == current)
            .count();
        if occurrences < 3 {
            return base;
        }
        let Some(period) = minimal_period(&self.keys, cursor) else {
            return Status::Draw {
                reason: DrawReason::ThreefoldRepetition,
            };
        };
        let cycle_start = cursor - period;
        let first_side = self.keys[cycle_start].side;
        let second_side = first_side.opposite();
        let mut first = CycleSide::default();
        let mut second = CycleSide::default();
        for ply in cycle_start..cursor {
            let stats = if self.keys[ply].side == first_side {
                &mut first
            } else {
                &mut second
            };
            let analysis = self.analyses.get(ply);
            let nature = analysis.map_or(MoveNature::Idle, |entry| entry.nature);
            match nature {
                MoveNature::Check => stats.checks += 1,
                MoveNature::MateThreat => stats.mates += 1,
                MoveNature::Idle => stats.idles += 1,
                MoveNature::Chase => {
                    stats.chases += 1;
                    if let Some(entry) = analysis {
                        for chase in &entry.chases {
                            if chase.kind == PieceKind::Chariot || !chase.rooted {
                                stats.severe = true;
                            }
                        }
                    }
                }
            }
        }
        adjudicate_cycle((first_side, first), (second_side, second))
    }

    /// `side` 认输，判对方胜；对局已结束时返回 `false`。
    pub fn resign(&mut self, side: Color) -> bool {
        self.declare(Status::Forfeit {
            winner: side.opposite(),
            reason: ForfeitReason::Resignation,
        })
    }

    /// `side` 超时，判对方胜；对局已结束时返回 `false`。
    pub fn declare_timeout(&mut self, side: Color) -> bool {
        self.declare(Status::Forfeit {
            winner: side.opposite(),
            reason: ForfeitReason::Timeout,
        })
    }

    /// 双方协议和棋；对局已结束时返回 `false`。
    pub fn agree_draw(&mut self) -> bool {
        self.declare(Status::Draw {
            reason: DrawReason::Agreement,
        })
    }

    /// 记录终局声明；同时把结果文本写入棋谱，避免认输/超时在存档后丢失。
    fn declare(&mut self, status: Status) -> bool {
        if self.status().is_over() {
            return false;
        }
        self.declared = Some(status);
        self.record.result = Some(notation::result_text(status).to_string());
        true
    }

    /// 当前是否处于认输/超时/协议和棋的终局声明。
    #[must_use]
    pub fn declared_outcome(&self) -> Option<Status> {
        self.declared
    }

    /// 当前局面的 FEN。
    #[must_use]
    pub fn fen(&self) -> String {
        self.position.to_fen()
    }

    /// 导出完整棋谱文本。
    ///
    /// `[Result]` 按棋谱末尾（而非复盘游标）计算，并叠加会话历史裁决，
    /// 因此长将与重复局面也能导出正确结果。
    #[must_use]
    pub fn export_text(&self) -> String {
        let status = self.status_at(self.record.moves.len());
        // 棋盘本身分出的胜负优先；否则沿用存档中的结果（认输/超时/协议和棋）。
        let forced = status.is_over().then(|| notation::result_text(status));
        notation::export_record_with_result(&self.record, forced)
    }

    /// 复制出完整棋谱。
    #[must_use]
    pub fn to_record(&self) -> GameRecord {
        self.record.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use xq_core::{Piece, START_FEN, Square, parse_xiangqi_fen};

    fn legal_sequence(initial: Position, count: usize) -> Vec<Move> {
        let mut position = initial;
        let mut moves = Vec::new();
        for _ in 0..count {
            let mv = position.legal_moves()[0];
            position.make_move(mv).expect("动态选择的着法必须合法");
            moves.push(mv);
        }
        moves
    }

    fn record_with(initial: Position, count: usize) -> GameRecord {
        let moves = legal_sequence(initial, count);
        let mut record = GameRecord::new(initial);
        for mv in moves {
            record.push(mv);
        }
        record
    }

    fn replay(initial: Position, moves: &[Move], count: usize) -> Position {
        let mut position = initial;
        for mv in &moves[..count] {
            position.make_move(*mv).expect("预设着法必须合法");
        }
        position
    }

    #[test]
    fn new_session_starts_at_initial_position() {
        let session = GameSession::new(Position::startpos());
        assert_eq!(session.cursor(), 0);
        assert_eq!(session.position(), Position::startpos());
        assert!(session.record().moves.is_empty());
        assert_eq!(session.fen(), START_FEN);
        assert!(!session.status().is_over());
    }

    #[test]
    fn from_record_places_cursor_at_end() {
        let record = record_with(Position::startpos(), 5);
        let expected = record.position_at(5).expect("终局可重放");
        let session = GameSession::from_record(record.clone()).expect("棋谱合法");
        assert_eq!(session.cursor(), 5);
        assert_eq!(session.position(), expected);
        assert_eq!(session.record(), &record);
    }

    #[test]
    fn from_record_rejects_invalid_refs() {
        let mut bad_fen = GameRecord::new(Position::startpos());
        bad_fen.initial_fen = "bad".to_string();
        assert!(matches!(
            GameSession::from_record(bad_fen),
            Err(SessionError::Fen(_))
        ));

        let mut bad_move = GameRecord::new(Position::startpos());
        bad_move.moves.push("a3a2".to_string());
        assert!(matches!(
            GameSession::from_record(bad_move),
            Err(SessionError::IllegalMove { ply: 0, .. })
        ));
    }

    #[test]
    fn play_appends_move_and_advances_cursor() {
        let mut session = GameSession::new(Position::startpos());
        let mv = Position::startpos().legal_moves()[0];
        session.play(mv).expect("合法着法");
        assert_eq!(session.cursor(), 1);
        assert_eq!(session.record().moves, [mv.to_string()]);
        assert_eq!(session.position(), replay(Position::startpos(), &[mv], 1));
    }

    #[test]
    fn illegal_play_keeps_session_unchanged() {
        let mut session = GameSession::new(Position::startpos());
        let illegal = "a0b0".parse::<Move>().expect("坐标格式合法");
        let err = session.play(illegal).expect_err("吃己方棋子必须被拒绝");
        assert!(matches!(err, SessionError::IllegalMove { ply: 0, .. }));
        assert_eq!(session.cursor(), 0);
        assert_eq!(session.position(), Position::startpos());
        assert!(session.record().moves.is_empty());
    }

    #[test]
    fn play_is_rejected_after_draw() {
        let initial =
            parse_xiangqi_fen("4k4/9/9/9/9/9/9/9/4A4/4K4 w - - 0 1").expect("测试 FEN 合法");
        assert!(
            matches!(initial.status(), Status::Draw { .. }),
            "该局面应判和"
        );
        let mv = initial.legal_moves()[0];
        let mut session = GameSession::new(initial);

        let err = session.play(mv).expect_err("和棋后不得继续落子");
        assert!(matches!(err, SessionError::GameOver), "实际为 {err:?}");
        assert_eq!(session.position(), initial, "局面不得改变");
        assert_eq!(session.cursor(), 0, "游标不得改变");
        assert!(session.record().moves.is_empty());

        session.goto(0).expect("回到起点");
        assert!(matches!(session.play(mv), Err(SessionError::GameOver)));
        assert_eq!(session.cursor(), 0);
    }

    #[test]
    fn fork_truncates_future_moves_and_exports_only_new_branch() {
        let initial = Position::startpos();
        let moves = legal_sequence(initial, 5);
        let record = record_with(initial, 5);
        let mut session = GameSession::from_record(record).expect("棋谱合法");

        session.goto(2).expect("跳转合法");
        let branch_position = session.position();
        let old_third = moves[2];
        let new_move = branch_position
            .legal_moves()
            .into_iter()
            .find(|mv| *mv != old_third)
            .expect("至少存在另一合法着法");

        session.play(new_move).expect("新分支着法合法");
        assert_eq!(session.cursor(), 3);
        assert_eq!(session.record().moves.len(), 3);
        assert_eq!(session.record().moves[0], moves[0].to_string());
        assert_eq!(session.record().moves[1], moves[1].to_string());
        assert_eq!(session.record().moves[2], new_move.to_string());
        assert_eq!(
            session.position(),
            replay(initial, &[moves[0], moves[1], new_move], 3)
        );

        let exported = session.export_text();
        let reimported = GameRecord::import_text(&exported).expect("新分支可导出导入");
        assert_eq!(reimported.moves, session.record().moves);
    }

    #[test]
    fn goto_first_last_and_out_of_range() {
        let mut session =
            GameSession::from_record(record_with(Position::startpos(), 4)).expect("棋谱合法");

        session.first().expect("回到起点");
        assert_eq!(session.cursor(), 0);
        assert_eq!(session.position(), Position::startpos());

        session.last().expect("跳到末尾");
        assert_eq!(session.cursor(), 4);

        let before_cursor = session.cursor();
        let before_position = session.position();
        assert!(session.goto(5).is_err());
        assert_eq!(session.cursor(), before_cursor);
        assert_eq!(session.position(), before_position);

        session.goto(2).expect("跳转合法");
        assert_eq!(session.cursor(), 2);
    }

    #[test]
    fn step_back_and_forward_respect_boundaries() {
        let mut session =
            GameSession::from_record(record_with(Position::startpos(), 3)).expect("棋谱合法");

        assert!(!session.step_forward());
        assert!(session.step_back());
        assert_eq!(session.cursor(), 2);
        assert!(session.step_forward());
        assert_eq!(session.cursor(), 3);

        session.first().expect("回到起点");
        assert!(!session.step_back());
    }

    #[test]
    fn undo_walks_back_and_respects_boundaries() {
        let initial = Position::startpos();
        let moves = legal_sequence(initial, 3);
        let mut session = GameSession::from_record(record_with(initial, 3)).expect("棋谱合法");

        assert!(session.undo());
        assert_eq!(session.cursor(), 2);
        assert_eq!(session.record().moves.len(), 2);
        assert_eq!(session.position(), replay(initial, &moves, 2));

        session.goto(1).expect("跳转合法");
        assert!(session.undo());
        assert_eq!(session.cursor(), 0);
        assert!(session.record().moves.is_empty());
        assert_eq!(session.position(), initial);
        assert!(!session.undo());
    }

    #[test]
    fn undo_at_start_does_not_truncate_future_moves() {
        let record = record_with(Position::startpos(), 3);
        let mut session = GameSession::from_record(record.clone()).expect("棋谱合法");
        session.first().expect("回到起点");

        assert!(!session.undo());
        assert_eq!(session.cursor(), 0);
        assert_eq!(session.record(), &record);
    }

    #[test]
    fn undo_from_middle_truncates_then_removes_last() {
        let mut session =
            GameSession::from_record(record_with(Position::startpos(), 5)).expect("棋谱合法");
        session.goto(2).expect("跳转合法");
        assert!(session.undo());
        assert_eq!(session.cursor(), 1);
        assert_eq!(session.record().moves.len(), 1);
    }

    #[test]
    fn failed_import_leaves_existing_session_untouched() {
        let mut session =
            GameSession::from_record(record_with(Position::startpos(), 2)).expect("棋谱合法");
        let before = session.to_record();

        for text in ["[Foo \"x\"]\n", "1. zzzz\n", "1. a3a2\n", "[FEN \"bad\"]\n"] {
            assert!(GameRecord::import_text(text).is_err());
            assert_eq!(session.record(), &before);
            assert_eq!(session.cursor(), 2);
        }

        let mv = session.position().legal_moves()[0];
        session.play(mv).expect("导入失败不影响继续落子");
    }

    #[test]
    fn record_conversion_roundtrips() {
        let record = record_with(Position::startpos(), 4);
        let session = GameSession::from_record(record.clone()).expect("棋谱合法");
        assert_eq!(session.to_record(), record);
        assert_eq!(session.export_text(), record.export_text());
    }

    /// 中性循环局面：红车在 h0、红帅 a0、黑将 e9，双方无将军。
    fn neutral_repetition_position() -> Position {
        parse_xiangqi_fen("4k4/9/9/9/9/9/9/9/9/K6R1 w - - 0 1").expect("测试 FEN 合法")
    }

    /// 长将局面：红车在 e0 将军黑将 e9，黑方先行。
    fn perpetual_check_position() -> Position {
        parse_xiangqi_fen("4k4/9/9/9/9/9/9/9/9/K3R4 b - - 0 1").expect("测试 FEN 合法")
    }

    fn play_cycle(session: &mut GameSession, cycle: &[&str], rounds: usize) {
        for _ in 0..rounds {
            for text in cycle {
                let mv = text.parse::<Move>().expect("循环着法坐标合法");
                session.play(mv).expect("循环着法必须合法");
            }
        }
    }

    #[test]
    fn neutral_repetition_is_threefold_draw() {
        let neutral = ["h0h1", "e9d9", "h1h0", "d9e9"];
        let mut session = GameSession::new(neutral_repetition_position());

        play_cycle(&mut session, &neutral, 1);
        assert_eq!(session.cursor(), 4);
        assert_eq!(
            session.status(),
            Status::Ongoing,
            "两个回合后只是第二次出现，尚未判和"
        );

        play_cycle(&mut session, &neutral, 1);
        assert_eq!(session.cursor(), 8);
        assert_eq!(
            session.status(),
            Status::Draw {
                reason: DrawReason::ThreefoldRepetition
            }
        );
        assert!(session.status().is_over());
        assert_eq!(session.status().winner(), None);
        assert!(
            session.export_text().contains("[Result \"1/2-1/2\"]"),
            "三次重复局面应导出和棋结果"
        );
    }

    #[test]
    fn perpetual_check_forfeits_the_checking_side() {
        let perpetual = ["e9d9", "e0d0", "d9e9", "d0e0"];
        let mut session = GameSession::new(perpetual_check_position());

        play_cycle(&mut session, &perpetual, 2);
        assert_eq!(session.cursor(), 8);
        assert_eq!(
            session.status(),
            Status::Forfeit {
                winner: Color::Black,
                reason: ForfeitReason::PerpetualCheck
            }
        );
        assert!(session.status().is_over());
        assert_eq!(session.status().winner(), Some(Color::Black));
        assert!(
            session.export_text().contains("[Result \"0-1\"]"),
            "长将判负应导出黑胜结果"
        );
    }

    #[test]
    fn perpetual_check_by_first_side_forfeits_first_side() {
        // 红帅 a0、红车 d0、黑将 e9，红方先行：红车每步都将军，红方为长将方。
        let initial =
            parse_xiangqi_fen("4k4/9/9/9/9/9/9/9/9/K2R5 w - - 0 1").expect("测试 FEN 合法");
        let perpetual = ["d0e0", "e9d9", "e0d0", "d9e9"];
        let mut session = GameSession::new(initial);

        play_cycle(&mut session, &perpetual, 2);
        assert_eq!(session.cursor(), 8);
        assert_eq!(
            session.status(),
            Status::Forfeit {
                winner: Color::Black,
                reason: ForfeitReason::PerpetualCheck
            },
            "长将方为红方，应判红负"
        );
        assert_eq!(session.status().winner(), Some(Color::Black));
    }

    #[test]
    fn export_uses_record_end_result_while_replaying() {
        let perpetual = ["e9d9", "e0d0", "d9e9", "d0e0"];
        let mut session = GameSession::new(perpetual_check_position());
        play_cycle(&mut session, &perpetual, 2);

        session.goto(2).expect("跳转到第 2 手");
        assert!(
            !session.status().is_over(),
            "游标不在末尾时当前局面并非终局"
        );
        assert!(
            session.export_text().contains("[Result \"0-1\"]"),
            "导出应按棋谱末尾的长将判负结果计算"
        );
    }

    #[test]
    fn undo_after_perpetual_check_revives_the_game() {
        let perpetual = ["e9d9", "e0d0", "d9e9", "d0e0"];
        let mut session = GameSession::new(perpetual_check_position());
        play_cycle(&mut session, &perpetual, 2);
        assert!(session.status().is_over());

        assert!(session.undo());
        assert_eq!(session.cursor(), 7);
        assert!(!session.status().is_over(), "退回到第 7 手后不应终局");

        let reply = "d0e0".parse::<Move>().expect("坐标合法");
        session.play(reply).expect("恢复到终局着法合法");
        assert_eq!(
            session.status(),
            Status::Forfeit {
                winner: Color::Black,
                reason: ForfeitReason::PerpetualCheck
            }
        );
    }

    #[test]
    fn from_record_rebuilds_repetition_history() {
        let perpetual = ["e9d9", "e0d0", "d9e9", "d0e0"];
        let mut session = GameSession::new(perpetual_check_position());
        play_cycle(&mut session, &perpetual, 2);

        let restored = GameSession::from_record(session.to_record()).expect("棋谱可恢复");
        assert_eq!(restored.cursor(), 8);
        assert_eq!(restored.status(), session.status());
        assert_eq!(
            restored.status(),
            Status::Forfeit {
                winner: Color::Black,
                reason: ForfeitReason::PerpetualCheck
            }
        );
    }

    #[test]
    fn resignation_records_result_and_undo_revives() {
        let mut session = GameSession::new(Position::startpos());
        let mv = Position::startpos().legal_moves()[0];
        session.play(mv).expect("合法着法");

        assert!(session.resign(Color::Red));
        assert_eq!(
            session.status(),
            Status::Forfeit {
                winner: Color::Black,
                reason: ForfeitReason::Resignation
            }
        );
        assert_eq!(session.record().result.as_deref(), Some("0-1"));
        assert!(session.export_text().contains("[Result \"0-1\"]"));
        assert!(!session.resign(Color::Black), "已结束对局不得重复认输");

        assert!(session.undo());
        assert_eq!(session.status(), Status::Ongoing);
        assert_eq!(session.record().result, None, "悔棋必须清除认输结果");
    }

    #[test]
    fn timeout_and_agreed_draw_are_terminal_and_exported() {
        let mut timed = GameSession::new(Position::startpos());
        assert!(timed.declare_timeout(Color::Black));
        assert_eq!(
            timed.status(),
            Status::Forfeit {
                winner: Color::Red,
                reason: ForfeitReason::Timeout
            }
        );
        assert_eq!(timed.record().result.as_deref(), Some("1-0"));

        let mut drawn = GameSession::new(Position::startpos());
        assert!(drawn.agree_draw());
        assert_eq!(
            drawn.status(),
            Status::Draw {
                reason: DrawReason::Agreement
            }
        );
        assert_eq!(drawn.record().result.as_deref(), Some("1/2-1/2"));
        assert!(
            drawn.export_text().contains("[Result \"1/2-1/2\"]"),
            "协议和棋必须导出和棋结果"
        );
    }

    #[test]
    fn declared_result_survives_record_roundtrip() {
        let mut session = GameSession::new(Position::startpos());
        session.resign(Color::Red);
        let text = session.export_text();
        let imported = GameRecord::import_text(&text).expect("含结果的棋谱可导入");
        assert_eq!(imported.result.as_deref(), Some("0-1"));

        let restored = GameSession::from_record(imported).expect("可恢复会话");
        assert!(restored.export_text().contains("[Result \"0-1\"]"));
    }

    #[test]
    fn branching_from_replay_truncates_repetition_history() {
        let neutral = ["h0h1", "e9d9", "h1h0", "d9e9"];
        let mut session = GameSession::new(neutral_repetition_position());
        play_cycle(&mut session, &neutral, 2);
        assert!(session.status().is_over());

        session.goto(2).expect("回到第 2 手");
        assert_eq!(session.status(), Status::Ongoing);
        let branch = "h1h2".parse::<Move>().expect("坐标合法");
        session.play(branch).expect("新分支着法合法");

        assert_eq!(session.cursor(), 3);
        assert_eq!(session.record().moves.len(), 3);
        assert!(!session.status().is_over(), "截断后不得误判终局");
        assert_eq!(session.status(), Status::Ongoing);
    }

    /// 长捉局面：黑马 e6 与红车 e4，黑方先行；红车循环追捉黑马。
    ///
    /// 原始任务 FEN 中马在 e7、车在 e5，与循环着法 `e6g7` 等不符，
    /// 这里将二者下移一格使着法成立。
    fn perpetual_chase_position() -> Position {
        parse_xiangqi_fen("3k5/9/9/4n4/9/4R4/9/9/9/K8 b - - 0 1").expect("测试 FEN 合法")
    }

    /// 红车 e4 追击被黑车 e8 保护的黑车 e5：净子力为 0，属兑/跟而非捉。
    fn defended_chariot_position() -> Position {
        parse_xiangqi_fen("4k4/4r4/9/9/4r4/3R5/9/9/9/3K5 b - - 0 1").expect("测试 FEN 合法")
    }

    const CHASE_CYCLE: [&str; 4] = ["e6g7", "e4g4", "g7e6", "g4e4"];

    fn chase_forfeit() -> Status {
        Status::Forfeit {
            winner: Color::Black,
            reason: ForfeitReason::PerpetualChase,
        }
    }

    #[test]
    fn perpetual_chase_forfeits_the_chasing_side() {
        let mut session = GameSession::new(perpetual_chase_position());
        play_cycle(&mut session, &CHASE_CYCLE, 2);

        assert_eq!(session.cursor(), 8);
        assert_eq!(session.status(), chase_forfeit());
        assert!(session.status().is_over());
        assert!(
            session.export_text().contains("[Result \"0-1\"]"),
            "长捉判负应导出黑胜结果"
        );
    }

    #[test]
    fn perpetual_check_by_black_forfeits_black() {
        // 黑将 a9、黑车 e9、红帅 e0，红方先行：黑车每步将军，黑方为长将方。
        let initial =
            parse_xiangqi_fen("k3r4/9/9/9/9/9/9/9/9/4K4 w - - 0 1").expect("测试 FEN 合法");
        let perpetual = ["e0d0", "e9d9", "d0e0", "d9e9"];
        let mut session = GameSession::new(initial);

        play_cycle(&mut session, &perpetual, 2);
        assert_eq!(session.cursor(), 8);
        assert_eq!(
            session.status(),
            Status::Forfeit {
                winner: Color::Red,
                reason: ForfeitReason::PerpetualCheck
            },
            "长将方为黑方，应判黑负"
        );
        assert_eq!(session.status().winner(), Some(Color::Red));
        assert_repetition_invariants(&session);
    }

    #[test]
    fn perpetual_chase_by_black_forfeits_black() {
        // 黑将 a9、黑车 e5、红马 e3、红帅 d0，红方先行：黑车每步追捉无根红马。
        let initial =
            parse_xiangqi_fen("k8/9/9/9/4r4/9/4N4/9/9/3K5 w - - 0 1").expect("测试 FEN 合法");
        let perpetual = ["e3g2", "e5g5", "g2e3", "g5e5"];
        let mut session = GameSession::new(initial);

        play_cycle(&mut session, &perpetual, 2);
        assert_eq!(session.cursor(), 8);
        assert_eq!(
            session.status(),
            Status::Forfeit {
                winner: Color::Red,
                reason: ForfeitReason::PerpetualChase
            },
            "长捉方为黑方，应判黑负"
        );
        assert_eq!(session.status().winner(), Some(Color::Red));
        assert_repetition_invariants(&session);
    }

    #[test]
    fn defended_piece_follow_is_threefold_draw() {
        let follow = ["e9f9", "d4e4", "f9e9", "e4d4"];
        let mut session = GameSession::new(defended_chariot_position());
        play_cycle(&mut session, &follow, 2);

        assert_eq!(session.cursor(), 8);
        assert_eq!(
            session.status(),
            Status::Draw {
                reason: DrawReason::ThreefoldRepetition
            },
            "攻击有根子属兑/跟，双方均为允许着法，应三次重复判和"
        );
    }

    #[test]
    fn preview_reports_forfeit_without_mutating() {
        let mut session = GameSession::new(perpetual_chase_position());
        play_cycle(&mut session, &CHASE_CYCLE, 1);
        for text in &CHASE_CYCLE[..3] {
            let mv = text.parse::<Move>().expect("循环着法坐标合法");
            session.play(mv).expect("循环着法必须合法");
        }
        assert_eq!(session.cursor(), 7);
        let before_status = session.status();
        assert_eq!(before_status, Status::Ongoing);

        let mv = "g4e4".parse::<Move>().expect("坐标合法");
        assert_eq!(
            session.preview(mv).expect("预览合法"),
            chase_forfeit(),
            "预览应报告红负长捉"
        );
        assert_eq!(session.cursor(), 7, "预览不得改变游标");
        assert_eq!(session.status(), before_status, "预览不得改变状态");

        let illegal = "a0b0".parse::<Move>().expect("坐标格式合法");
        assert!(session.preview(illegal).is_err(), "非法着法预览应报错");
    }

    /// 一将一捉循环：红车先用底线将军，回撤后转为追捉黑马，黑将往返应将/让路。
    fn check_and_chase_position() -> Position {
        parse_xiangqi_fen("4k4/9/9/9/n8/9/9/9/5K3/R8 w - - 0 1").expect("测试 FEN 合法")
    }

    const CHECK_AND_CHASE_CYCLE: [&str; 4] = ["a0e0", "e9d9", "e0a0", "d9e9"];

    #[test]
    fn check_and_chase_forfeits_the_repeating_side() {
        let mut session = GameSession::new(check_and_chase_position());
        play_cycle(&mut session, &CHECK_AND_CHASE_CYCLE, 2);

        assert_eq!(session.cursor(), 8);
        assert_eq!(
            session.status(),
            Status::Forfeit {
                winner: Color::Black,
                reason: ForfeitReason::PerpetualCheckAndChase,
            },
            "红方循环内一将一捉，应判红负"
        );
        assert!(session.export_text().contains("[Result \"0-1\"]"));

        let restored = GameSession::from_record(session.to_record()).expect("棋谱可恢复");
        assert_eq!(restored.status(), session.status());
    }

    #[test]
    fn perpetual_chase_survives_undo_and_record() {
        let mut session = GameSession::new(perpetual_chase_position());
        play_cycle(&mut session, &CHASE_CYCLE, 2);
        assert_eq!(session.status(), chase_forfeit());

        assert!(session.undo());
        assert_eq!(session.cursor(), 7);
        assert!(!session.status().is_over(), "悔棋后不得终局");

        let mv = "g4e4".parse::<Move>().expect("坐标合法");
        session.play(mv).expect("恢复终局着法必须合法");
        assert_eq!(session.status(), chase_forfeit());

        let restored = GameSession::from_record(session.to_record()).expect("棋谱可恢复");
        assert_eq!(restored.cursor(), 8);
        assert_eq!(restored.status(), session.status());
    }

    #[test]
    fn non_continuous_repetition_is_plain_draw() {
        // 同一局面在第 0/8/12 手出现，中间路径不等距：只判三次重复和棋，不做攻击定性。
        let detour = [
            "h0h1", "e9d9", "h1h2", "d9d8", "h2h3", "d8e8", "h3h0", "e8e9",
        ];
        let cycle = ["h0h1", "e9d9", "h1h0", "d9e9"];
        let mut session = GameSession::new(neutral_repetition_position());
        play_cycle(&mut session, &detour, 1);
        play_cycle(&mut session, &cycle, 1);
        assert_eq!(session.cursor(), 12);
        assert_eq!(
            session.status(),
            Status::Draw {
                reason: DrawReason::ThreefoldRepetition
            },
            "非等距三次同局面只能判三次重复和棋"
        );
    }

    /// 双方互相长捉对方无根马/车：红车 a5↔c5 追黑马 e5，黑车 a4↔c4 追红马 e4。
    fn mutual_chase_position() -> Position {
        parse_xiangqi_fen("4k4/9/9/9/R3n4/r3N4/9/9/9/3K5 w - - 0 1").expect("测试 FEN 合法")
    }

    const MUTUAL_CHASE_CYCLE: [&str; 4] = ["a5c5", "a4c4", "c5a5", "c4a4"];

    #[test]
    fn maintaining_chase_is_plain_draw() {
        let mut session = GameSession::new(mutual_chase_position());
        play_cycle(&mut session, &MUTUAL_CHASE_CYCLE, 2);

        assert_eq!(session.cursor(), 8);
        assert_eq!(
            session.status(),
            Status::Draw {
                reason: DrawReason::ThreefoldRepetition
            },
            "双方都在维持原有捉子关系（从捉到捉），均按闲处理，只判三次重复和"
        );
        assert!(session.export_text().contains("[Result \"1/2-1/2\"]"));
    }

    #[test]
    fn known_repetition_outcomes_satisfy_invariants() {
        // 长将（红方长将负）
        let perpetual_check = ["e9d9", "e0d0", "d9e9", "d0e0"];
        let mut session = GameSession::new(perpetual_check_position());
        play_cycle(&mut session, &perpetual_check, 2);
        assert_eq!(
            session.status(),
            Status::Forfeit {
                winner: Color::Black,
                reason: ForfeitReason::PerpetualCheck
            }
        );
        assert_repetition_invariants(&session);

        // 长捉（红方长捉负）
        let mut session = GameSession::new(perpetual_chase_position());
        play_cycle(&mut session, &CHASE_CYCLE, 2);
        assert_eq!(session.status(), chase_forfeit());
        assert_repetition_invariants(&session);

        // 一将一捉（红方负）
        let mut session = GameSession::new(check_and_chase_position());
        play_cycle(&mut session, &CHECK_AND_CHASE_CYCLE, 2);
        assert_eq!(
            session.status(),
            Status::Forfeit {
                winner: Color::Black,
                reason: ForfeitReason::PerpetualCheckAndChase
            }
        );
        assert_repetition_invariants(&session);

        // 从捉到捉（双方都在维持原有捉子关系）：按闲处理，三次重复和
        let mut session = GameSession::new(mutual_chase_position());
        play_cycle(&mut session, &MUTUAL_CHASE_CYCLE, 2);
        assert_eq!(
            session.status(),
            Status::Draw {
                reason: DrawReason::ThreefoldRepetition
            }
        );
        assert_repetition_invariants(&session);

        // 有根跟/兑（三次重复和）
        let follow = ["e9f9", "d4e4", "f9e9", "e4d4"];
        let mut session = GameSession::new(defended_chariot_position());
        play_cycle(&mut session, &follow, 2);
        assert_eq!(
            session.status(),
            Status::Draw {
                reason: DrawReason::ThreefoldRepetition
            }
        );
        assert_repetition_invariants(&session);
    }

    fn cycle_side(checks: u32, mates: u32, chases: u32, idles: u32, severe: bool) -> CycleSide {
        CycleSide {
            checks,
            mates,
            chases,
            idles,
            severe,
        }
    }

    #[test]
    fn cycle_adjudication_table() {
        let allowed = || cycle_side(0, 0, 0, 2, false);

        // 单方长将对允许：禁止方负，红黑各一次。
        assert_eq!(
            adjudicate_cycle(
                (Color::Red, cycle_side(2, 0, 0, 0, false)),
                (Color::Black, allowed())
            ),
            Status::Forfeit {
                winner: Color::Black,
                reason: ForfeitReason::PerpetualCheck
            }
        );
        assert_eq!(
            adjudicate_cycle(
                (Color::Red, allowed()),
                (Color::Black, cycle_side(2, 0, 0, 0, false))
            ),
            Status::Forfeit {
                winner: Color::Red,
                reason: ForfeitReason::PerpetualCheck
            }
        );

        // 单方长捉对允许。
        assert_eq!(
            adjudicate_cycle(
                (Color::Red, cycle_side(0, 0, 2, 0, false)),
                (Color::Black, allowed())
            ),
            Status::Forfeit {
                winner: Color::Black,
                reason: ForfeitReason::PerpetualChase
            }
        );

        // 一将一捉对允许。
        assert_eq!(
            adjudicate_cycle(
                (Color::Red, cycle_side(1, 0, 1, 0, false)),
                (Color::Black, allowed())
            ),
            Status::Forfeit {
                winner: Color::Black,
                reason: ForfeitReason::PerpetualCheckAndChase
            }
        );

        // 单方长杀对允许：判负，原因为 PerpetualMateThreat。
        assert_eq!(
            adjudicate_cycle(
                (Color::Red, cycle_side(0, 2, 0, 0, false)),
                (Color::Black, allowed())
            ),
            Status::Forfeit {
                winner: Color::Black,
                reason: ForfeitReason::PerpetualMateThreat
            }
        );

        // 一将一杀对允许。
        assert_eq!(
            adjudicate_cycle(
                (Color::Red, cycle_side(1, 1, 0, 0, false)),
                (Color::Black, allowed())
            ),
            Status::Forfeit {
                winner: Color::Black,
                reason: ForfeitReason::PerpetualCheckAndMateThreat
            }
        );

        // 一杀一捉对允许。
        assert_eq!(
            adjudicate_cycle(
                (Color::Red, cycle_side(0, 1, 1, 0, false)),
                (Color::Black, allowed())
            ),
            Status::Forfeit {
                winner: Color::Black,
                reason: ForfeitReason::PerpetualMateThreatAndChase
            }
        );

        // 三者混合（一将一杀一捉）按「将 > 杀 > 捉」命名为一将一杀。
        assert_eq!(
            adjudicate_cycle(
                (Color::Red, cycle_side(1, 1, 1, 0, false)),
                (Color::Black, allowed())
            ),
            Status::Forfeit {
                winner: Color::Black,
                reason: ForfeitReason::PerpetualCheckAndMateThreat
            }
        );

        // 双方普通长捉（不严重）：轻重相当判和。
        assert_eq!(
            adjudicate_cycle(
                (Color::Red, cycle_side(0, 0, 2, 0, false)),
                (Color::Black, cycle_side(0, 0, 2, 0, false))
            ),
            Status::Draw {
                reason: DrawReason::MutualProhibitedMoves
            }
        );

        // 一方严重长捉对另一方非严重：严重方负，红黑各一次。
        assert_eq!(
            adjudicate_cycle(
                (Color::Red, cycle_side(0, 0, 2, 0, true)),
                (Color::Black, cycle_side(0, 0, 2, 0, false))
            ),
            Status::Forfeit {
                winner: Color::Black,
                reason: ForfeitReason::PerpetualChase
            }
        );
        assert_eq!(
            adjudicate_cycle(
                (Color::Red, cycle_side(0, 0, 2, 0, false)),
                (Color::Black, cycle_side(0, 0, 2, 0, true))
            ),
            Status::Forfeit {
                winner: Color::Red,
                reason: ForfeitReason::PerpetualChase
            }
        );

        // 双方均严重：判和。
        assert_eq!(
            adjudicate_cycle(
                (Color::Red, cycle_side(0, 0, 2, 0, true)),
                (Color::Black, cycle_side(0, 0, 2, 0, true))
            ),
            Status::Draw {
                reason: DrawReason::MutualProhibitedMoves
            }
        );

        // 双方长杀：双方均严重（含杀），判和。
        assert_eq!(
            adjudicate_cycle(
                (Color::Red, cycle_side(0, 2, 0, 0, false)),
                (Color::Black, cycle_side(0, 2, 0, 0, false))
            ),
            Status::Draw {
                reason: DrawReason::MutualProhibitedMoves
            }
        );

        // 长杀（严重）对普通长捉（非严重）：含杀方更严重，判含杀方负。
        assert_eq!(
            adjudicate_cycle(
                (Color::Red, cycle_side(0, 2, 0, 0, false)),
                (Color::Black, cycle_side(0, 0, 2, 0, false))
            ),
            Status::Forfeit {
                winner: Color::Black,
                reason: ForfeitReason::PerpetualMateThreat
            }
        );
        assert_eq!(
            adjudicate_cycle(
                (Color::Red, cycle_side(0, 0, 2, 0, false)),
                (Color::Black, cycle_side(0, 2, 0, 0, false))
            ),
            Status::Forfeit {
                winner: Color::Red,
                reason: ForfeitReason::PerpetualMateThreat
            }
        );

        // 双方均允许：三次重复判和。
        assert_eq!(
            adjudicate_cycle((Color::Red, allowed()), (Color::Black, allowed())),
            Status::Draw {
                reason: DrawReason::ThreefoldRepetition
            }
        );
    }

    fn synthetic_key(index: usize) -> RepetitionKey {
        let square = Square::from_index(index).expect("索引合法");
        let mut board = Board::empty();
        board.set(square, Some(Piece::new(Color::Red, PieceKind::Horse)));
        RepetitionKey {
            board,
            side: Color::Red,
        }
    }

    #[test]
    fn minimal_period_helper() {
        let same = synthetic_key(50);

        // 索引 0/4/8 相同 → 最小周期 4。
        let mut keys: Vec<RepetitionKey> = (0..9).map(synthetic_key).collect();
        keys[0] = same.clone();
        keys[4] = same.clone();
        keys[8] = same.clone();
        assert_eq!(minimal_period(&keys, 8), Some(4));

        // 索引 0/4/12 相同但没有满足条件的周期 → None。
        let mut keys: Vec<RepetitionKey> = (0..13).map(synthetic_key).collect();
        keys[0] = same.clone();
        keys[4] = same.clone();
        keys[12] = same;
        assert_eq!(minimal_period(&keys, 12), None);
    }

    #[test]
    fn status_is_idempotent() {
        let mut session = GameSession::new(perpetual_chase_position());
        play_cycle(&mut session, &CHASE_CYCLE, 2);
        assert_eq!(session.status(), session.status());
    }

    #[test]
    fn from_record_handles_long_games() {
        // 500 手（中性循环重复 125 次）恢复不得卡顿，也不得 panic。
        let cycle = ["h0h1", "e9d9", "h1h0", "d9e9"];
        let initial = neutral_repetition_position();
        let mut position = initial;
        let mut record = GameRecord::new(initial);
        for _ in 0..125 {
            for text in cycle {
                let mv = text.parse::<Move>().expect("循环着法坐标合法");
                position.make_move(mv).expect("循环着法必须合法");
                record.push(mv);
            }
        }
        assert_eq!(record.moves.len(), 500);

        let started = std::time::Instant::now();
        let restored = GameSession::from_record(record).expect("500 手棋谱可恢复");
        let elapsed = started.elapsed();
        assert_eq!(restored.cursor(), 500);
        println!("from_record(500 plies) elapsed = {elapsed:?}");
    }

    /// 确定性 xorshift 随机源，仅用于属性测试，避免引入外部依赖。
    struct Rng(u64);

    impl Rng {
        fn new(seed: u64) -> Self {
            Self(seed | 1)
        }

        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }

        fn below(&mut self, bound: usize) -> usize {
            (self.next() % bound as u64) as usize
        }
    }

    /// 循环测试用的稀疏局面：黑将 e9、黑马 e5、红帅 d0、红车 g0，红方先行。
    fn random_cycle_position() -> Position {
        parse_xiangqi_fen("4k4/9/9/9/4n4/9/9/9/9/3K2R2 w - - 0 1").expect("测试 FEN 合法")
    }

    /// 随机挑一手「不吃子且走后对方未被将军」的合法着法。
    fn pick_quiet_move(rng: &mut Rng, position: &Position) -> Option<Move> {
        let quiet: Vec<Move> = position
            .legal_moves()
            .into_iter()
            .filter(|mv| position.board().get(mv.to).is_none())
            .filter(|mv| {
                let mut next = *position;
                next.make_move(*mv).is_ok() && !next.is_in_check()
            })
            .collect();
        if quiet.is_empty() {
            return None;
        }
        Some(quiet[rng.below(quiet.len())])
    }

    /// 统计 `side` 在 `[cycle_start, cursor)` 内各手的将/捉/闲次数。
    fn cycle_stats(
        session: &GameSession,
        cycle_start: usize,
        cursor: usize,
        side: Color,
    ) -> CycleSide {
        let mut stats = CycleSide::default();
        for ply in cycle_start..cursor {
            if session.keys[ply].side != side {
                continue;
            }
            match session.analyses[ply].nature {
                MoveNature::Check => stats.checks += 1,
                MoveNature::MateThreat => stats.mates += 1,
                MoveNature::Chase => {
                    stats.chases += 1;
                    for chase in &session.analyses[ply].chases {
                        if chase.kind == PieceKind::Chariot || !chase.rooted {
                            stats.severe = true;
                        }
                    }
                }
                MoveNature::Idle => stats.idles += 1,
            }
        }
        stats
    }

    /// 校验三次重复终局的裁决与 `keys`/`analyses` 自洽。
    fn assert_repetition_invariants(session: &GameSession) {
        let status = session.status();
        assert_eq!(status, session.status(), "status() 必须幂等");

        let rebuilt = GameSession::from_record(session.to_record()).expect("棋谱可重建");
        assert_eq!(rebuilt.cursor(), session.cursor());
        assert_eq!(rebuilt.status(), status, "from_record 重建后状态必须一致");
        assert!(status.is_over(), "同一局面第三次出现必须终局");

        let cursor = session.cursor();
        let Some(period) = minimal_period(&session.keys, cursor) else {
            assert!(
                matches!(
                    status,
                    Status::Draw {
                        reason: DrawReason::ThreefoldRepetition
                    }
                ),
                "无法证明等距循环时只能三次重复和棋，实际为 {status:?}"
            );
            return;
        };
        let cycle_start = cursor - period;

        match status {
            Status::Forfeit { winner, reason } => {
                let loser = winner.opposite();
                let stats = cycle_stats(session, cycle_start, cursor, loser);
                assert_eq!(
                    stats.idles, 0,
                    "判负方 {loser:?} 在最小周期内不得含闲着：{stats:?}"
                );
                match reason {
                    ForfeitReason::PerpetualCheck => assert!(
                        stats.checks > 0 && stats.mates == 0 && stats.chases == 0,
                        "长将判负应与周期模式一致：{stats:?}"
                    ),
                    ForfeitReason::PerpetualChase => assert!(
                        stats.chases > 0 && stats.checks == 0 && stats.mates == 0,
                        "长捉判负应与周期模式一致：{stats:?}"
                    ),
                    ForfeitReason::PerpetualCheckAndChase => assert!(
                        stats.checks > 0 && stats.chases > 0 && stats.mates == 0,
                        "一将一捉判负应与周期模式一致：{stats:?}"
                    ),
                    ForfeitReason::PerpetualMateThreat => assert!(
                        stats.mates > 0 && stats.checks == 0 && stats.chases == 0,
                        "长杀判负应与周期模式一致：{stats:?}"
                    ),
                    ForfeitReason::PerpetualCheckAndMateThreat => assert!(
                        stats.checks > 0 && stats.mates > 0,
                        "一将一杀判负应与周期模式一致：{stats:?}"
                    ),
                    ForfeitReason::PerpetualMateThreatAndChase => assert!(
                        stats.mates > 0 && stats.chases > 0 && stats.checks == 0,
                        "一杀一捉判负应与周期模式一致：{stats:?}"
                    ),
                    other => panic!("随机循环不应产生 {other:?} 判负"),
                }
            }
            Status::Draw {
                reason: DrawReason::MutualProhibitedMoves,
            } => {
                for side in [Color::Red, Color::Black] {
                    let stats = cycle_stats(session, cycle_start, cursor, side);
                    assert_eq!(stats.idles, 0, "双方禁止时 {side:?} 不得含闲着：{stats:?}");
                    assert!(
                        stats.checks > 0 || stats.mates > 0 || stats.chases > 0,
                        "双方禁止时 {side:?} 必须有将、杀或捉：{stats:?}"
                    );
                }
            }
            _ => {}
        }
    }

    #[test]
    fn random_reversible_cycle_invariants() {
        let initial = random_cycle_position();
        let mut rng = Rng::new(0x5EED_1234_5678_9ABC);
        let mut constructed = 0usize;
        let mut outcomes = Vec::new();

        for _ in 0..128 {
            let mut session = GameSession::new(initial);

            let Some(r1) = pick_quiet_move(&mut rng, &session.position()) else {
                continue;
            };
            if session.play(r1).is_err() {
                continue;
            }
            let Some(b1) = pick_quiet_move(&mut rng, &session.position()) else {
                continue;
            };
            if session.play(b1).is_err() {
                continue;
            }

            // 回退着法必须仍在当前合法着法列表中；否则丢弃本次尝试。
            let r2 = Move::new(r1.to, r1.from);
            if !session.position().legal_moves().contains(&r2) || session.play(r2).is_err() {
                continue;
            }
            let b2 = Move::new(b1.to, b1.from);
            if !session.position().legal_moves().contains(&b2) || session.play(b2).is_err() {
                continue;
            }

            assert_eq!(
                session.keys[session.cursor()],
                RepetitionKey::of(initial),
                "可逆循环走完 4 手应回到起始局面"
            );
            assert_eq!(session.status(), Status::Ongoing, "第二次同局面尚未终局");

            // 再走一遍同样 4 手，同一局面必然第三次出现。
            for mv in [r1, b1, r2, b2] {
                session.play(mv).expect("已确认可逆的循环着法必须可重复");
            }
            assert_eq!(session.cursor(), 8);

            assert_repetition_invariants(&session);
            outcomes.push(session.status());
            constructed += 1;
        }

        println!("random cycles constructed = {constructed}, outcomes = {outcomes:?}");
        assert!(constructed > 0, "随机尝试必须至少构造出一个可逆循环");
    }

    /// 红方长杀：红马 h0↔g2 每手都不将军，但红车 e1 始终可吃 e8 黑马，
    /// 由 e0 红车保护，黑将 e9 被己方 d9/f9/e8 三马堵死，构成一步杀。
    fn red_mate_threat_position() -> Position {
        parse_xiangqi_fen("3nkn3/3nn4/9/9/n8/9/9/9/4R4/3KRR1N1 w - - 0 1").expect("测试 FEN 合法")
    }

    const RED_MATE_THREAT_CYCLE: [&str; 4] = ["h0g2", "a5b7", "g2h0", "b7a5"];

    /// 黑方长杀：黑马 h9↔g7 每手都不将军，但黑车 e8 始终可吃 e1 红马，
    /// 由 e9 黑车保护，红帅 e0 被己方 d0/f0/e1 三马堵死。
    fn black_mate_threat_position() -> Position {
        parse_xiangqi_fen("3krr1n1/4r4/9/9/9/N8/9/9/3NN4/3NKN3 b - - 0 1").expect("测试 FEN 合法")
    }

    const BLACK_MATE_THREAT_CYCLE: [&str; 4] = ["h9g7", "a4b2", "g7h9", "b2a4"];

    fn mate_threat_forfeit(winner: Color) -> Status {
        Status::Forfeit {
            winner,
            reason: ForfeitReason::PerpetualMateThreat,
        }
    }

    #[test]
    fn perpetual_mate_threat_cycle_analyses_are_mate_and_idle() {
        // 逐手确认骨架：攻击方每手为杀，被攻方每手为闲。
        for (fen, cycle, attacker) in [
            (
                red_mate_threat_position(),
                RED_MATE_THREAT_CYCLE,
                Color::Red,
            ),
            (
                black_mate_threat_position(),
                BLACK_MATE_THREAT_CYCLE,
                Color::Black,
            ),
        ] {
            let mut session = GameSession::new(fen);
            for text in cycle {
                let mv = text.parse::<Move>().expect("坐标合法");
                let expected = if session.position().side_to_move() == attacker {
                    MoveNature::MateThreat
                } else {
                    MoveNature::Idle
                };
                assert_eq!(
                    analyze_move(&session.position(), mv).map(|entry| entry.nature),
                    Some(expected),
                    "{text} 的分类不符"
                );
                session.play(mv).expect("循环着法必须合法");
            }
        }
    }

    #[test]
    fn red_perpetual_mate_threat_forfeits_red() {
        let mut session = GameSession::new(red_mate_threat_position());
        play_cycle(&mut session, &RED_MATE_THREAT_CYCLE, 2);

        assert_eq!(session.cursor(), 8);
        assert_eq!(
            session.status(),
            mate_threat_forfeit(Color::Black),
            "红方长杀应判红负、黑胜"
        );
        assert!(session.status().is_over());
        assert_eq!(session.status().winner(), Some(Color::Black));
        assert!(
            session.export_text().contains("[Result \"0-1\"]"),
            "红方长杀判负应导出黑胜 0-1"
        );
        assert_repetition_invariants(&session);
    }

    #[test]
    fn black_perpetual_mate_threat_forfeits_black() {
        let mut session = GameSession::new(black_mate_threat_position());
        play_cycle(&mut session, &BLACK_MATE_THREAT_CYCLE, 2);

        assert_eq!(session.cursor(), 8);
        assert_eq!(
            session.status(),
            mate_threat_forfeit(Color::Red),
            "黑方长杀应判黑负、红胜"
        );
        assert_eq!(session.status().winner(), Some(Color::Red));
        assert!(
            session.export_text().contains("[Result \"1-0\"]"),
            "黑方长杀判负应导出红胜 1-0"
        );
        assert_repetition_invariants(&session);
    }

    #[test]
    fn perpetual_mate_threat_survives_undo_record_and_preview() {
        let mut session = GameSession::new(red_mate_threat_position());
        play_cycle(&mut session, &RED_MATE_THREAT_CYCLE, 2);
        let terminal = session.status();
        assert_eq!(terminal, mate_threat_forfeit(Color::Black));
        assert_eq!(session.status(), terminal, "status() 必须幂等");

        assert!(
            session.export_text().contains("[Result \"0-1\"]"),
            "长杀终局导出应含 0-1"
        );

        let restored = GameSession::from_record(session.to_record()).expect("棋谱可恢复");
        assert_eq!(restored.cursor(), session.cursor());
        assert_eq!(restored.status(), terminal, "from_record 重建状态必须一致");

        assert!(session.undo());
        assert_eq!(session.cursor(), 7);
        assert!(!session.status().is_over(), "悔棋后不得终局");

        let last = "b7a5".parse::<Move>().expect("坐标合法");
        assert_eq!(
            session.preview(last).expect("预览合法"),
            terminal,
            "预览应报告长杀判负"
        );
        assert_eq!(session.cursor(), 7, "预览不得改变游标");

        session.play(last).expect("恢复终局着法必须合法");
        assert_eq!(session.status(), terminal);
    }

    /// 一将一杀：红车 e1↔b1 时而不将军但保持一步杀（a0→a9，黑 f9 车堵住 f9、
    /// e8 由红马 g7 控制、d9 被 a9 车线覆盖），时而回到 e1 将军；黑马 e5↔g4 为闲。
    fn check_and_mate_threat_position() -> Position {
        parse_xiangqi_fen("4kr3/9/6N2/9/4n4/9/9/9/4R4/R2K5 w - - 0 1").expect("测试 FEN 合法")
    }

    const CHECK_AND_MATE_THREAT_CYCLE: [&str; 4] = ["e1b1", "e5g4", "b1e1", "g4e5"];

    /// 一杀一捉：红马 e6↔f4 时而不将军但保持一步杀（红马 h6→g8，d9 由 b8 马控制，
    /// f9 由黑马堵住，e8 由黑士堵住），时而追捉无根黑马 g7；黑马 f9↔g7 为闲。
    fn mate_threat_and_chase_position() -> Position {
        parse_xiangqi_fen("4kn3/1N2a4/9/4N2N1/9/9/9/9/9/3K5 w - - 0 1").expect("测试 FEN 合法")
    }

    const MATE_THREAT_AND_CHASE_CYCLE: [&str; 4] = ["e6f4", "f9g7", "f4e6", "g7f9"];

    #[test]
    fn check_and_mate_threat_alternates_and_forfeits() {
        let mut session = GameSession::new(check_and_mate_threat_position());
        let expected = [
            MoveNature::MateThreat,
            MoveNature::Idle,
            MoveNature::Check,
            MoveNature::Idle,
        ];
        for text in &CHECK_AND_MATE_THREAT_CYCLE {
            let mv = text.parse::<Move>().expect("坐标合法");
            let nature = analyze_move(&session.position(), mv).expect("循环着法必须合法");
            assert_eq!(
                nature.nature,
                expected[session.cursor() % 4],
                "{text} 的分类不符"
            );
            session.play(mv).expect("循环着法必须合法");
        }

        play_cycle(&mut session, &CHECK_AND_MATE_THREAT_CYCLE, 1);
        assert_eq!(session.cursor(), 8);
        assert_eq!(
            session.status(),
            Status::Forfeit {
                winner: Color::Black,
                reason: ForfeitReason::PerpetualCheckAndMateThreat,
            },
            "红方一将一杀应判红负"
        );
        assert!(session.export_text().contains("[Result \"0-1\"]"));
        assert_repetition_invariants(&session);
    }

    #[test]
    fn mate_threat_and_chase_alternates_and_forfeits() {
        let mut session = GameSession::new(mate_threat_and_chase_position());
        let expected = [
            MoveNature::MateThreat,
            MoveNature::Idle,
            MoveNature::Chase,
            MoveNature::Idle,
        ];
        for text in &MATE_THREAT_AND_CHASE_CYCLE {
            let mv = text.parse::<Move>().expect("坐标合法");
            let nature = analyze_move(&session.position(), mv).expect("循环着法必须合法");
            assert_eq!(
                nature.nature,
                expected[session.cursor() % 4],
                "{text} 的分类不符"
            );
            session.play(mv).expect("循环着法必须合法");
        }

        play_cycle(&mut session, &MATE_THREAT_AND_CHASE_CYCLE, 1);
        assert_eq!(session.cursor(), 8);
        assert_eq!(
            session.status(),
            Status::Forfeit {
                winner: Color::Black,
                reason: ForfeitReason::PerpetualMateThreatAndChase,
            },
            "红方一杀一捉应判红负"
        );
        assert!(session.export_text().contains("[Result \"0-1\"]"));
        assert_repetition_invariants(&session);
    }

    // ===== 红队审计：自毙 / 献兼捉 / 多步将军得子 与攻击定性回归 =====

    /// 自毙/自我阻塞循环：红车 e4↔e5、黑车 e9↔e8，黑马 d4 静止。
    /// FEN `3kr4/9/9/9/9/3nR4/9/9/9/4K4 w`（红方先行）。
    /// 红车落到 e4 时表面捉黑马 d4，但离线即开 e 线被黑车 e9 照将（自毙），
    /// 故每手均按闲处理，循环只能三次重复判和，不得判长捉。
    fn self_block_position() -> Position {
        parse_xiangqi_fen("3kr4/9/9/9/9/3nR4/9/9/9/4K4 w - - 0 1").expect("测试 FEN 合法")
    }

    const SELF_BLOCK_CYCLE: [&str; 4] = ["e4e5", "e9e8", "e5e4", "e8e9"];

    #[test]
    fn self_block_chase_cycle_is_threefold_draw() {
        let mut session = GameSession::new(self_block_position());
        play_cycle(&mut session, &SELF_BLOCK_CYCLE, 2);

        assert_eq!(session.cursor(), 8);
        assert_eq!(
            session.status(),
            Status::Draw {
                reason: DrawReason::ThreefoldRepetition
            },
            "自毙/自我阻塞造成的表面捉子不得升级为长捉判负"
        );
        assert!(session.export_text().contains("[Result \"1/2-1/2\"]"));
    }

    /// 献兼捉循环：红马 c3↔b5、黑马 d6↔f5。
    /// FEN `1r2k4/9/9/3n5/9/4P4/2N6/9/9/4K4 w`（红方先行）。
    /// c3b5 一边送吃红马（黑车 b9 可吃 b5）、一边捉无根黑马 d6，按 26.4 判捉；
    /// 但循环内另有闲着，整体属允许着法，三次重复判和而非长捉负。
    fn sacrifice_chase_position() -> Position {
        parse_xiangqi_fen("1r2k4/9/9/3n5/9/4P4/2N6/9/9/4K4 w - - 0 1").expect("测试 FEN 合法")
    }

    const SACRIFICE_CHASE_CYCLE: [&str; 4] = ["c3b5", "d6f5", "b5c3", "f5d6"];

    #[test]
    fn sacrifice_and_chase_cycle_is_threefold_draw() {
        let mut session = GameSession::new(sacrifice_chase_position());
        // 先确认 26.4：送吃兼捉按捉，且被捉的是无根黑马 d6。
        let first = analyze_move(
            &session.position(),
            "c3b5".parse::<Move>().expect("坐标合法"),
        )
        .expect("循环着法必须合法");
        assert_eq!(first.nature, MoveNature::Chase);

        play_cycle(&mut session, &SACRIFICE_CHASE_CYCLE, 2);
        assert_eq!(session.cursor(), 8);
        assert_eq!(
            session.status(),
            Status::Draw {
                reason: DrawReason::ThreefoldRepetition
            },
            "献兼捉只在一手为捉、另一手为闲，应三次重复判和，不得伪判长捉"
        );
    }

    /// 多步将军得子循环：黑将 e9↔d9，红车 e0↔d0 每手将军，同时底线威胁黑马 b0。
    /// FEN `4k4/9/9/9/9/9/9/9/9/Kn2R4 b`（黑方先行、正被将）。
    fn multi_step_check_position() -> Position {
        parse_xiangqi_fen("4k4/9/9/9/9/9/9/9/9/Kn2R4 b - - 0 1").expect("测试 FEN 合法")
    }

    const MULTI_STEP_CHECK_CYCLE: [&str; 4] = ["e9d9", "e0d0", "d9e9", "d0e0"];

    #[test]
    fn multi_step_check_gaining_material_forfeits_as_perpetual_check() {
        let mut session = GameSession::new(multi_step_check_position());
        play_cycle(&mut session, &MULTI_STEP_CHECK_CYCLE, 2);

        assert_eq!(session.cursor(), 8);
        assert_eq!(
            session.status(),
            Status::Forfeit {
                winner: Color::Black,
                reason: ForfeitReason::PerpetualCheck
            },
            "连续将军兼威胁得子仍按长将判红负，不得误判为长捉或长杀"
        );
        // 不变量同时验证循环内无杀、无捉（否则原因不会是纯长将）。
        assert_repetition_invariants(&session);
    }

    #[test]
    fn ordinary_long_chase_and_mate_threat_regression() {
        // 普通长捉：红车循环追捉无根黑马，应仍判红负长捉，未被反杀/自毙逻辑误取消。
        let mut chase = GameSession::new(perpetual_chase_position());
        play_cycle(&mut chase, &CHASE_CYCLE, 2);
        assert_eq!(chase.status(), chase_forfeit());
        assert_repetition_invariants(&chase);

        // 普通长杀：红方每手保持一步杀，应仍判红负长杀，未漏判或改判。
        let mut mate = GameSession::new(red_mate_threat_position());
        play_cycle(&mut mate, &RED_MATE_THREAT_CYCLE, 2);
        assert_eq!(mate.status(), mate_threat_forfeit(Color::Black));
        assert_repetition_invariants(&mate);
    }
}
