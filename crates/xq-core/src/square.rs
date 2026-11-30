//! 棋盘坐标。

use std::fmt;
use std::str::FromStr;

/// 棋盘坐标：列为 `file`（0..=8，对应 a~i），行为 `rank`（0..=9，0 为红方底线）。
///
/// 内部索引为 `rank * 9 + file`。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Square {
    pub file: u8,
    pub rank: u8,
}

impl Square {
    /// 创建坐标；`file` 超出 0..=8 或 `rank` 超出 0..=9 时返回错误。
    pub const fn new(file: u8, rank: u8) -> Result<Self, SquareError> {
        if file < 9 && rank < 10 {
            Ok(Self { file, rank })
        } else {
            Err(SquareError::OutOfBounds { file, rank })
        }
    }

    /// 返回内部数组下标（0..90）。
    #[must_use]
    pub const fn index(self) -> usize {
        self.rank as usize * 9 + self.file as usize
    }

    /// 由内部数组下标还原坐标；越界返回 `None`。
    #[must_use]
    pub const fn from_index(index: usize) -> Option<Self> {
        if index < 90 {
            Some(Self {
                file: (index % 9) as u8,
                rank: (index / 9) as u8,
            })
        } else {
            None
        }
    }
}

impl fmt::Display for Square {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}{}",
            char::from(b'a' + self.file),
            char::from(b'0' + self.rank)
        )
    }
}

impl FromStr for Square {
    type Err = SquareError;

    /// 解析形如 `a0`~`i9` 的文本坐标。
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let mut chars = text.chars();
        let file = chars.next().ok_or(SquareError::InvalidLength)?;
        let rank = chars.next().ok_or(SquareError::InvalidLength)?;
        if chars.next().is_some() {
            return Err(SquareError::InvalidLength);
        }
        if !('a'..='i').contains(&file) {
            return Err(SquareError::InvalidFile(file));
        }
        if !rank.is_ascii_digit() {
            return Err(SquareError::InvalidRank(rank));
        }
        Square::new(file as u8 - b'a', rank as u8 - b'0')
    }
}

/// 坐标解析错误。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SquareError {
    /// 文本长度不是 2 个字符。
    InvalidLength,
    /// 列字符不在 a~i。
    InvalidFile(char),
    /// 行字符不在 0~9。
    InvalidRank(char),
    /// 数值越界。
    OutOfBounds { file: u8, rank: u8 },
}

impl fmt::Display for SquareError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidLength => write!(f, "坐标必须恰好为 2 个字符（例如 a0）"),
            Self::InvalidFile(c) => write!(f, "非法列字符 `{c}`，应为 a~i"),
            Self::InvalidRank(c) => write!(f, "非法行字符 `{c}`，应为 0~9"),
            Self::OutOfBounds { file, rank } => {
                write!(f, "坐标越界：file={file}（0~8），rank={rank}（0~9）")
            }
        }
    }
}

impl std::error::Error for SquareError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_display_roundtrip() {
        for rank in 0..10u8 {
            for file in 0..9u8 {
                let square = Square::new(file, rank).expect("坐标在范围内");
                let text = square.to_string();
                assert_eq!(text.parse::<Square>().expect("可往返解析"), square);
            }
        }
        assert_eq!("a0".parse::<Square>().expect("合法坐标").index(), 0);
        assert_eq!("i9".parse::<Square>().expect("合法坐标").index(), 89);
    }

    #[test]
    fn index_and_from_index_are_inverse() {
        for index in 0..90 {
            let square = Square::from_index(index).expect("下标在范围内");
            assert_eq!(square.index(), index);
        }
        assert_eq!(Square::from_index(90), None);
    }

    #[test]
    fn rejects_invalid_coordinates_without_panicking() {
        assert_eq!(
            Square::new(9, 0),
            Err(SquareError::OutOfBounds { file: 9, rank: 0 })
        );
        assert_eq!(
            Square::new(0, 10),
            Err(SquareError::OutOfBounds { file: 0, rank: 10 })
        );
        assert_eq!("j0".parse::<Square>(), Err(SquareError::InvalidFile('j')));
        assert_eq!("a:".parse::<Square>(), Err(SquareError::InvalidRank(':')));
        assert_eq!("a10".parse::<Square>(), Err(SquareError::InvalidLength));
        assert_eq!("".parse::<Square>(), Err(SquareError::InvalidLength));
        assert_eq!("a".parse::<Square>(), Err(SquareError::InvalidLength));
    }
}
