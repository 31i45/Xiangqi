//! 标准中国象棋 FEN 的解析与序列化。

use std::fmt;

use crate::board::Board;
use crate::color::Color;
use crate::position::Position;

/// FEN 解析错误。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum FenError {
    /// 输入为空，缺少棋盘段。
    MissingBoard,
    /// 棋盘段的行数不是 10。
    RowCount {
        /// 实际行数。
        found: usize,
    },
    /// 某一行的宽度不是 9。
    RowWidth {
        /// 行号，自 FEN 顶部起从 1 开始。
        row: usize,
        /// 实际累计宽度。
        width: usize,
    },
    /// 某一行出现非法字符。
    InvalidChar {
        /// 行号，自 FEN 顶部起从 1 开始。
        row: usize,
        /// 非法字符。
        ch: char,
    },
    /// 走子方字段非法。
    InvalidSide {
        /// 实际读到的字符。
        ch: char,
    },
    /// 半回合或回合计数字段非法。
    InvalidCounter {
        /// 实际读到的文本。
        value: String,
    },
}

impl fmt::Display for FenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingBoard => write!(f, "FEN 缺少棋盘段"),
            Self::RowCount { found } => {
                write!(f, "FEN 棋盘段必须为 10 行，实际为 {found} 行")
            }
            Self::RowWidth { row, width } => {
                write!(f, "FEN 棋盘段第 {row} 行宽度为 {width}，应恰好为 9")
            }
            Self::InvalidChar { row, ch } => {
                write!(f, "FEN 棋盘段第 {row} 行出现非法字符 `{ch}`")
            }
            Self::InvalidSide { ch } => {
                write!(f, "FEN 走子方 `{ch}` 非法，应为 w（红）或 b（黑）")
            }
            Self::InvalidCounter { value } => {
                write!(f, "FEN 计数器 `{value}` 非法，应为非负整数")
            }
        }
    }
}

impl std::error::Error for FenError {}

/// 解析完整 FEN。
///
/// 仅提供棋盘段时按 `w - - 0 1` 补全；缺少计数器时半回合/回合数分别默认为 0 与 1。
pub fn parse_xiangqi_fen(fen: &str) -> Result<Position, FenError> {
    let mut fields = fen.split_whitespace();
    let board_field = fields.next().ok_or(FenError::MissingBoard)?;
    let board = Board::from_fen(board_field)?;

    let side_to_move = match fields.next() {
        None => Color::Red,
        Some(token) => parse_side(token)?,
    };

    let mut counters = Vec::new();
    for token in fields {
        if token == "-" {
            continue;
        }
        counters.push(token);
    }
    if counters.len() > 2 {
        return Err(FenError::InvalidCounter {
            value: counters[2].to_string(),
        });
    }
    let halfmove_clock = match counters.first() {
        Some(value) => parse_counter(value)?,
        None => 0,
    };
    let fullmove_number = match counters.get(1) {
        Some(value) => parse_counter(value)?,
        None => 1,
    };

    Ok(Position::with_counters(
        board,
        side_to_move,
        halfmove_clock,
        fullmove_number,
    ))
}

/// [`Position::to_fen`] 的函数式封装。
#[must_use]
pub fn to_xiangqi_fen(position: &Position) -> String {
    position.to_fen()
}

fn parse_side(token: &str) -> Result<Color, FenError> {
    match token {
        "w" | "W" => Ok(Color::Red),
        "b" | "B" => Ok(Color::Black),
        _ => Err(FenError::InvalidSide {
            ch: token.chars().next().unwrap_or('?'),
        }),
    }
}

fn parse_counter(value: &str) -> Result<u32, FenError> {
    value.parse::<u32>().map_err(|_| FenError::InvalidCounter {
        value: value.to_string(),
    })
}
