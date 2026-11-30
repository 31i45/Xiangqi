//! 内置开局库：常见开局的前若干手，所有棋力档位共用。
//!
//! 开局库只提供「专业棋手普遍认可」的主流变化，避免低档位在开局阶段
//! 出现违背棋理的着法；匹配失败或进入中局后立即交还专业引擎。

use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::OnceLock;

use xq_core::{Move, Position};

/// 开局主线，使用坐标着法书写。
///
/// 每一条都必须从标准初始局面开始且全程合法，测试会逐条校验。
const LINES: &[&str] = &[
    // 中炮对屏风马
    "h2e2 h9g7 h0g2 i9h9 i0h0 h7i7 g3g4 g6g5",
    // 中炮对反宫马
    "h2e2 h9g7 h0g2 g9e7 i0h0 i9h9",
    // 顺炮直车对横车
    "h2e2 h7e7 h0g2 h9g7 i0h0 i9h9",
    // 仙人指路对卒底炮
    "c3c4 c6c5 h0g2 h9g7 i0h0 i9h9",
    // 飞相局
    "g0e2 h9g7 h0g2 i9h9",
    // 起马局
    "h0g2 h9g7 i0h0 i9h9",
    // 过宫炮
    "h2f2 h9g7 h0g2 i9h9",
];

/// 局面 FEN → 开局候选着法（按主线顺序，去重）。
fn table() -> &'static HashMap<String, Vec<Move>> {
    static TABLE: OnceLock<HashMap<String, Vec<Move>>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut table: HashMap<String, Vec<Move>> = HashMap::new();
        for line in LINES {
            let mut position = Position::startpos();
            for text in line.split_whitespace() {
                let Ok(mv) = text.parse::<Move>() else {
                    continue;
                };
                if !position.legal_moves().contains(&mv) {
                    break;
                }
                let candidates = table.entry(position.to_fen()).or_default();
                if !candidates.contains(&mv) {
                    candidates.push(mv);
                }
                let _ = position.make_move(mv);
            }
        }
        table
    })
}

/// 返回开局库中当前局面的着法。
///
/// `width` 控制从多少条主线中挑选：低档位只用最主流的一路，高档位可在
/// 同等专业的变化中轮换，避免每局开局完全一样。
#[must_use]
pub(crate) fn book_move(position: &Position, width: usize) -> Option<Move> {
    let fen = position.to_fen();
    let candidates = table().get(&fen)?;
    let width = width.clamp(1, candidates.len());
    if width == 1 {
        return candidates.first().copied();
    }
    let mut hasher = DefaultHasher::new();
    fen.hash(&mut hasher);
    Some(candidates[(hasher.finish() as usize) % width])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_book_line_is_legal_from_startpos() {
        for line in LINES {
            let mut position = Position::startpos();
            for text in line.split_whitespace() {
                let mv = text.parse::<Move>().expect("开局着法可解析");
                assert!(
                    position.legal_moves().contains(&mv),
                    "开局库着法 {text} 在 {} 不合法",
                    position.to_fen()
                );
                position.make_move(mv).expect("开局着法合法");
            }
        }
    }

    #[test]
    fn book_move_matches_known_opening() {
        let start = Position::startpos();
        assert_eq!(
            book_move(&start, 1).map(|mv| mv.to_string()),
            Some("h2e2".to_string())
        );

        let mut after = Position::startpos();
        after
            .make_move("h2e2".parse().expect("可解析"))
            .expect("合法");
        assert_eq!(
            book_move(&after, 1).map(|mv| mv.to_string()),
            Some("h9g7".to_string())
        );
        // 高档位允许在同等的专业应手间轮换，但结果必须仍来自开局库。
        let chosen = book_move(&after, 2).expect("高档位仍在库中");
        assert!(
            ["h9g7", "h7e7"].contains(&chosen.to_string().as_str()),
            "开局库应只给出专业应手：{chosen}"
        );
    }

    #[test]
    fn middlegame_position_is_not_in_book() {
        let position =
            xq_core::parse_xiangqi_fen("4k4/9/9/9/9/9/9/9/9/4K4 w - - 0 1").expect("FEN 合法");
        assert_eq!(book_move(&position, 1), None);
    }
}
