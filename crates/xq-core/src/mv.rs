//! 走法及其文本坐标记谱。

use std::fmt;
use std::str::FromStr;

use crate::square::{Square, SquareError};

/// 一步走法：起点与终点。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Move {
    /// 起点。
    pub from: Square,
    /// 终点。
    pub to: Square,
}

impl Move {
    /// 构造一步走法。
    #[must_use]
    pub const fn new(from: Square, to: Square) -> Self {
        Self { from, to }
    }
}

impl fmt::Display for Move {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}{}", self.from, self.to)
    }
}

impl FromStr for Move {
    type Err = MoveParseError;

    /// 解析形如 `e0e1` 的 4 字符坐标记谱。
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        if text.len() != 4 || !text.is_ascii() {
            return Err(MoveParseError::InvalidFormat);
        }
        let from = text[..2]
            .parse::<Square>()
            .map_err(MoveParseError::InvalidSquare)?;
        let to = text[2..]
            .parse::<Square>()
            .map_err(MoveParseError::InvalidSquare)?;
        Ok(Self { from, to })
    }
}

/// 走法文本解析错误。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MoveParseError {
    /// 文本不是 4 个 ASCII 字符。
    InvalidFormat,
    /// 文本中的坐标非法。
    InvalidSquare(SquareError),
}

impl fmt::Display for MoveParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidFormat => write!(f, "走法必须为 4 个字符（例如 e0e1）"),
            Self::InvalidSquare(err) => write!(f, "走法包含非法坐标：{err}"),
        }
    }
}

impl std::error::Error for MoveParseError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::InvalidSquare(err) => Some(err),
            Self::InvalidFormat => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn square(text: &str) -> Square {
        text.parse().expect("合法坐标")
    }

    #[test]
    fn display_and_parse_roundtrip() {
        for from_index in 0..90 {
            for to_index in 0..90 {
                let from = Square::from_index(from_index).expect("下标合法");
                let to = Square::from_index(to_index).expect("下标合法");
                let mv = Move::new(from, to);
                let text = mv.to_string();
                assert_eq!(text.len(), 4);
                assert_eq!(text.parse::<Move>().expect("可往返解析"), mv);
            }
        }
        assert_eq!(Move::new(square("e0"), square("e1")).to_string(), "e0e1");
    }

    #[test]
    fn rejects_malformed_text() {
        assert_eq!("e0e1e2".parse::<Move>(), Err(MoveParseError::InvalidFormat));
        assert_eq!("e0e".parse::<Move>(), Err(MoveParseError::InvalidFormat));
        assert_eq!("".parse::<Move>(), Err(MoveParseError::InvalidFormat));
        assert_eq!(
            "j0e1".parse::<Move>(),
            Err(MoveParseError::InvalidSquare(SquareError::InvalidFile('j')))
        );
        assert_eq!(
            "a:e1".parse::<Move>(),
            Err(MoveParseError::InvalidSquare(SquareError::InvalidRank(':')))
        );
    }

    #[test]
    fn errors_implement_std_error() {
        fn assert_error<E: std::error::Error + std::fmt::Display>() {}
        assert_error::<MoveParseError>();

        let err = "e0e".parse::<Move>().expect_err("格式错误");
        assert!(err.to_string().contains("4 个字符"));
    }
}
