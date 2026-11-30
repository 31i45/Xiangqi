//! 伪合法走子生成、攻击判定与合法走子过滤。

use crate::board::Board;
use crate::color::Color;
use crate::mv::Move;
use crate::piece::{Piece, PieceKind};
use crate::square::Square;

/// 正交方向：上、右、下、左。
const ORTHOGONAL: [(i8, i8); 4] = [(0, 1), (1, 0), (0, -1), (-1, 0)];
/// 斜线方向。
const DIAGONAL: [(i8, i8); 4] = [(1, 1), (1, -1), (-1, -1), (-1, 1)];
/// 马的八个走法。
const HORSE_STEPS: [(i8, i8); 8] = [
    (1, 2),
    (2, 1),
    (2, -1),
    (1, -2),
    (-1, -2),
    (-2, -1),
    (-2, 1),
    (-1, 2),
];

/// 生成指定一方的伪合法走法（不检查走后是否自将）。
#[must_use]
pub fn pseudo_legal_moves(board: &Board, side: Color) -> Vec<Move> {
    let mut moves = Vec::new();
    for index in 0..90 {
        let Some(from) = Square::from_index(index) else {
            continue;
        };
        let Some(piece) = board.get(from) else {
            continue;
        };
        if piece.color != side {
            continue;
        }
        piece_targets(board, from, piece, &mut |to| {
            moves.push(Move::new(from, to))
        });
    }
    moves
}

/// 查找指定一方的将/帅。
#[must_use]
pub fn find_king(board: &Board, side: Color) -> Option<Square> {
    for index in 0..90 {
        let Some(square) = Square::from_index(index) else {
            continue;
        };
        if board.get(square) == Some(Piece::new(side, PieceKind::King)) {
            return Some(square);
        }
    }
    None
}

/// 判断 `target` 是否被 `by` 一方攻击。
///
/// 「飞将」也算攻击：双方将帅同列且中间无子时，帅可沿列攻击对方将。
#[must_use]
pub fn is_attacked(board: &Board, target: Square, by: Color) -> bool {
    if let Some(king) = find_king(board, by) {
        let target_holds_enemy_king =
            board.get(target) == Some(Piece::new(by.opposite(), PieceKind::King));
        if king != target
            && target_holds_enemy_king
            && king.file == target.file
            && file_between_is_empty(board, king, target)
        {
            return true;
        }
    }

    for index in 0..90 {
        let Some(from) = Square::from_index(index) else {
            continue;
        };
        let Some(piece) = board.get(from) else {
            continue;
        };
        if piece.color != by {
            continue;
        }
        let mut attacked = false;
        piece_targets(board, from, piece, &mut |to| attacked |= to == target);
        if attacked {
            return true;
        }
    }
    false
}

/// 判断指定一方是否被将军。
#[must_use]
pub fn is_in_check(board: &Board, side: Color) -> bool {
    find_king(board, side).is_some_and(|king| is_attacked(board, king, side.opposite()))
}

/// 生成指定一方的合法走法（过滤掉走后自将的走法）。
#[must_use]
pub fn legal_moves(board: &Board, side: Color) -> Vec<Move> {
    let mut legal = Vec::new();
    for mv in pseudo_legal_moves(board, side) {
        let mut next = *board;
        let Some(piece) = next.get(mv.from) else {
            continue;
        };
        next.set(mv.to, Some(piece));
        next.set(mv.from, None);
        if !is_in_check(&next, side) {
            legal.push(mv);
        }
    }
    legal
}

/// 枚举单枚棋子的可落子目标（空格或敌方棋子），不检查自将。
fn piece_targets(board: &Board, from: Square, piece: Piece, out: &mut impl FnMut(Square)) {
    let color = piece.color;
    match piece.kind {
        PieceKind::King => {
            for (df, dr) in ORTHOGONAL {
                if let Some(to) = offset(from, df, dr)
                    && in_palace(color, to)
                    && !is_own(board, to, color)
                {
                    out(to);
                }
            }
        }
        PieceKind::Advisor => {
            for (df, dr) in DIAGONAL {
                if let Some(to) = offset(from, df, dr)
                    && in_palace(color, to)
                    && !is_own(board, to, color)
                {
                    out(to);
                }
            }
        }
        PieceKind::Elephant => {
            for (df, dr) in DIAGONAL {
                let Some(to) = offset(from, df * 2, dr * 2) else {
                    continue;
                };
                let Some(eye) = offset(from, df, dr) else {
                    continue;
                };
                if !on_own_side(color, to) {
                    continue;
                }
                if board.get(eye).is_some() || is_own(board, to, color) {
                    continue;
                }
                out(to);
            }
        }
        PieceKind::Horse => {
            for (df, dr) in HORSE_STEPS {
                let Some(to) = offset(from, df, dr) else {
                    continue;
                };
                let Some(leg) = offset(from, df / 2, dr / 2) else {
                    continue;
                };
                if board.get(leg).is_none() && !is_own(board, to, color) {
                    out(to);
                }
            }
        }
        PieceKind::Chariot => {
            for (df, dr) in ORTHOGONAL {
                let mut current = from;
                while let Some(to) = offset(current, df, dr) {
                    match board.get(to) {
                        None => out(to),
                        Some(target) => {
                            if target.color != color {
                                out(to);
                            }
                            break;
                        }
                    }
                    current = to;
                }
            }
        }
        PieceKind::Cannon => {
            for (df, dr) in ORTHOGONAL {
                let mut current = from;
                let mut screened = false;
                while let Some(to) = offset(current, df, dr) {
                    current = to;
                    match board.get(to) {
                        None => {
                            if !screened {
                                out(to);
                            }
                        }
                        Some(target) => {
                            if screened {
                                if target.color != color {
                                    out(to);
                                }
                                break;
                            }
                            screened = true;
                        }
                    }
                }
            }
        }
        PieceKind::Pawn => {
            let forward = match color {
                Color::Red => 1,
                Color::Black => -1,
            };
            if let Some(to) = offset(from, 0, forward)
                && !is_own(board, to, color)
            {
                out(to);
            }
            if crossed_river(color, from) {
                for df in [-1, 1] {
                    if let Some(to) = offset(from, df, 0)
                        && !is_own(board, to, color)
                    {
                        out(to);
                    }
                }
            }
        }
    }
}

/// 按偏移量得到新坐标；越界返回 `None`。
fn offset(from: Square, df: i8, dr: i8) -> Option<Square> {
    let file = i16::from(from.file) + i16::from(df);
    let rank = i16::from(from.rank) + i16::from(dr);
    if (0..9).contains(&file) && (0..10).contains(&rank) {
        Some(Square {
            file: file as u8,
            rank: rank as u8,
        })
    } else {
        None
    }
}

fn is_own(board: &Board, square: Square, color: Color) -> bool {
    board.get(square).is_some_and(|piece| piece.color == color)
}

fn in_palace(color: Color, square: Square) -> bool {
    let rank_ok = match color {
        Color::Red => square.rank <= 2,
        Color::Black => square.rank >= 7,
    };
    (3..=5).contains(&square.file) && rank_ok
}

fn on_own_side(color: Color, square: Square) -> bool {
    match color {
        Color::Red => square.rank <= 4,
        Color::Black => square.rank >= 5,
    }
}

fn crossed_river(color: Color, square: Square) -> bool {
    match color {
        Color::Red => square.rank >= 5,
        Color::Black => square.rank <= 4,
    }
}

fn file_between_is_empty(board: &Board, a: Square, b: Square) -> bool {
    let (low, high) = if a.rank < b.rank {
        (a.rank, b.rank)
    } else {
        (b.rank, a.rank)
    };
    ((low + 1)..high).all(|rank| board.get(Square { file: a.file, rank }).is_none())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn board(fen: &str) -> Board {
        *crate::parse_xiangqi_fen(fen)
            .expect("测试 FEN 应合法")
            .board()
    }

    fn legal_texts(board: &Board, side: Color) -> Vec<String> {
        legal_moves(board, side)
            .iter()
            .map(ToString::to_string)
            .collect()
    }

    #[test]
    fn finds_both_kings_in_start_position() {
        let board = Board::startpos();
        assert_eq!(
            find_king(&board, Color::Red).map(|s| s.to_string()),
            Some("e0".into())
        );
        assert_eq!(
            find_king(&board, Color::Black).map(|s| s.to_string()),
            Some("e9".into())
        );
    }

    #[test]
    fn missing_king_is_not_in_check() {
        let board = Board::empty();
        assert!(!is_in_check(&board, Color::Red));
        assert!(pseudo_legal_moves(&board, Color::Red).is_empty());
        assert!(legal_moves(&board, Color::Red).is_empty());
    }

    #[test]
    fn pinned_piece_cannot_expose_king_to_rook() {
        let board = board("4r4/9/9/9/4R4/9/9/9/9/4K4 w - - 0 1");
        assert!(!is_in_check(&board, Color::Red), "红车挡住黑车，帅不应被将");
        let legal = legal_texts(&board, Color::Red);
        assert!(
            !legal.contains(&"e5a5".to_string()),
            "红车离线会暴露帅，应被过滤：{legal:?}"
        );
        assert!(
            legal.contains(&"e5e6".to_string()),
            "沿封锁线移动仍挡住黑车，应合法：{legal:?}"
        );
    }

    #[test]
    fn moving_last_blocker_exposes_king_to_flying_general() {
        let board = board("4k4/9/9/9/4R4/9/9/9/9/4K4 w - - 0 1");
        assert!(!is_in_check(&board, Color::Red), "两将之间仍有红车遮挡");
        let legal = legal_texts(&board, Color::Red);
        assert!(
            !legal.contains(&"e5a5".to_string()),
            "移开唯一遮挡后两将照面，应判非法：{legal:?}"
        );
        assert!(
            legal.contains(&"e5e6".to_string()),
            "继续遮挡两将应合法：{legal:?}"
        );
    }

    #[test]
    fn king_cannot_move_into_attacked_square() {
        let board = board("k2r5/9/9/9/9/9/9/9/9/4K4 w - - 0 1");
        let legal = legal_texts(&board, Color::Red);
        assert!(
            !legal.contains(&"e0d0".to_string()),
            "d0 受黑车攻击，帅不得走入：{legal:?}"
        );
        assert!(
            legal.contains(&"e0f0".to_string()),
            "f0 未被攻击，应可走：{legal:?}"
        );
    }
}
