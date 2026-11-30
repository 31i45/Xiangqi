//! 对局局面：棋盘、走子方与回合计数器。

use std::fmt;

use crate::board::Board;
use crate::color::Color;
use crate::movegen;
use crate::mv::Move;
use crate::piece::PieceKind;

/// 自然限着阈值：连续 120 半步（60 回合）无吃子即判和。
///
/// 按《中国象棋竞赛规则》，只有吃子才清零；兵/卒移动不重置计数。
const SIXTY_MOVE_RULE_HALFMOVES: u32 = 120;

/// 一局棋的完整局面。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Position {
    board: Board,
    side_to_move: Color,
    halfmove_clock: u32,
    fullmove_number: u32,
}

impl Position {
    /// 标准开局。
    #[must_use]
    pub fn startpos() -> Self {
        Self::new(Board::startpos(), Color::Red)
    }

    /// 由棋盘与走子方构造局面，半回合与回合数分别为 0 与 1。
    #[must_use]
    pub const fn new(board: Board, side_to_move: Color) -> Self {
        Self {
            board,
            side_to_move,
            halfmove_clock: 0,
            fullmove_number: 1,
        }
    }

    pub(crate) const fn with_counters(
        board: Board,
        side_to_move: Color,
        halfmove_clock: u32,
        fullmove_number: u32,
    ) -> Self {
        Self {
            board,
            side_to_move,
            halfmove_clock,
            fullmove_number,
        }
    }

    /// 返回棋盘。
    #[must_use]
    pub fn board(&self) -> &Board {
        &self.board
    }

    /// 返回当前走子方。
    #[must_use]
    pub fn side_to_move(&self) -> Color {
        self.side_to_move
    }

    /// 返回半回合计数（距上次吃子或兵/卒移动的步数）。
    #[must_use]
    pub fn halfmove_clock(&self) -> u32 {
        self.halfmove_clock
    }

    /// 返回回合数（从 1 开始，黑方走完后递增）。
    #[must_use]
    pub fn fullmove_number(&self) -> u32 {
        self.fullmove_number
    }

    /// 序列化为完整 FEN。
    #[must_use]
    pub fn to_fen(&self) -> String {
        let side = match self.side_to_move {
            Color::Red => 'w',
            Color::Black => 'b',
        };
        format!(
            "{} {side} - - {} {}",
            self.board.to_fen(),
            self.halfmove_clock,
            self.fullmove_number
        )
    }

    /// 当前走子方的全部合法走法。
    #[must_use]
    pub fn legal_moves(&self) -> Vec<Move> {
        movegen::legal_moves(&self.board, self.side_to_move)
    }

    /// 判断一步走法是否合法。
    #[must_use]
    pub fn is_legal(&self, mv: Move) -> bool {
        let Some(piece) = self.board.get(mv.from) else {
            return false;
        };
        if piece.color != self.side_to_move {
            return false;
        }
        if self
            .board
            .get(mv.to)
            .is_some_and(|target| target.color == piece.color)
        {
            return false;
        }
        if !movegen::pseudo_legal_moves(&self.board, self.side_to_move).contains(&mv) {
            return false;
        }
        let mut next = self.board;
        next.set(mv.to, Some(piece));
        next.set(mv.from, None);
        !movegen::is_in_check(&next, self.side_to_move)
    }

    /// 判断当前走子方是否被将军。
    #[must_use]
    pub fn is_in_check(&self) -> bool {
        movegen::is_in_check(&self.board, self.side_to_move)
    }

    /// 返回当前对局状态。
    ///
    /// 优先级：将死 → 困毙 → 和棋（子力不足 / 自然限着）→ 将军 → 进行中。
    #[must_use]
    pub fn status(&self) -> Status {
        let in_check = self.is_in_check();
        let has_legal_moves = !self.legal_moves().is_empty();
        if !has_legal_moves {
            return if in_check {
                Status::Checkmate {
                    winner: self.side_to_move.opposite(),
                }
            } else {
                Status::Stalemate {
                    winner: self.side_to_move.opposite(),
                }
            };
        }
        if self.is_insufficient_material() {
            return Status::Draw {
                reason: DrawReason::InsufficientMaterial,
            };
        }
        if self.halfmove_clock >= SIXTY_MOVE_RULE_HALFMOVES {
            return Status::Draw {
                reason: DrawReason::SixtyMoveRule,
            };
        }
        if in_check {
            Status::Check
        } else {
            Status::Ongoing
        }
    }

    /// 双方是否都已没有车、马、炮、兵/卒等进攻子力。
    ///
    /// 只允许将/帅、仕/士、相/象时判为子力不足。
    #[must_use]
    pub fn is_insufficient_material(&self) -> bool {
        self.board.pieces().all(|(_, piece)| {
            matches!(
                piece.kind,
                PieceKind::King | PieceKind::Advisor | PieceKind::Elephant
            )
        })
    }

    /// 执行一步合法走法。
    ///
    /// 成功后切换走子方、更新半回合与回合计数。
    pub fn make_move(&mut self, mv: Move) -> Result<(), MoveError> {
        let Some(piece) = self.board.get(mv.from) else {
            return Err(MoveError::NoPiece);
        };
        if piece.color != self.side_to_move {
            return Err(MoveError::WrongSide);
        }
        if self
            .board
            .get(mv.to)
            .is_some_and(|target| target.color == piece.color)
        {
            return Err(MoveError::CapturesOwnPiece);
        }
        if !self.is_legal(mv) {
            return Err(MoveError::IllegalMove);
        }

        let is_capture = self.board.get(mv.to).is_some();
        self.board.set(mv.to, Some(piece));
        self.board.set(mv.from, None);

        if is_capture {
            self.halfmove_clock = 0;
        } else {
            self.halfmove_clock += 1;
        }
        if self.side_to_move == Color::Black {
            self.fullmove_number += 1;
        }
        self.side_to_move = self.side_to_move.opposite();
        Ok(())
    }
}

/// 走子失败的原因。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MoveError {
    /// 起点没有棋子。
    NoPiece,
    /// 起点棋子属于对方。
    WrongSide,
    /// 目标位置是自己的棋子。
    CapturesOwnPiece,
    /// 走法不符合规则，或走后自己被将军。
    IllegalMove,
}

impl fmt::Display for MoveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoPiece => write!(f, "起点没有棋子"),
            Self::WrongSide => write!(f, "不能移动对方的棋子"),
            Self::CapturesOwnPiece => write!(f, "不能吃自己的棋子"),
            Self::IllegalMove => write!(f, "非法着法"),
        }
    }
}

impl std::error::Error for MoveError {}

/// 和棋原因。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DrawReason {
    /// 双方均无进攻子力，只剩将/帅、仕/士、相/象。
    InsufficientMaterial,
    /// 连续 120 半步（60 回合）没有吃子或兵/卒移动。
    SixtyMoveRule,
    /// 同一局面（棋盘与走子方）第三次出现。
    ///
    /// 该原因需要完整对局历史，由会话层判定；[`Position::status`] 本身没有
    /// 历史信息，不会产生此值。
    ThreefoldRepetition,
    /// 双方均为禁止着法且轻重相当，不变作和。
    MutualProhibitedMoves,
    /// 双方协议和棋。
    Agreement,
}

/// 判负原因。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ForfeitReason {
    /// 单方连续将军循环，构成规则禁止的长将。
    PerpetualCheck,
    /// 单方循环内每手均为捉。
    PerpetualChase,
    /// 单方循环内每手均为将或捉，且将捉交替。
    PerpetualCheckAndChase,
    /// 单方循环内每手均为杀：循环内既无将军也非捉子，而是持续保持一步杀。
    PerpetualMateThreat,
    /// 单方循环内每手为将或杀，且两者都有（含一将一杀；同时含捉时仍按此命名）。
    PerpetualCheckAndMateThreat,
    /// 单方循环内每手为杀或捉，且两者都有（长杀兼捉，含一杀一捉）。
    PerpetualMateThreatAndChase,
    /// 一方主动认输。
    Resignation,
    /// 一方用时耗尽。
    Timeout,
}

/// 对局状态。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// 对局进行中，当前走子方未被将军。
    Ongoing,
    /// 对局进行中，当前走子方正被将军。
    Check,
    /// 将死：当前走子方被将军且无合法着法。
    Checkmate {
        /// 胜方。
        winner: Color,
    },
    /// 困毙：当前走子方未被将军且无合法着法；中国象棋中同样判负。
    Stalemate {
        /// 胜方。
        winner: Color,
    },
    /// 和棋，`reason` 为可证明的判和原因。
    Draw {
        /// 判和原因。
        reason: DrawReason,
    },
    /// 判负，`winner` 为胜方，`reason` 为判负原因。
    Forfeit {
        /// 胜方。
        winner: Color,
        /// 判负原因。
        reason: ForfeitReason,
    },
}

impl Status {
    /// 对局是否已经结束（含和棋与判负）。
    #[must_use]
    pub const fn is_over(self) -> bool {
        matches!(
            self,
            Self::Checkmate { .. }
                | Self::Stalemate { .. }
                | Self::Draw { .. }
                | Self::Forfeit { .. }
        )
    }

    /// 若对局结束，返回胜方；和棋返回 `None`。
    #[must_use]
    pub const fn winner(self) -> Option<Color> {
        match self {
            Self::Checkmate { winner }
            | Self::Stalemate { winner }
            | Self::Forfeit { winner, .. } => Some(winner),
            Self::Ongoing | Self::Check | Self::Draw { .. } => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forfeit_is_over_and_reports_winner() {
        let status = Status::Forfeit {
            winner: Color::Red,
            reason: ForfeitReason::PerpetualCheck,
        };
        assert!(status.is_over());
        assert_eq!(status.winner(), Some(Color::Red));

        let status = Status::Forfeit {
            winner: Color::Black,
            reason: ForfeitReason::PerpetualCheck,
        };
        assert!(status.is_over());
        assert_eq!(status.winner(), Some(Color::Black));
    }

    #[test]
    fn draw_is_over_without_winner() {
        let status = Status::Draw {
            reason: DrawReason::ThreefoldRepetition,
        };
        assert!(status.is_over());
        assert_eq!(status.winner(), None);
    }
}
