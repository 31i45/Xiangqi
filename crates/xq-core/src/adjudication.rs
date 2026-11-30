//! 「将 / 杀 / 捉 / 闲」着法定性与被捉子判定。
//!
//! 规则依据：《中国象棋竞赛规则（2020 版）》24.3、24.8、24.15–24.16、26.1、
//! 26.4、26.5、26.7，以及「捉必须产生于刚走的这手」的 29.2 原则。
//!
//! 本模块只做单手的确定性定性，不依赖任何对局历史，也不读写会话层数据。
//! 判定顺序为「将 > 杀 > 捉 > 闲」：将军命中即止；不将军时再看是否构成一步杀；
//! 否则判断是否构成「捉」；都不成立才是「闲」。
//!
//! 「杀」在本版只实现一步杀：走子方下一着存在合法「将死」或「困毙」对方的
//! 手段。这里的「下一着」以对方不应手为条件，是规则定义中的杀威胁；对方应手后
//! 还需再经数步才成杀的「深远杀」不在本版判定内，遇到时按闲/捉处理。
//! 说明：多数两步杀的首手已经构成「下一着将死」的杀威胁，会被本实现识别；
//! 靠连续将军成杀的，则每手按将军计。仍存在首手不构成一步杀威胁、仅靠对方
//! 应手后才成杀的极端困毙式「深远杀」，本版不识别，按闲/捉回退，不为此引入
//! 更深的强制搜索。
//! 杀不要求「新产生」，走子前已存在一步杀、走后仍保持的着法仍判杀
//! （不套用 29.2 的「从捉到捉」）。
//!
//! 24.3 反杀安全：走子方在候选目标上走出 SEE 最佳吃子后，若防守方下一着即可
//! 将死走子方，或首着将军并在两步内强制将死，则取消该捉子目标。反杀只认
//! 「将死」，困毙不取消捉；更深、或首着不将军的强制反杀不实现。
//!
//! 本版明确未实现的边界（不得视为已覆盖）：
//! - 「自毙」严格语义未单独建模：将军导致自身被杀等情形按将军计入（责任自负，
//!   对应到循环中通常形成长将），不另按「捉」处理；
//! - 「献兼捉」只按目标格 SEE 单手判定，被献子实际被吃、多子多步净得子未建模，
//!   不能声称完整覆盖；
//! - 「多步将军得子」的最终得子结果不建模，仅保留将军定性（通常形成长将）；
//! - 「深远杀」、两步以上或首着不将军的强制反杀，以及自毙/自杀的多步复合
//!   情形均未实现。这类着法按现有单步规则落到将/杀/捉/闲之一，可能漏判，
//!   也可能在未建模的复合情形下归类偏差。
//!
//! 长将、长杀、长捉及其混合等循环定性，以及循环裁判（谁变谁不变、双方禁止
//! 着法轻重比较），由会话层依据本模块结果组织，本模块不做跨手判断。
//!
//! 判定边界：
//! - 被捉子只考虑车、马、炮、相/象、仕/士；将/帅与兵/卒从不作为被捉子；
//! - 攻方也只以非将帅、非兵卒的棋子判「捉」，帅/兵自身的威胁按「闲」处理；
//! - 静态交换（SEE）递归深度上限为 8，超出即视为净子力 0；
//! - 走子前同一子已被有效捉住的「从捉到捉」按闲处理，即使走动的子仍是攻击子；
//! - 帅/将应将而产生的捉按闲处理（26.1.2）；
//! - 一步杀先模拟走子方的候选着法：能将军者再统计防守方合法着法判将死；不将军
//!   者用早退的合法着法存在性检查判困毙，因此无将军候选时开销仍然很小。

use crate::board::Board;
use crate::color::Color;
use crate::movegen;
use crate::mv::Move;
use crate::piece::{Piece, PieceKind};
use crate::position::Position;
use crate::square::Square;

/// 静态交换评估的递归深度上限。
const MAX_SEE_DEPTH: u32 = 8;

/// 一手棋的规则定性。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MoveNature {
    /// 将军。
    Check,
    /// 杀：不将军，但走子方下一着存在合法将死或困毙对方的手段。
    MateThreat,
    /// 捉子。
    Chase,
    /// 闲着（既非将军、杀，也非捉子）。
    Idle,
}

/// 被捉子信息。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChaseTarget {
    /// 被捉子的坐标。
    pub square: Square,
    /// 被捉子的种类。
    pub kind: PieceKind,
    /// 是否有充分保护（有根/少根判定）。
    pub rooted: bool,
}

/// 一手棋的完整定性结果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MoveAnalysis {
    /// 着法性质。
    pub nature: MoveNature,
    /// 被捉子列表；将军、杀或闲着时为空。
    pub chases: Vec<ChaseTarget>,
}

impl MoveAnalysis {
    /// 构造一个「闲」的结果。
    #[must_use]
    pub fn idle() -> Self {
        Self {
            nature: MoveNature::Idle,
            chases: Vec::new(),
        }
    }
}

/// 分析一手合法着法；非法着法返回 `None`。
#[must_use]
pub fn analyze_move(before: &Position, mv: Move) -> Option<MoveAnalysis> {
    let mover = before.side_to_move();
    let defender = mover.opposite();

    let mut after = *before;
    after.make_move(mv).ok()?;
    let after_board = after.board();

    // 1. 将军优先：即使同时捉子也只记为将军。
    if after.is_in_check() {
        return Some(MoveAnalysis {
            nature: MoveNature::Check,
            chases: Vec::new(),
        });
    }

    // 2. 帅/将应将而产生的捉按闲处理（26.1.2）；非帅/将子应将产生的新捉
    //    仍走下面的通用判定。
    let moved_kind = before.board().get(mv.from).map(|piece| piece.kind);
    if before.is_in_check() && moved_kind == Some(PieceKind::King) {
        return Some(MoveAnalysis::idle());
    }

    let after_moves = movegen::legal_moves(after_board, mover);

    // 3. 杀：不将军，但走子方下一着存在合法将死或困毙对方的手段。
    //    杀不要求「新产生」，因此不套用下面的「从捉到捉」逻辑。
    if has_one_move_mate(after_board, defender, &after_moves) {
        return Some(MoveAnalysis {
            nature: MoveNature::MateThreat,
            chases: Vec::new(),
        });
    }

    // 4. 安静着法快速路径：走子方对任何非将帅/兵卒的敌子都无合法吃子手段，直接判闲。
    let has_capture = after_moves.iter().any(|candidate| {
        after_board.get(candidate.to).is_some_and(|target| {
            target.color == defender && !matches!(target.kind, PieceKind::King | PieceKind::Pawn)
        })
    });
    if !has_capture {
        return Some(MoveAnalysis::idle());
    }

    let mut chases = Vec::new();
    for (square, target) in after_board.pieces() {
        if target.color != defender {
            continue;
        }
        if matches!(target.kind, PieceKind::King | PieceKind::Pawn) {
            continue;
        }

        // 「捉」必须净得子：静态交换评估 > 0。
        if see(after_board, mover, square, MAX_SEE_DEPTH) <= 0 {
            continue;
        }

        // 新捉条件（29.2）：捉必须产生于刚走的这手，走子前同一子已被有效
        // 捉住的「从捉到捉」一律按闲处理，无论走动的子是否仍是攻击子。
        let same_piece_before = before
            .board()
            .get(square)
            .is_some_and(|piece| piece.color == target.color && piece.kind == target.kind);
        let was_chased = same_piece_before && see(before.board(), mover, square, MAX_SEE_DEPTH) > 0;
        if was_chased {
            continue;
        }

        // 24.3 反杀安全：最佳吃子后若被对方一步或两步连续将军将死，则本目标不算捉。
        if refuted_by_forced_mate(after_board, mover, defender, square) {
            continue;
        }

        let rooted = is_rooted(after_board, mover, defender, square);
        chases.push(ChaseTarget {
            square,
            kind: target.kind,
            rooted,
        });
    }

    let nature = if chases.is_empty() {
        MoveNature::Idle
    } else {
        MoveNature::Chase
    };
    Some(MoveAnalysis { nature, chases })
}

/// 判断走子方（`candidates` 的生成方）是否存在一步将死或困毙 `defender` 的合法着法。
///
/// `candidates` 必须是 `movegen::legal_moves(board, mover)` 的结果，由调用方
/// 缓存以避免重复生成。执行候选后若防守方已无将/帅（吃到将/帅），该候选不能
/// 构成杀，直接跳过。
fn has_one_move_mate(board: &Board, defender: Color, candidates: &[Move]) -> bool {
    for &candidate in candidates {
        if board
            .get(candidate.to)
            .is_some_and(|piece| piece.kind == PieceKind::King)
        {
            continue;
        }
        let Some(piece) = board.get(candidate.from) else {
            continue;
        };
        let mut next = *board;
        next.set(candidate.to, Some(piece));
        next.set(candidate.from, None);
        if movegen::find_king(&next, defender).is_none() {
            continue;
        }
        if movegen::is_in_check(&next, defender) {
            if movegen::legal_moves(&next, defender).is_empty() {
                return true;
            }
        } else if !has_any_legal_move(&next, defender) {
            // 未被将军且无合法着法：困毙，按规则同样算杀。
            return true;
        }
    }
    false
}

/// 判断 `side` 是否至少存在一步合法着法；找到第一步即返回，避免完整枚举。
fn has_any_legal_move(board: &Board, side: Color) -> bool {
    for candidate in movegen::pseudo_legal_moves(board, side) {
        let Some(piece) = board.get(candidate.from) else {
            continue;
        };
        let mut next = *board;
        next.set(candidate.to, Some(piece));
        next.set(candidate.from, None);
        if !movegen::is_in_check(&next, side) {
            return true;
        }
    }
    false
}

/// 反杀搜索的攻方最多着数：2 表示「防守方首着将军、两步内将死」。
const MAX_REFUTATION_MOVES: u32 = 2;

/// 反杀搜索的节点预算；超出即按未覆盖回退，保持交互流畅。
const MAX_REFUTATION_NODES: u32 = 20_000;

/// 24.3 反杀校验：走子方在 `target` 上走出 SEE 最佳吃子后，防守方是否存在
/// 将死走子方的手段。
///
/// 先校验一步将死；未命中时再搜索防守方「首着将军、两步内强制将死」的线路。
/// 不把困毙计入反杀；两步以上或首着不将军的强制反杀不在本版范围，搜索预算
/// 耗尽时同样回退为「未被反杀」。调用方应只在已通过 SEE 与「从捉到捉」
/// 筛选的少量目标上使用本函数。
fn refuted_by_forced_mate(board: &Board, mover: Color, defender: Color, target: Square) -> bool {
    let Some(victim) = board.get(target) else {
        return false;
    };
    let victim_value = piece_value(victim.kind);

    // 与 see_inner 相同的首层语义：排除将帅与兵卒作为攻子，选择净收益最大的吃子。
    let mut best_from = None;
    let mut best_score = i32::MIN;
    for from in capture_squares(board, mover, target, true) {
        let Some(attacker) = board.get(from) else {
            continue;
        };
        let mut next = *board;
        next.set(target, Some(attacker));
        next.set(from, None);
        let score = victim_value - see_inner(&next, defender, target, MAX_SEE_DEPTH - 1, true);
        if score > best_score {
            best_score = score;
            best_from = Some(from);
        }
    }
    let Some(from) = best_from else {
        return false;
    };
    let Some(attacker) = board.get(from) else {
        return false;
    };
    let mut after_capture = *board;
    after_capture.set(target, Some(attacker));
    after_capture.set(from, None);

    for reply in movegen::legal_moves(&after_capture, defender) {
        if after_capture
            .get(reply.to)
            .is_some_and(|piece| piece.kind == PieceKind::King)
        {
            continue;
        }
        let Some(piece) = after_capture.get(reply.from) else {
            continue;
        };
        let mut next = after_capture;
        next.set(reply.to, Some(piece));
        next.set(reply.from, None);
        if movegen::find_king(&next, mover).is_none() {
            continue;
        }
        if movegen::is_in_check(&next, mover) && movegen::legal_moves(&next, mover).is_empty() {
            return true;
        }
    }

    let mut budget = MAX_REFUTATION_NODES;
    forced_checking_mate(&after_capture, defender, MAX_REFUTATION_MOVES, &mut budget)
}

/// 判断 `attacker` 能否用 `moves_left` 步连续将军强制将死对方。
///
/// 首着及其后每一着都必须是将军，以控制分支；对方的每个合法应手都必须仍被
/// 强制将死，才算成立。`budget` 为剩余节点预算，耗尽即返回 `false`，由调用方
/// 按未覆盖回退。
fn forced_checking_mate(board: &Board, attacker: Color, moves_left: u32, budget: &mut u32) -> bool {
    if moves_left == 0 || *budget == 0 {
        return false;
    }
    let victim = attacker.opposite();
    for candidate in movegen::legal_moves(board, attacker) {
        if *budget == 0 {
            return false;
        }
        if board
            .get(candidate.to)
            .is_some_and(|piece| piece.kind == PieceKind::King)
        {
            continue;
        }
        let Some(piece) = board.get(candidate.from) else {
            continue;
        };
        let mut next = *board;
        next.set(candidate.to, Some(piece));
        next.set(candidate.from, None);
        if !movegen::is_in_check(&next, victim) {
            continue;
        }
        *budget -= 1;
        let replies = movegen::legal_moves(&next, victim);
        if replies.is_empty() {
            return true;
        }
        if moves_left == 1 {
            continue;
        }
        let mut all_mated = true;
        for reply in replies {
            if *budget == 0 {
                return false;
            }
            let Some(replying) = next.get(reply.from) else {
                all_mated = false;
                break;
            };
            let mut after = next;
            after.set(reply.to, Some(replying));
            after.set(reply.from, None);
            if !forced_checking_mate(&after, attacker, moves_left - 1, budget) {
                all_mated = false;
                break;
            }
        }
        if all_mated {
            return true;
        }
    }
    false
}

/// 判断目标格上的敌子是否有充分保护（有根）。
///
/// 攻击方只计非将帅/兵卒的攻子；防守方计全部可合法到达目标格的子。
fn is_rooted(board: &Board, attacker: Color, defender: Color, target: Square) -> bool {
    let defenders = count_reachers(board, defender, target, false);
    let attackers = count_reachers(board, attacker, target, true);
    defenders > 0 && attackers <= defenders
}

/// 统计 `side` 一方能合法走到 `target` 的棋子数量。
///
/// 在目标格放置一枚 `side` 的敌子作为占位，使 `side` 的着法均视为吃子；
/// `exclude_king_pawn` 为真时忽略将帅与兵卒。
fn count_reachers(board: &Board, side: Color, target: Square, exclude_king_pawn: bool) -> usize {
    let mut probe = *board;
    probe.set(target, Some(Piece::new(side.opposite(), PieceKind::Pawn)));
    movegen::legal_moves(&probe, side)
        .into_iter()
        .filter(|candidate| candidate.to == target)
        .filter(|candidate| {
            !exclude_king_pawn
                || board
                    .get(candidate.from)
                    .is_some_and(|piece| !matches!(piece.kind, PieceKind::King | PieceKind::Pawn))
        })
        .count()
}

/// 静态交换评估：只考虑目标格上的连续交换。
///
/// 返回 `side` 一方在 `target` 上可获得的净子力价值，始终不小于 0。
/// 首层（判定「捉」的攻方）排除将帅与兵卒，但后续反吃必须允许它们参与，
/// 否则被兵/帅保护的子会被误判为无根而得子。
fn see(board: &Board, side: Color, target: Square, depth: u32) -> i32 {
    see_inner(board, side, target, depth, false)
}

fn see_inner(board: &Board, side: Color, target: Square, depth: u32, is_reply: bool) -> i32 {
    if depth == 0 {
        return 0;
    }
    let Some(victim) = board.get(target) else {
        return 0;
    };
    if victim.color == side {
        return 0;
    }
    let victim_value = piece_value(victim.kind);

    let mut best = 0;
    for from in capture_squares(board, side, target, !is_reply) {
        let Some(attacker) = board.get(from) else {
            continue;
        };
        let mut next = *board;
        next.set(target, Some(attacker));
        next.set(from, None);
        let reply = see_inner(&next, side.opposite(), target, depth - 1, true);
        let gain = victim_value - reply;
        if gain > best {
            best = gain;
        }
    }
    best
}

/// 列出 `side` 方所有可合法吃到 `target` 的攻子起点。
///
/// `exclude_king_pawn` 只在首层为真；反吃时帅/将与兵/卒同样是有效的根。
fn capture_squares(
    board: &Board,
    side: Color,
    target: Square,
    exclude_king_pawn: bool,
) -> Vec<Square> {
    let Some(victim) = board.get(target) else {
        return Vec::new();
    };
    if victim.color == side {
        return Vec::new();
    }
    movegen::legal_moves(board, side)
        .into_iter()
        .filter(|candidate| candidate.to == target)
        .filter(|candidate| {
            !exclude_king_pawn
                || board
                    .get(candidate.from)
                    .is_some_and(|piece| !matches!(piece.kind, PieceKind::King | PieceKind::Pawn))
        })
        .map(|candidate| candidate.from)
        .collect()
}

/// 子力价值。将帅不会被当作目标或攻击子，此处仅用于完整性。
fn piece_value(kind: PieceKind) -> i32 {
    match kind {
        PieceKind::King => 10_000,
        PieceKind::Chariot => 90,
        PieceKind::Cannon => 45,
        PieceKind::Horse => 40,
        PieceKind::Elephant => 20,
        PieceKind::Advisor => 20,
        PieceKind::Pawn => 10,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse_xiangqi_fen;

    fn sq(text: &str) -> Square {
        text.parse().expect("测试坐标合法")
    }

    fn mv(text: &str) -> Move {
        text.parse().expect("测试着法合法")
    }

    fn target(square: &str, kind: PieceKind, rooted: bool) -> ChaseTarget {
        ChaseTarget {
            square: sq(square),
            kind,
            rooted,
        }
    }

    fn analysis(fen: &str, move_text: &str) -> MoveAnalysis {
        let position = parse_xiangqi_fen(fen).expect("测试 FEN 合法");
        analyze_move(&position, mv(move_text)).expect("测试着法合法")
    }

    #[test]
    fn chases_unrooted_horse() {
        // 参考对局局面（黑方先行）。
        parse_xiangqi_fen("3k5/9/4n4/9/4R4/9/9/9/9/K8 b - - 0 1").expect("测试 FEN 合法");

        // 红车 e4 平到 g4，攻击无根黑马 g5。
        let result = analysis("3k5/9/9/9/6n2/4R4/9/9/9/K8 w - - 0 1", "e4g4");
        assert_eq!(result.nature, MoveNature::Chase);
        assert_eq!(result.chases, vec![target("g5", PieceKind::Horse, false)]);
    }

    #[test]
    fn even_exchange_with_root_is_idle() {
        // 红车攻击被黑车保护的黑车，净子力为 0，不算捉。
        let result = analysis("3k2r2/9/9/9/6r2/9/9/9/9/K5R2 w - - 0 1", "g0g4");
        assert_eq!(result.nature, MoveNature::Idle);
        assert!(result.chases.is_empty());
    }

    #[test]
    fn short_root_joint_chase_is_chase() {
        // 红车 g4 单攻由黑马保护的黑车 g5 时净子力为 0；红车 i0 平到 i5
        // 加入联合捉子，少根得子，构成新的「捉」。
        let result = analysis("3k5/9/5n3/9/6r2/6R2/9/9/9/K7R w - - 0 1", "i0i5");
        assert_eq!(result.nature, MoveNature::Chase);
        assert_eq!(result.chases, vec![target("g5", PieceKind::Chariot, false)]);
    }

    #[test]
    fn pawn_root_prevents_false_chase() {
        // 红车 e0 攻击黑马 e5，但黑卒 e6 可以合法反吃，得马失车，不算捉。
        let result = analysis("2k6/9/4p4/4n4/9/9/9/9/9/3R5 w - - 0 1", "d0e0");
        assert_eq!(result.nature, MoveNature::Idle);
        assert!(result.chases.is_empty());
    }

    #[test]
    fn pinned_defender_is_fake_root_and_still_chased() {
        // 黑马 f7 是 g5 黑车的根，但被红车 f0 牵制，无法合法离线反吃。
        let result = analysis("5k3/9/5n3/9/6r2/9/9/8R/9/K4R3 w - - 0 1", "i2g2");
        assert_eq!(result.nature, MoveNature::Chase);
        assert_eq!(result.chases, vec![target("g5", PieceKind::Chariot, false)]);
    }

    #[test]
    fn king_or_pawn_alone_does_not_chase() {
        // 只有红帅 e0 能吃掉黑马 d0，帅/兵不算攻击子，判闲。
        let result = analysis("3k5/9/9/9/9/9/P8/9/9/3nK4 w - - 0 1", "a3a4");
        assert_eq!(result.nature, MoveNature::Idle);
        assert!(result.chases.is_empty());
    }

    #[test]
    fn pawn_move_reveals_chase_by_other_piece() {
        // 红兵 e5 平到 d5，让开炮架，红车 e0 新捉无根黑马 e7。
        let result = analysis("4k4/9/4n4/9/4P4/9/9/9/9/K3R4 w - - 0 1", "e5d5");
        assert_eq!(result.nature, MoveNature::Chase);
        assert_eq!(result.chases, vec![target("e7", PieceKind::Horse, false)]);
    }

    #[test]
    fn check_takes_priority_over_chase() {
        // 红马 d6 跳到 f7 将军，同时攻击黑车 g5；将军优先，chases 为空。
        let result = analysis("4k4/9/9/3N5/6r2/9/9/9/9/K8 w - - 0 1", "d6f7");
        assert_eq!(result.nature, MoveNature::Check);
        assert!(result.chases.is_empty());
    }

    #[test]
    fn stale_chase_relation_is_not_renewed() {
        // 红车 g4 早已捉住无根黑马 g5；走动的是无关红兵 a3，不构成新捉。
        let result = analysis("3k5/9/9/9/6n2/6R2/P8/9/9/K8 w - - 0 1", "a3a4");
        assert_eq!(result.nature, MoveNature::Idle);
        assert!(result.chases.is_empty());
    }

    #[test]
    fn king_root_prevents_false_chase() {
        // 黑马 d9 紧贴黑将 e9；红车 d0 走到 d5 攻击该马，但黑将可合法反吃，不得子。
        let result = analysis("3nk4/9/9/9/9/9/9/9/9/K2R5 w - - 0 1", "d0d5");
        assert_eq!(result.nature, MoveNature::Idle);
        assert!(result.chases.is_empty());
    }

    #[test]
    fn king_evasion_chase_is_idle() {
        // 红帅 e1 被黑马 g2 将军；帅平 f1 让开 e0 红车对 e8 黑马的火力，
        // 但 26.1.2 规定帅/将应将产生的捉按闲处理。
        let result = analysis("3k5/4n4/9/9/9/9/9/6n2/4K4/4R4 w - - 0 1", "e1f1");
        assert_eq!(result.nature, MoveNature::Idle);
        assert!(result.chases.is_empty());
    }

    #[test]
    fn maintaining_existing_chase_is_idle() {
        // 红车 a5 已捉黑马 e5；红车平到 c5 仍是同一捉子关系，属「从捉到捉」，
        // 按 29.2 与「走动后无新的捉子行为」判闲。
        let result = analysis("4k4/9/9/9/R3n4/9/9/9/9/K8 w - - 0 1", "a5c5");
        assert_eq!(result.nature, MoveNature::Idle);
        assert!(result.chases.is_empty());
    }

    #[test]
    fn illegal_move_returns_none() {
        let position = parse_xiangqi_fen("3k5/9/9/9/6n2/4R4/9/9/9/K8 w - - 0 1").expect("合法 FEN");
        assert_eq!(analyze_move(&position, mv("e5e6")), None);
    }

    #[test]
    fn mate_in_one_threat_is_mate_threat() {
        // 黑将 e9 被己方双车堵住 d9/f9，红兵 e3 挡住将帅照面；
        // 红兵 e3 进到 e4 不将军，但红车 a7 仍可平到 e7 一步将死（车受 e0 帅保护，
        // 黑将无法吃车，也无子可垫 e8 或吃 e7）。
        let result = analysis("3rkr3/9/R8/9/9/9/4P4/9/9/4K4 w - - 0 1", "e3e4");
        assert_eq!(result.nature, MoveNature::MateThreat);
        assert!(result.chases.is_empty());
    }

    #[test]
    fn check_takes_priority_over_mate_threat() {
        // 红车 a7 平到 e7 直接将军（本身即是杀），将军优先于杀。
        let result = analysis("3rkr3/9/R8/9/9/9/4P4/9/9/4K4 w - - 0 1", "a7e7");
        assert_eq!(result.nature, MoveNature::Check);
        assert!(result.chases.is_empty());
    }

    #[test]
    fn mate_threat_takes_priority_over_chase() {
        // 红车 i0 吃掉黑马 i4（得子），并新捉无根黑马 h4；同时红车 a7 仍可
        // 一步将死，因此按「杀优先于捉」判杀且不记录捉子目标。
        let result = analysis("3rkr3/9/R8/9/9/7nn/4P4/9/9/4K3R w - - 0 1", "i0i4");
        assert_eq!(result.nature, MoveNature::MateThreat);
        assert!(result.chases.is_empty());
    }

    #[test]
    fn quiet_sparse_position_is_idle() {
        // 只有红帅、红兵与黑将的稀疏局面：既无杀也无捉。
        let result = analysis("4k4/9/9/9/9/9/P8/9/9/3K5 w - - 0 1", "a3a4");
        assert_eq!(result.nature, MoveNature::Idle);
        assert!(result.chases.is_empty());
    }

    #[test]
    fn maintains_existing_mate_threat() {
        // 走子前红车 a7 已存在一步杀（a7e7）；红车平到 b7 后 b7e7 仍是一步杀，
        // 「从杀到杀」仍判杀，不套用「从捉到捉」。
        let result = analysis("3rkr3/9/R8/9/9/9/4P4/9/9/4K4 w - - 0 1", "a7b7");
        assert_eq!(result.nature, MoveNature::MateThreat);
        assert!(result.chases.is_empty());
    }

    #[test]
    fn chase_refuted_by_two_move_checking_mate_is_idle() {
        // 一步以上反杀：红车 b5 平 i5 新捉黑车 i9（黑卒 h9 挡住 f9 回吃，SEE 为正）。
        // 红车若吃 i9，黑车 a1 平 a0 将军，红帅只能上 e1，黑车 h3 吃 h1 红车将死；
        // f9 黑车封住 f0、d2 黑将封住 e2、h1 红车无法垫将。
        // 因此该目标应被两步连续将军反杀取消，整手判闲。
        let result = analysis("5r1pr/9/9/9/1R7/9/7r1/3k5/r6R1/4K4 w - - 0 1", "b5i5");
        assert_eq!(result.nature, MoveNature::Idle);
        assert!(result.chases.is_empty());
    }

    #[test]
    fn forced_checking_mate_finds_two_move_mate_but_not_one() {
        let position =
            parse_xiangqi_fen("5r1pr/9/9/9/9/9/7r1/3k5/r6R1/4K4 b - - 0 1").expect("测试 FEN 合法");

        let mut budget = MAX_REFUTATION_NODES;
        assert!(
            forced_checking_mate(position.board(), Color::Black, 2, &mut budget),
            "黑方应存在两步连续将军的强制杀"
        );

        let mut budget = MAX_REFUTATION_NODES;
        assert!(
            !forced_checking_mate(position.board(), Color::Black, 1, &mut budget),
            "同一局面没有一步将死，不得误报"
        );

        let no_f0_cover =
            parse_xiangqi_fen("5r1p1/9/9/9/9/9/9/3k5/r6R1/4K4 b - - 0 1").expect("测试 FEN 合法");
        let mut budget = MAX_REFUTATION_NODES;
        assert!(
            !forced_checking_mate(no_f0_cover.board(), Color::Black, 2, &mut budget),
            "抽掉 h3 与 i9 黑车后应判非强制杀"
        );

        let mut budget = 0;
        assert!(
            !forced_checking_mate(position.board(), Color::Black, 2, &mut budget),
            "节点预算耗尽必须回退为未反杀，不得误取消捉"
        );
    }

    #[test]
    fn chase_refuted_by_immediate_mate_is_idle() {
        // 红马 c1 跳到 b3，新捉无根黑马 a5（马四进三是得子），若只看 SEE 应为捉；
        // 但红马吃掉 a5 后，黑车 h4 平到 d4 即成一步将死（红帅 d0 被己方双相堵住
        // c0/e0，红马 a5 也无法垫将），故 24.3 判该目标无效，整手回退为闲。
        let result = analysis("4k4/9/9/9/n8/7r1/9/9/2N6/2bKb4 w - - 0 1", "c1b3");
        assert_eq!(result.nature, MoveNature::Idle);
        assert!(result.chases.is_empty());
    }

    // ===== 红队审计：自毙 / 献兼捉 / 多步将军得子 / 杀与反杀边界 =====

    #[test]
    fn self_block_chase_is_idle() {
        // 自毙/自我阻塞：FEN 3kr4/9/9/9/4R4/3n5/9/9/9/4K4 w。
        // 红车 e5、黑车 e9、黑马 d4、红帅 e0。红车 e5 平 e4 后表面可吃黑马 d4，
        // 但吃子使红车离线，黑车 e9 直照红帅（自我阻塞/自毙），SEE 判 0；
        // 对 e9 黑车则属「从捉到捉」。整手应判闲，不得累计成长捉判负。
        let result = analysis("3kr4/9/9/9/4R4/3n5/9/9/9/4K4 w - - 0 1", "e5e4");
        assert_eq!(result.nature, MoveNature::Idle);
        assert!(result.chases.is_empty());
    }

    #[test]
    fn sacrifice_with_chase_counts_as_chase() {
        // 献兼捉（26.4「兑(献)兼捉，按捉处理」）：
        // FEN 1r2k4/9/9/3n5/9/4P4/2N6/9/9/4K4 w，红马 c3、红兵 e4、黑马 d6、黑车 b9、黑将 e9。
        // 红马 c3 进 b5 后，黑车 b9 可白吃该马（送吃/献），同时红马 b5 捉无根黑马 d6；
        // 按献兼捉从重判「捉」，被捉子为无根黑马 d6，送吃的红马不得被 SEE 当作得子。
        let result = analysis("1r2k4/9/9/3n5/9/4P4/2N6/9/9/4K4 w - - 0 1", "c3b5");
        assert_eq!(result.nature, MoveNature::Chase);
        assert_eq!(result.chases, vec![target("d6", PieceKind::Horse, false)]);
    }

    #[test]
    fn multi_step_check_gaining_material_stays_check() {
        // 多步将军得子：FEN 4k4/9/9/9/9/9/9/9/9/Kn2R4 b，红车 e0 正将军黑将 e9，
        // 黑马 b0 位于红底线。红车 d0/e0 往返既将军，又沿底线威胁黑马 b0（得子），
        // 但「将优先于捉/杀」（26.4），每手仍定性为将，不额外累计捉或杀。
        let mut position =
            parse_xiangqi_fen("4k4/9/9/9/9/9/9/9/9/Kn2R4 b - - 0 1").expect("测试 FEN 合法");
        for (idx, text) in ["e9d9", "e0d0", "d9e9", "d0e0"].into_iter().enumerate() {
            let mv = mv(text);
            let result = analyze_move(&position, mv).expect("循环着法合法");
            if idx % 2 == 1 {
                assert_eq!(result.nature, MoveNature::Check, "{text} 应为将军");
                assert!(result.chases.is_empty(), "{text} 将军时不得记录捉子");
            }
            position.make_move(mv).expect("合法");
        }
    }

    #[test]
    fn stalemate_candidate_is_mate_threat() {
        // 困毙候选（24.2；本版按 spec 将困毙视同杀）：
        // FEN 4k4/3P5/5P3/9/9/9/9/9/9/3K5 w，红兵 d8 控 d9/e8、红兵 f7 控 f8/g7，黑将 e9。
        // 红兵 f7 进 f8 后黑将 d9/f9/e8 全被控且未被将军，构成困毙；
        // has_one_move_mate 应把该候选识别为一步杀，红帅 d0 进 d1 即判杀。
        let position = parse_xiangqi_fen("4k4/3P5/5P3/9/9/9/9/9/9/3K5 w - - 0 1").expect("fen");
        assert!(has_one_move_mate(
            position.board(),
            Color::Black,
            &[mv("f7f8")]
        ));
        let result = analyze_move(&position, mv("d0d1")).expect("合法");
        assert_eq!(result.nature, MoveNature::MateThreat);
    }

    #[test]
    fn king_capture_candidate_is_not_mate() {
        // 防御逻辑：候选着法若落到对方将/帅所在格（正常合法局面不会出现），
        // 不得被当作一步杀。FEN 4k4/9/9/9/9/9/9/9/9/K3R4 w，红车 e0 可「吃」黑将 e9。
        let position = parse_xiangqi_fen("4k4/9/9/9/9/9/9/9/9/K3R4 w - - 0 1").expect("fen");
        assert!(!has_one_move_mate(
            position.board(),
            Color::Black,
            &[mv("e0e9")]
        ));
    }

    #[test]
    fn refutation_requires_real_mate() {
        // 反杀校验只取消真正会被一步将死的捉（24.3）。
        // 真实反杀：FEN 4k4/9/9/9/n8/7r1/9/9/2N6/2bKb4 w，红马 c1 进 b3 捉无根黑马 a5，
        // 但红马吃 a5 后黑车 h4 平 d4 一步将死红帅（c0/e0 被己方相堵、马 a5 无法垫），
        // refuted_by_forced_mate 返回真，整手回退为闲。
        let mut mate = parse_xiangqi_fen("4k4/9/9/9/n8/7r1/9/9/2N6/2bKb4 w - - 0 1").expect("fen");
        mate.make_move(mv("c1b3")).expect("合法");
        assert!(refuted_by_forced_mate(
            mate.board(),
            Color::Red,
            Color::Black,
            sq("a5")
        ));

        // 可解将军不取消：FEN 3k5/9/9/9/n8/7r1/9/9/2N6/4K4 w，红帅 e0 有 f0 逃生格，
        // 黑车 h4 平 e4 仅是将军而非将死，故该捉仍成立（反杀校验返回假，整手判捉）。
        let mut escapable =
            parse_xiangqi_fen("3k5/9/9/9/n8/7r1/9/9/2N6/4K4 w - - 0 1").expect("fen");
        escapable.make_move(mv("c1b3")).expect("合法");
        assert!(!refuted_by_forced_mate(
            escapable.board(),
            Color::Red,
            Color::Black,
            sq("a5")
        ));
        let result = analysis("3k5/9/9/9/n8/7r1/9/9/2N6/4K4 w - - 0 1", "c1b3");
        assert_eq!(result.nature, MoveNature::Chase);
        assert_eq!(result.chases, vec![target("a5", PieceKind::Horse, false)]);
    }

    #[test]
    fn ordinary_chase_position_remains_chase() {
        // 原有长捉测试局面：红车 e4 平到 g4 新捉无根黑马 g5，不应被误判为杀。
        let result = analysis("3k5/9/9/9/6n2/4R4/9/9/9/K8 w - - 0 1", "e4g4");
        assert_eq!(result.nature, MoveNature::Chase);
        assert_eq!(result.chases, vec![target("g5", PieceKind::Horse, false)]);
    }
}
