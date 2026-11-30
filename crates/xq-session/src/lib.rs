//! 对局会话层：棋谱、复盘与残局题。

#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

mod error;
pub mod notation;
mod puzzle;
mod record;
mod session;

pub use error::SessionError;
pub use puzzle::{Puzzle, PuzzleOutcome, PuzzleProgress, PuzzleSession, bundled_puzzles};
pub use record::{GameMetadata, GameRecord};
pub use session::GameSession;
