//! 棋子种类与棋子。

use crate::Color;

/// 棋子种类，不区分红黑。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum PieceKind {
    King,
    Advisor,
    Elephant,
    Horse,
    Chariot,
    Cannon,
    Pawn,
}

impl PieceKind {
    /// 解析 FEN 字母：大写为红方，小写为黑方。
    ///
    /// 合法字母为 `K/A/B/N/R/C/P` 及其小写形式；其余字符返回 `None`。
    #[must_use]
    pub fn from_fen_char(c: char) -> Option<(Color, Self)> {
        let color = if c.is_ascii_uppercase() {
            Color::Red
        } else if c.is_ascii_lowercase() {
            Color::Black
        } else {
            return None;
        };
        let kind = match c.to_ascii_lowercase() {
            'k' => Self::King,
            'a' => Self::Advisor,
            'b' => Self::Elephant,
            'n' => Self::Horse,
            'r' => Self::Chariot,
            'c' => Self::Cannon,
            'p' => Self::Pawn,
            _ => return None,
        };
        Some((color, kind))
    }

    /// 返回该棋子在指定颜色下的 FEN 字母。
    #[must_use]
    pub fn fen_char(self, color: Color) -> char {
        let letter = match self {
            Self::King => 'k',
            Self::Advisor => 'a',
            Self::Elephant => 'b',
            Self::Horse => 'n',
            Self::Chariot => 'r',
            Self::Cannon => 'c',
            Self::Pawn => 'p',
        };
        match color {
            Color::Red => letter.to_ascii_uppercase(),
            Color::Black => letter,
        }
    }
}

/// 一枚棋子。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Piece {
    pub color: Color,
    pub kind: PieceKind,
}

impl Piece {
    /// 构造一枚棋子。
    #[must_use]
    pub const fn new(color: Color, kind: PieceKind) -> Self {
        Self { color, kind }
    }

    /// 返回该棋子的 FEN 字母。
    #[must_use]
    pub fn fen_char(self) -> char {
        self.kind.fen_char(self.color)
    }

    /// 返回用于终端显示的中文单字。
    #[must_use]
    pub const fn symbol(self) -> char {
        match self.color {
            Color::Red => match self.kind {
                PieceKind::King => '帅',
                PieceKind::Advisor => '仕',
                PieceKind::Elephant => '相',
                PieceKind::Horse => '马',
                PieceKind::Chariot => '车',
                PieceKind::Cannon => '炮',
                PieceKind::Pawn => '兵',
            },
            Color::Black => match self.kind {
                PieceKind::King => '将',
                PieceKind::Advisor => '士',
                PieceKind::Elephant => '象',
                PieceKind::Horse => '马',
                PieceKind::Chariot => '车',
                PieceKind::Cannon => '炮',
                PieceKind::Pawn => '卒',
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fen_char_mapping_is_symmetric() {
        let kinds = [
            PieceKind::King,
            PieceKind::Advisor,
            PieceKind::Elephant,
            PieceKind::Horse,
            PieceKind::Chariot,
            PieceKind::Cannon,
            PieceKind::Pawn,
        ];
        for kind in kinds {
            for color in [Color::Red, Color::Black] {
                let ch = kind.fen_char(color);
                assert_eq!(PieceKind::from_fen_char(ch), Some((color, kind)));
            }
        }
        assert_eq!(PieceKind::from_fen_char('x'), None);
        assert_eq!(PieceKind::from_fen_char('1'), None);
    }

    #[test]
    fn symbols_are_chinese_characters() {
        assert_eq!(Piece::new(Color::Red, PieceKind::King).symbol(), '帅');
        assert_eq!(Piece::new(Color::Black, PieceKind::King).symbol(), '将');
        assert_eq!(Piece::new(Color::Red, PieceKind::Advisor).symbol(), '仕');
        assert_eq!(Piece::new(Color::Black, PieceKind::Advisor).symbol(), '士');
        assert_eq!(Piece::new(Color::Red, PieceKind::Elephant).symbol(), '相');
        assert_eq!(Piece::new(Color::Black, PieceKind::Elephant).symbol(), '象');
        assert_eq!(Piece::new(Color::Red, PieceKind::Pawn).symbol(), '兵');
        assert_eq!(Piece::new(Color::Black, PieceKind::Pawn).symbol(), '卒');
        assert_eq!(Piece::new(Color::Red, PieceKind::Chariot).symbol(), '车');
    }
}
