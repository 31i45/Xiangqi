//! 界面文案：模式、状态、颜色与连接状态的中文描述。

use xq_core::{Color, DrawReason, ForfeitReason, Piece, PieceKind, Position, Status};
use xq_play::{OnlineRole, PeerStatus, StrengthLevel};

/// 联机状态的中文描述。
pub(crate) fn peer_text(peer: &PeerStatus, role: Option<OnlineRole>) -> String {
    match peer {
        PeerStatus::Idle => "未连接".to_string(),
        PeerStatus::Matching => "正在匹配…".to_string(),
        PeerStatus::Waiting => match role {
            Some(OnlineRole::Host) => "等待对手连接…".to_string(),
            Some(OnlineRole::Client) => "正在与房主握手…".to_string(),
            None => "等待匹配…".to_string(),
        },
        PeerStatus::Connected => "已连接".to_string(),
        PeerStatus::Reconnecting => "正在重连…".to_string(),
        PeerStatus::Disconnected(reason) => format!("已断开（{reason}）"),
    }
}

/// 对局状态对应的提示文本；进行中不提示。
pub(crate) fn online_status_message(status: Status) -> Option<String> {
    match status {
        Status::Ongoing => None,
        Status::Check => Some("将军！".to_string()),
        other => Some(format!("对局结束：{}", status_text(other))),
    }
}

/// 对局状态的中文描述。
pub(crate) fn status_text(status: Status) -> String {
    match status {
        Status::Ongoing => "进行中".to_string(),
        Status::Check => "将军！".to_string(),
        Status::Checkmate { winner } => format!("将死 · {}胜", color_name(winner)),
        Status::Stalemate { winner } => format!("困毙 · {}胜", color_name(winner)),
        Status::Draw { reason } => match reason {
            DrawReason::InsufficientMaterial => "和棋 · 子力不足".to_string(),
            DrawReason::SixtyMoveRule => "和棋 · 60 回合无吃子".to_string(),
            DrawReason::ThreefoldRepetition => "和棋 · 三次重复局面".to_string(),
            DrawReason::MutualProhibitedMoves => "和棋 · 双方禁止着法".to_string(),
            DrawReason::Agreement => "和棋 · 双方协议".to_string(),
        },
        // 先写胜方再写负方原因，避免与「对局结束：」叠加出连续冒号。
        Status::Forfeit { winner, reason } => {
            let winner_name = color_name(winner);
            let loser_name = color_name(winner.opposite());
            match reason {
                ForfeitReason::PerpetualCheck => format!("{winner_name}胜 · {loser_name}长将判负"),
                ForfeitReason::PerpetualChase => format!("{winner_name}胜 · {loser_name}长捉判负"),
                ForfeitReason::PerpetualCheckAndChase => {
                    format!("{winner_name}胜 · {loser_name}一将一捉判负")
                }
                ForfeitReason::PerpetualMateThreat => {
                    format!("{winner_name}胜 · {loser_name}长杀判负")
                }
                ForfeitReason::PerpetualCheckAndMateThreat => {
                    format!("{winner_name}胜 · {loser_name}一将一杀判负")
                }
                ForfeitReason::PerpetualMateThreatAndChase => {
                    format!("{winner_name}胜 · {loser_name}一杀一捉判负")
                }
                ForfeitReason::Resignation => format!("{winner_name}胜 · {loser_name}认输"),
                ForfeitReason::Timeout => format!("{winner_name}胜 · {loser_name}超时判负"),
            }
        }
    }
}

/// 颜色对应的中文名称。
pub(crate) fn color_name(color: Color) -> &'static str {
    match color {
        Color::Red => "红方",
        Color::Black => "黑方",
    }
}

/// 棋子的可朗读名称，例如「红车」「黑将」。
pub(crate) fn piece_text(piece: Piece) -> String {
    let prefix = if piece.color == Color::Red {
        "红"
    } else {
        "黑"
    };
    format!("{prefix}{}", piece.symbol())
}

/// 子力清单的固定顺序：将/帅、车、马、炮、相/象、仕/士、兵/卒。
const MATERIAL_ORDER: [PieceKind; 7] = [
    PieceKind::King,
    PieceKind::Chariot,
    PieceKind::Horse,
    PieceKind::Cannon,
    PieceKind::Elephant,
    PieceKind::Advisor,
    PieceKind::Pawn,
];

/// 单方剩余子力的可朗读清单，例如「红方：帅1、车2、马2、炮2、相2、仕2、兵5」。
fn side_material(position: Position, color: Color) -> String {
    let mut counts = [0u32; MATERIAL_ORDER.len()];
    for (_, piece) in position.board().pieces() {
        if piece.color != color {
            continue;
        }
        let index = match piece.kind {
            PieceKind::King => 0,
            PieceKind::Chariot => 1,
            PieceKind::Horse => 2,
            PieceKind::Cannon => 3,
            PieceKind::Elephant => 4,
            PieceKind::Advisor => 5,
            PieceKind::Pawn => 6,
        };
        counts[index] += 1;
    }
    let mut parts = Vec::new();
    for (index, count) in counts.into_iter().enumerate() {
        if count == 0 {
            continue;
        }
        let symbol = Piece::new(color, MATERIAL_ORDER[index]).symbol();
        parts.push(format!("{symbol}{count}"));
    }
    if parts.is_empty() {
        format!("{}：无子", color_name(color))
    } else {
        format!("{}：{}", color_name(color), parts.join("、"))
    }
}

/// 棋盘的无障碍摘要：轮到哪方行棋、双方剩余子力。
///
/// 读屏用户无法从画布获知棋子分布，因此提供可朗读的子力清单；
/// 具体坐标与着法仍可在棋谱窗口查看。
pub(crate) fn board_summary(position: Position) -> String {
    format!(
        "轮到{}行棋；{}；{}",
        color_name(position.side_to_move()),
        side_material(position, Color::Red),
        side_material(position, Color::Black),
    )
}

/// 逐子坐标的可朗读文本，例如「红方 车 a0、马 b0、…；黑方 车 a9、…」。
///
/// 坐标与棋谱一致：a–i 自左向右，0–9 自下而上（红方视角）。
pub(crate) fn position_text(position: Position) -> String {
    let mut red = Vec::new();
    let mut black = Vec::new();
    for (square, piece) in position.board().pieces() {
        let text = format!("{} {square}", piece.symbol());
        if piece.color == Color::Red {
            red.push(((square.file, square.rank), text));
        } else {
            black.push(((square.file, square.rank), text));
        }
    }
    red.sort_by_key(|(key, _)| *key);
    black.sort_by_key(|(key, _)| *key);
    format!(
        "当前局面（坐标从左到右为 a 到 i，从下到上为 0 到 9）：{}；{}",
        side_positions(Color::Red, &red),
        side_positions(Color::Black, &black),
    )
}

/// 拼接单方棋子的坐标清单。
fn side_positions(color: Color, items: &[((u8, u8), String)]) -> String {
    if items.is_empty() {
        return format!("{}无子", color_name(color));
    }
    let joined = items
        .iter()
        .map(|(_, text)| text.as_str())
        .collect::<Vec<_>>()
        .join("、");
    format!("{} {joined}", color_name(color))
}

/// 棋力档位的中文名称。
pub(crate) fn strength_name(level: StrengthLevel) -> &'static str {
    level.label()
}

/// 分数达到该绝对值时视为「将死」，不再显示具体兵值。
pub(crate) const MATE_DISPLAY_THRESHOLD: i32 = 9_000;

/// 把走子方视角的分数换算为红方视角。
#[must_use]
pub(crate) fn red_perspective_score(score_cp: i32, side: Color) -> i32 {
    match side {
        Color::Red => score_cp,
        Color::Black => -score_cp,
    }
}

/// 评估条的显示文本（红方视角，100 厘兵 = 1.00 兵）。
#[must_use]
pub(crate) fn eval_text(score_cp: Option<i32>, side: Color) -> Option<String> {
    let red_cp = red_perspective_score(score_cp?, side);
    Some(if red_cp.abs() >= MATE_DISPLAY_THRESHOLD {
        if red_cp >= 0 {
            "+M".to_string()
        } else {
            "-M".to_string()
        }
    } else {
        format!("{:+.2}", red_cp as f32 / 100.0)
    })
}

/// 小窗口用的紧凑分值文本：保留一位小数，将死仍显示 `±M`。
#[must_use]
pub(crate) fn eval_text_compact(score_cp: Option<i32>, side: Color) -> Option<String> {
    let red_cp = red_perspective_score(score_cp?, side);
    Some(if red_cp.abs() >= MATE_DISPLAY_THRESHOLD {
        if red_cp >= 0 {
            "+M".to_string()
        } else {
            "-M".to_string()
        }
    } else {
        format!("{:+.1}", red_cp as f32 / 100.0)
    })
}

/// 红方在评估条中的占比（0.0–1.0），0.5 表示均势。
#[must_use]
pub(crate) fn eval_red_ratio(red_cp: i32) -> f32 {
    let capped = red_cp.clamp(-2_000, 2_000) as f32;
    1.0 / (1.0 + (-capped / 400.0).exp())
}

/// 提示事件的中文文案；有理由时附加在括号中。
pub(crate) fn hint_text(from: &str, to: &str, text: Option<&str>, reason: Option<&str>) -> String {
    let label = match text {
        Some(text) if !text.is_empty() => text.to_string(),
        _ => format!("{from} → {to}"),
    };
    match reason {
        Some(reason) if !reason.is_empty() => format!("提示：{label}（{reason}）"),
        _ => format!("提示：{label}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hint_text_prefers_chinese_notation() {
        assert_eq!(
            hint_text("h0", "g2", Some("马二进三"), Some("抢占要点")),
            "提示：马二进三（抢占要点）"
        );
        assert_eq!(hint_text("h0", "g2", None, None), "提示：h0 → g2");
    }

    #[test]
    fn piece_text_prefixes_color() {
        let position = Position::startpos();
        let red = position
            .board()
            .piece_at("e0".parse().expect("坐标合法"))
            .expect("红帅存在");
        assert_eq!(piece_text(red), "红帅");
        let black = position
            .board()
            .piece_at("e9".parse().expect("坐标合法"))
            .expect("黑将存在");
        assert_eq!(piece_text(black), "黑将");
    }

    #[test]
    fn board_summary_lists_both_sides_and_turn() {
        assert_eq!(
            board_summary(Position::startpos()),
            "轮到红方行棋；红方：帅1、车2、马2、炮2、相2、仕2、兵5；\
             黑方：将1、车2、马2、炮2、象2、士2、卒5"
        );
    }

    #[test]
    fn board_summary_reflects_material_and_side() {
        let position = xq_core::parse_xiangqi_fen(
            "1nbakabnr/9/1c5c1/p1p1p1p1p/9/9/P1P1P1P1P/1C5C1/9/RNBAKABNR b - - 0 1",
        )
        .expect("FEN 合法");
        let text = board_summary(position);
        assert!(text.starts_with("轮到黑方行棋"), "{text}");
        assert!(
            text.contains("红方：帅1、车2、马2、炮2、相2、仕2、兵5"),
            "{text}"
        );
        assert!(
            text.contains("黑方：将1、车1、马2、炮2、象2、士2、卒5"),
            "{text}"
        );
    }

    #[test]
    fn position_text_lists_every_piece_with_coordinate() {
        let text = position_text(Position::startpos());
        assert!(
            text.starts_with("当前局面（坐标从左到右为 a 到 i"),
            "{text}"
        );
        assert!(text.contains("红方 车 a0、兵 a3"), "{text}");
        assert!(text.contains("帅 e0"), "{text}");
        assert!(text.contains("车 i0"), "{text}");
        assert!(text.contains("黑方 卒 a6"), "{text}");
        assert!(text.contains("、车 a9"), "{text}");
        assert!(text.contains("将 e9"), "{text}");
        // 32 枚棋子各有一段「棋子 坐标」；加上两个阵营前缀与坐标说明中的空格。
        assert_eq!(text.matches(' ').count(), 40, "{text}");
    }

    #[test]
    fn position_text_handles_minimal_position() {
        let position =
            xq_core::parse_xiangqi_fen("4k4/9/9/9/9/9/9/9/9/4K4 w - - 0 1").expect("FEN 合法");
        let text = position_text(position);
        assert!(text.contains("红方 帅 e0"), "{text}");
        assert!(text.contains("黑方 将 e9"), "{text}");
    }

    #[test]
    fn eval_text_flips_black_perspective_to_red() {
        assert_eq!(eval_text(Some(42), Color::Red).as_deref(), Some("+0.42"));
        assert_eq!(eval_text(Some(42), Color::Black).as_deref(), Some("-0.42"));
        assert_eq!(
            eval_text(Some(-120), Color::Black).as_deref(),
            Some("+1.20")
        );
        assert_eq!(eval_text(None, Color::Red), None);
    }

    #[test]
    fn compact_eval_text_keeps_one_decimal_and_mate() {
        assert_eq!(
            eval_text_compact(Some(42), Color::Red).as_deref(),
            Some("+0.4")
        );
        assert_eq!(
            eval_text_compact(Some(-120), Color::Black).as_deref(),
            Some("+1.2")
        );
        assert_eq!(
            eval_text_compact(Some(-9_500), Color::Red).as_deref(),
            Some("-M")
        );
        assert_eq!(eval_text_compact(None, Color::Red), None);
    }

    #[test]
    fn eval_text_shows_mate_for_large_scores() {
        assert_eq!(eval_text(Some(9_000), Color::Red).as_deref(), Some("+M"));
        assert_eq!(eval_text(Some(-9_500), Color::Red).as_deref(), Some("-M"));
        assert_eq!(eval_text(Some(9_500), Color::Black).as_deref(), Some("-M"));
    }

    #[test]
    fn eval_ratio_is_monotonic_and_centered() {
        assert!((eval_red_ratio(0) - 0.5).abs() < 1e-6);
        assert!(eval_red_ratio(200) > 0.5);
        assert!(eval_red_ratio(-200) < 0.5);
        assert!((0.0..=1.0).contains(&eval_red_ratio(50_000)));
        assert!((0.0..=1.0).contains(&eval_red_ratio(-50_000)));
    }

    #[test]
    fn status_text_mentions_threefold_draw() {
        assert_eq!(
            status_text(Status::Draw {
                reason: DrawReason::ThreefoldRepetition
            }),
            "和棋 · 三次重复局面"
        );
    }

    #[test]
    fn status_text_mentions_perpetual_check_forfeit() {
        assert_eq!(
            status_text(Status::Forfeit {
                winner: Color::Red,
                reason: ForfeitReason::PerpetualCheck
            }),
            "红方胜 · 黑方长将判负"
        );
        assert_eq!(
            status_text(Status::Forfeit {
                winner: Color::Black,
                reason: ForfeitReason::PerpetualCheck
            }),
            "黑方胜 · 红方长将判负"
        );
    }

    #[test]
    fn status_text_mentions_mutual_prohibited_draw() {
        assert_eq!(
            status_text(Status::Draw {
                reason: DrawReason::MutualProhibitedMoves
            }),
            "和棋 · 双方禁止着法"
        );
    }

    #[test]
    fn status_text_mentions_perpetual_chase_forfeit() {
        assert_eq!(
            status_text(Status::Forfeit {
                winner: Color::Red,
                reason: ForfeitReason::PerpetualChase
            }),
            "红方胜 · 黑方长捉判负"
        );
        assert_eq!(
            status_text(Status::Forfeit {
                winner: Color::Black,
                reason: ForfeitReason::PerpetualChase
            }),
            "黑方胜 · 红方长捉判负"
        );
    }

    #[test]
    fn status_text_mentions_perpetual_check_and_chase_forfeit() {
        assert_eq!(
            status_text(Status::Forfeit {
                winner: Color::Red,
                reason: ForfeitReason::PerpetualCheckAndChase
            }),
            "红方胜 · 黑方一将一捉判负"
        );
        assert_eq!(
            status_text(Status::Forfeit {
                winner: Color::Black,
                reason: ForfeitReason::PerpetualCheckAndChase
            }),
            "黑方胜 · 红方一将一捉判负"
        );
    }

    #[test]
    fn status_text_mentions_perpetual_mate_threat_forfeit() {
        assert_eq!(
            status_text(Status::Forfeit {
                winner: Color::Red,
                reason: ForfeitReason::PerpetualMateThreat
            }),
            "红方胜 · 黑方长杀判负"
        );
        assert_eq!(
            status_text(Status::Forfeit {
                winner: Color::Black,
                reason: ForfeitReason::PerpetualMateThreat
            }),
            "黑方胜 · 红方长杀判负"
        );
    }

    #[test]
    fn status_text_mentions_perpetual_check_and_mate_threat_forfeit() {
        assert_eq!(
            status_text(Status::Forfeit {
                winner: Color::Red,
                reason: ForfeitReason::PerpetualCheckAndMateThreat
            }),
            "红方胜 · 黑方一将一杀判负"
        );
        assert_eq!(
            status_text(Status::Forfeit {
                winner: Color::Black,
                reason: ForfeitReason::PerpetualCheckAndMateThreat
            }),
            "黑方胜 · 红方一将一杀判负"
        );
    }

    #[test]
    fn status_text_mentions_perpetual_mate_threat_and_chase_forfeit() {
        assert_eq!(
            status_text(Status::Forfeit {
                winner: Color::Red,
                reason: ForfeitReason::PerpetualMateThreatAndChase
            }),
            "红方胜 · 黑方一杀一捉判负"
        );
        assert_eq!(
            status_text(Status::Forfeit {
                winner: Color::Black,
                reason: ForfeitReason::PerpetualMateThreatAndChase
            }),
            "黑方胜 · 红方一杀一捉判负"
        );
    }

    #[test]
    fn terminal_message_has_no_nested_colon() {
        let text = online_status_message(Status::Forfeit {
            winner: Color::Red,
            reason: ForfeitReason::PerpetualCheck,
        })
        .expect("终局应有提示");
        assert_eq!(text, "对局结束：红方胜 · 黑方长将判负");
        assert_eq!(text.matches('：').count(), 1, "只应有一个冒号：{text}");
    }
}
