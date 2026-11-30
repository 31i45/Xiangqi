//! 中国象棋核心数据模型：颜色、棋子、坐标、棋盘、FEN 与规则引擎。
//!
//! 本 crate 不依赖任何第三方库，也不依赖任何界面层。

#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

mod adjudication;
mod board;
mod color;
mod fen;
mod movegen;
mod mv;
mod piece;
mod position;
mod square;

pub use adjudication::{ChaseTarget, MoveAnalysis, MoveNature, analyze_move};
pub use board::{Board, EMPTY_FEN, START_FEN};
pub use color::Color;
pub use fen::{FenError, parse_xiangqi_fen, to_xiangqi_fen};
pub use movegen::{find_king, is_attacked, is_in_check, legal_moves, pseudo_legal_moves};
pub use mv::{Move, MoveParseError};
pub use piece::{Piece, PieceKind};
pub use position::{DrawReason, ForfeitReason, MoveError, Position, Status};
pub use square::{Square, SquareError};
