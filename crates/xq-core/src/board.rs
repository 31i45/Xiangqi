//! 10×9 棋盘及其 FEN 读写。

use crate::fen::FenError;
use crate::piece::{Piece, PieceKind};
use crate::square::Square;

/// 标准开局 FEN。
pub const START_FEN: &str = "rnbakabnr/9/1c5c1/p1p1p1p1p/9/9/P1P1P1P1P/1C5C1/9/RNBAKABNR w - - 0 1";

/// 空棋盘 FEN。
pub const EMPTY_FEN: &str = "9/9/9/9/9/9/9/9/9/9 w - - 0 1";

/// 棋盘：`rank * 9 + file` 索引的定长数组，零动态分配、可 `Copy`。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Board {
    squares: [Option<Piece>; 90],
}

impl Board {
    /// 空棋盘。
    #[must_use]
    pub const fn empty() -> Self {
        Self {
            squares: [None; 90],
        }
    }

    /// 标准开局局面。
    ///
    /// # Panics
    ///
    /// 仅当编译期常量 `START_FEN` 被改成非法字符串时 panic；该常量由单元测试
    /// 与 golden 棋谱共同守护，属于不可达不变量。
    #[must_use]
    #[allow(clippy::expect_used)]
    pub fn startpos() -> Self {
        Self::from_fen(START_FEN).expect("START_FEN 必须是合法 FEN")
    }

    /// 读取坐标上的棋子。
    #[must_use]
    pub fn get(&self, square: Square) -> Option<Piece> {
        self.squares[square.index()]
    }

    /// 读取坐标上的棋子，与 [`Board::get`] 等价。
    #[must_use]
    pub fn piece_at(&self, square: Square) -> Option<Piece> {
        self.get(square)
    }

    /// 写入坐标上的棋子；`None` 表示清空。
    pub fn set(&mut self, square: Square, piece: Option<Piece>) {
        self.squares[square.index()] = piece;
    }

    /// 遍历棋盘上全部棋子及其坐标。
    pub fn pieces(&self) -> impl Iterator<Item = (Square, Piece)> + '_ {
        self.squares.iter().enumerate().filter_map(|(index, slot)| {
            let square = Square::from_index(index)?;
            let piece = (*slot)?;
            Some((square, piece))
        })
    }

    /// 解析 FEN 的棋盘段。允许传入完整 FEN，此时其余字段被忽略。
    ///
    /// FEN 第一行对应 rank 9，最后一行为 rank 0。
    pub fn from_fen(fen: &str) -> Result<Self, FenError> {
        let field = fen
            .split_whitespace()
            .next()
            .ok_or(FenError::MissingBoard)?;
        parse_board_field(field)
    }

    /// 序列化为 FEN 的棋盘段（不含走子方等字段）。
    #[must_use]
    pub fn to_fen(&self) -> String {
        let mut out = String::with_capacity(90);
        for rank in (0..10usize).rev() {
            if rank != 9 {
                out.push('/');
            }
            let mut empty = 0u8;
            for file in 0..9usize {
                match self.squares[rank * 9 + file] {
                    None => empty += 1,
                    Some(piece) => {
                        if empty > 0 {
                            out.push(char::from(b'0' + empty));
                            empty = 0;
                        }
                        out.push(piece.fen_char());
                    }
                }
            }
            if empty > 0 {
                out.push(char::from(b'0' + empty));
            }
        }
        out
    }
}

fn parse_board_field(field: &str) -> Result<Board, FenError> {
    let rows: Vec<&str> = field.split('/').collect();
    if rows.len() != 10 {
        return Err(FenError::RowCount { found: rows.len() });
    }

    let mut board = Board::empty();
    for (row_index, row) in rows.iter().enumerate() {
        let rank = 9 - row_index;
        let mut file = 0usize;
        for ch in row.chars() {
            if let Some(empty) = ch.to_digit(10) {
                let empty = empty as usize;
                if empty == 0 {
                    return Err(FenError::InvalidChar {
                        row: row_index + 1,
                        ch,
                    });
                }
                file += empty;
                if file > 9 {
                    return Err(FenError::RowWidth {
                        row: row_index + 1,
                        width: file,
                    });
                }
            } else {
                let (color, kind) = PieceKind::from_fen_char(ch).ok_or(FenError::InvalidChar {
                    row: row_index + 1,
                    ch,
                })?;
                if file >= 9 {
                    return Err(FenError::RowWidth {
                        row: row_index + 1,
                        width: file + 1,
                    });
                }
                board.squares[rank * 9 + file] = Some(Piece::new(color, kind));
                file += 1;
            }
        }
        if file != 9 {
            return Err(FenError::RowWidth {
                row: row_index + 1,
                width: file,
            });
        }
    }
    Ok(board)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Color;
    use crate::fen::{parse_xiangqi_fen, to_xiangqi_fen};
    use crate::square::SquareError;

    fn square(text: &str) -> Square {
        text.parse().expect("合法坐标")
    }

    #[test]
    fn startpos_fen_roundtrip() {
        let position = parse_xiangqi_fen(START_FEN).expect("开局 FEN 合法");
        assert_eq!(position.to_fen(), START_FEN);
        assert_eq!(to_xiangqi_fen(&position), START_FEN);
        assert_eq!(*position.board(), Board::startpos());
        assert_eq!(
            position.board().to_fen(),
            "rnbakabnr/9/1c5c1/p1p1p1p1p/9/9/P1P1P1P1P/1C5C1/9/RNBAKABNR"
        );
    }

    #[test]
    fn empty_board_roundtrip() {
        let position = parse_xiangqi_fen(EMPTY_FEN).expect("空棋盘 FEN 合法");
        assert_eq!(position.to_fen(), EMPTY_FEN);
        assert_eq!(*position.board(), Board::empty());
        assert_eq!(Board::empty().to_fen(), "9/9/9/9/9/9/9/9/9/9");
    }

    #[test]
    fn board_from_fen_accepts_full_fen() {
        assert_eq!(Board::from_fen(START_FEN).expect("合法"), Board::startpos());
    }

    #[test]
    fn startpos_pieces_are_in_expected_squares() {
        let board = Board::startpos();
        let red = |kind| Some(Piece::new(Color::Red, kind));
        let black = |kind| Some(Piece::new(Color::Black, kind));

        assert_eq!(board.piece_at(square("a0")), red(PieceKind::Chariot));
        assert_eq!(board.piece_at(square("e0")), red(PieceKind::King));
        assert_eq!(board.piece_at(square("b0")), red(PieceKind::Horse));
        assert_eq!(board.piece_at(square("d0")), red(PieceKind::Advisor));
        assert_eq!(board.piece_at(square("c0")), red(PieceKind::Elephant));
        assert_eq!(board.piece_at(square("b2")), red(PieceKind::Cannon));
        assert_eq!(board.piece_at(square("a3")), red(PieceKind::Pawn));

        assert_eq!(board.piece_at(square("e9")), black(PieceKind::King));
        assert_eq!(board.piece_at(square("a9")), black(PieceKind::Chariot));
        assert_eq!(board.piece_at(square("h7")), black(PieceKind::Cannon));
        assert_eq!(board.piece_at(square("i6")), black(PieceKind::Pawn));
        assert_eq!(board.piece_at(square("e5")), None);

        assert_eq!(board.get(square("e0")).expect("有棋子").symbol(), '帅');
        assert_eq!(board.get(square("e9")).expect("有棋子").symbol(), '将');
    }

    #[test]
    fn set_and_get() {
        let mut board = Board::empty();
        let piece = Piece::new(Color::Red, PieceKind::Cannon);
        board.set(square("d4"), Some(piece));
        assert_eq!(board.get(square("d4")), Some(piece));
        assert_eq!(board.to_fen(), "9/9/9/9/9/3C5/9/9/9/9");
        board.set(square("d4"), None);
        assert_eq!(board.get(square("d4")), None);
    }

    #[test]
    fn invalid_row_count_is_rejected() {
        assert_eq!(
            Board::from_fen("9/9/9/9/9/9/9/9/9"),
            Err(FenError::RowCount { found: 9 })
        );
        assert_eq!(
            Board::from_fen("9/9/9/9/9/9/9/9/9/9/9"),
            Err(FenError::RowCount { found: 11 })
        );
        assert_eq!(Board::from_fen(""), Err(FenError::MissingBoard));
        assert_eq!(parse_xiangqi_fen("   "), Err(FenError::MissingBoard));
    }

    #[test]
    fn invalid_row_width_is_rejected() {
        assert_eq!(
            Board::from_fen("8/9/9/9/9/9/9/9/9/9"),
            Err(FenError::RowWidth { row: 1, width: 8 })
        );
        assert_eq!(
            Board::from_fen("99/9/9/9/9/9/9/9/9/9"),
            Err(FenError::RowWidth { row: 1, width: 18 })
        );
        assert_eq!(
            Board::from_fen("9R/9/9/9/9/9/9/9/9/9"),
            Err(FenError::RowWidth { row: 1, width: 10 })
        );
        assert_eq!(
            Board::from_fen("9/9/9/9/9/9/9/9/9/"),
            Err(FenError::RowWidth { row: 10, width: 0 })
        );
    }

    #[test]
    fn invalid_characters_are_rejected() {
        assert_eq!(
            Board::from_fen("x9/9/9/9/9/9/9/9/9/9"),
            Err(FenError::InvalidChar { row: 1, ch: 'x' })
        );
        assert_eq!(
            Board::from_fen("9/9/9/9/9/9/9/9/9/0"),
            Err(FenError::InvalidChar { row: 10, ch: '0' })
        );
    }

    #[test]
    fn errors_are_descriptive_and_implement_std_error() {
        fn assert_error<E: std::error::Error + std::fmt::Display>() {}
        assert_error::<FenError>();
        assert_error::<SquareError>();

        let err = Board::from_fen("8/9/9/9/9/9/9/9/9/9").expect_err("宽度不足");
        assert!(err.to_string().contains("第 1 行"));
        assert!(err.to_string().contains('8'));
    }
}
