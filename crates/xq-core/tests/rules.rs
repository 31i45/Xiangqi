//! 规则引擎集成测试：走子生成、将军/将死/困毙、落子与 FEN。

use std::collections::BTreeSet;

use xq_core::{
    Board, Color, DrawReason, EMPTY_FEN, FenError, Move, MoveError, Piece, PieceKind, Position,
    START_FEN, Square, Status, find_king, parse_xiangqi_fen, pseudo_legal_moves,
};

fn sq(text: &str) -> Square {
    text.parse().expect("测试坐标合法")
}

fn mv(from: &str, to: &str) -> Move {
    Move::new(sq(from), sq(to))
}

fn set(squares: &[&str]) -> BTreeSet<Square> {
    squares.iter().map(|text| sq(text)).collect()
}

fn board_with(pieces: &[(&str, Color, PieceKind)]) -> Board {
    let mut board = Board::empty();
    for (square, color, kind) in pieces {
        board.set(sq(square), Some(Piece::new(*color, *kind)));
    }
    board
}

fn destinations(board: &Board, side: Color, from: Square) -> BTreeSet<Square> {
    pseudo_legal_moves(board, side)
        .into_iter()
        .filter(|mv| mv.from == from)
        .map(|mv| mv.to)
        .collect()
}

#[test]
fn opening_has_expected_move_count_and_status() {
    let position = Position::startpos();
    assert_eq!(position.legal_moves().len(), 44);
    assert!(!position.is_in_check());
    assert_eq!(position.status(), Status::Ongoing);
    assert_eq!(position.side_to_move(), Color::Red);
    assert_eq!(position.to_fen(), START_FEN);
    assert_eq!(find_king(position.board(), Color::Red), Some(sq("e0")));
}

#[test]
fn opening_piece_moves_are_geometrically_correct() {
    let board = Board::startpos();
    let moves = pseudo_legal_moves(&board, Color::Red);
    assert_eq!(
        moves
            .iter()
            .filter(|mv| mv.from == sq("b0"))
            .map(|mv| mv.to)
            .collect::<BTreeSet<_>>(),
        set(&["a2", "c2"])
    );
    assert_eq!(
        destinations(&board, Color::Red, sq("c0")),
        set(&["a2", "e2"])
    );
    assert_eq!(
        destinations(&board, Color::Red, sq("b2")),
        set(&[
            "a2", "c2", "d2", "e2", "f2", "g2", "b1", "b3", "b4", "b5", "b6", "b9"
        ])
    );
    assert_eq!(destinations(&board, Color::Red, sq("e0")), set(&["e1"]));
    // 开局底线车被己方马横向挡住，但沿线仍可走到 a1、a2（a3 己方兵阻挡）。
    assert_eq!(
        destinations(&board, Color::Red, sq("a0")),
        set(&["a1", "a2"])
    );
}

#[test]
fn horse_leg_can_be_blocked() {
    let board = board_with(&[
        ("e0", Color::Red, PieceKind::King),
        ("e9", Color::Black, PieceKind::King),
        ("e4", Color::Red, PieceKind::Horse),
        ("e5", Color::Red, PieceKind::Pawn),
    ]);
    assert_eq!(
        destinations(&board, Color::Red, sq("e4")),
        set(&["g5", "c5", "g3", "c3", "f2", "d2"])
    );
}

#[test]
fn elephant_eye_can_be_blocked() {
    let board = board_with(&[
        ("e0", Color::Red, PieceKind::King),
        ("e9", Color::Black, PieceKind::King),
        ("c0", Color::Red, PieceKind::Elephant),
        ("b1", Color::Red, PieceKind::Pawn),
    ]);
    assert_eq!(destinations(&board, Color::Red, sq("c0")), set(&["e2"]));
}

#[test]
fn elephant_cannot_cross_the_river() {
    let board = board_with(&[
        ("e0", Color::Red, PieceKind::King),
        ("e9", Color::Black, PieceKind::King),
        ("c4", Color::Red, PieceKind::Elephant),
    ]);
    assert_eq!(
        destinations(&board, Color::Red, sq("c4")),
        set(&["a2", "e2"])
    );

    let board = board_with(&[
        ("e0", Color::Red, PieceKind::King),
        ("e9", Color::Black, PieceKind::King),
        ("c5", Color::Black, PieceKind::Elephant),
    ]);
    assert_eq!(
        destinations(&board, Color::Black, sq("c5")),
        set(&["a7", "e7"])
    );
}

#[test]
fn advisors_and_kings_stay_inside_the_palace() {
    let board = board_with(&[
        ("e0", Color::Red, PieceKind::King),
        ("e9", Color::Black, PieceKind::King),
        ("d2", Color::Red, PieceKind::Advisor),
    ]);
    assert_eq!(destinations(&board, Color::Red, sq("d2")), set(&["e1"]));

    let board = board_with(&[
        ("d0", Color::Red, PieceKind::King),
        ("e9", Color::Black, PieceKind::King),
    ]);
    assert_eq!(
        destinations(&board, Color::Red, sq("d0")),
        set(&["e0", "d1"])
    );

    let board = board_with(&[
        ("e0", Color::Red, PieceKind::King),
        ("d9", Color::Black, PieceKind::King),
    ]);
    assert_eq!(
        destinations(&board, Color::Black, sq("d9")),
        set(&["e9", "d8"])
    );
}

#[test]
fn cannon_needs_one_screen_to_capture() {
    let no_screen = board_with(&[
        ("e0", Color::Red, PieceKind::King),
        ("e9", Color::Black, PieceKind::King),
        ("a0", Color::Red, PieceKind::Cannon),
        ("a5", Color::Black, PieceKind::Horse),
    ]);
    assert_eq!(
        destinations(&no_screen, Color::Red, sq("a0")),
        set(&["a1", "a2", "a3", "a4", "b0", "c0", "d0"])
    );

    let one_screen = board_with(&[
        ("e0", Color::Red, PieceKind::King),
        ("e9", Color::Black, PieceKind::King),
        ("a0", Color::Red, PieceKind::Cannon),
        ("a2", Color::Black, PieceKind::Pawn),
        ("a5", Color::Black, PieceKind::Horse),
    ]);
    assert_eq!(
        destinations(&one_screen, Color::Red, sq("a0")),
        set(&["a1", "a5", "b0", "c0", "d0"])
    );

    // 炮架之后的第一个棋子若是己方，则不能吃。
    let own_target = board_with(&[
        ("e0", Color::Red, PieceKind::King),
        ("e9", Color::Black, PieceKind::King),
        ("a0", Color::Red, PieceKind::Cannon),
        ("a2", Color::Black, PieceKind::Pawn),
        ("a5", Color::Red, PieceKind::Horse),
    ]);
    assert_eq!(
        destinations(&own_target, Color::Red, sq("a0")),
        set(&["a1", "b0", "c0", "d0"])
    );

    // 炮架颜色不影响吃子：己方棋子也可充当炮架。
    let own_screen = board_with(&[
        ("e0", Color::Red, PieceKind::King),
        ("e9", Color::Black, PieceKind::King),
        ("a0", Color::Red, PieceKind::Cannon),
        ("a2", Color::Red, PieceKind::Pawn),
        ("a5", Color::Black, PieceKind::Horse),
    ]);
    assert_eq!(
        destinations(&own_screen, Color::Red, sq("a0")),
        set(&["a1", "a5", "b0", "c0", "d0"])
    );
}

#[test]
fn pawns_only_advance_and_gain_sideways_after_crossing() {
    let board = board_with(&[
        ("e0", Color::Red, PieceKind::King),
        ("e9", Color::Black, PieceKind::King),
        ("a3", Color::Red, PieceKind::Pawn),
    ]);
    assert_eq!(destinations(&board, Color::Red, sq("a3")), set(&["a4"]));

    let board = board_with(&[
        ("e0", Color::Red, PieceKind::King),
        ("e9", Color::Black, PieceKind::King),
        ("a5", Color::Red, PieceKind::Pawn),
    ]);
    assert_eq!(
        destinations(&board, Color::Red, sq("a5")),
        set(&["a6", "b5"])
    );
    assert!(!destinations(&board, Color::Red, sq("a5")).contains(&sq("a4")));

    let board = board_with(&[
        ("e0", Color::Red, PieceKind::King),
        ("e9", Color::Black, PieceKind::King),
        ("a6", Color::Black, PieceKind::Pawn),
    ]);
    assert_eq!(destinations(&board, Color::Black, sq("a6")), set(&["a5"]));

    let board = board_with(&[
        ("e0", Color::Red, PieceKind::King),
        ("e9", Color::Black, PieceKind::King),
        ("a4", Color::Black, PieceKind::Pawn),
    ]);
    assert_eq!(
        destinations(&board, Color::Black, sq("a4")),
        set(&["a3", "b4"])
    );
    assert!(!destinations(&board, Color::Black, sq("a4")).contains(&sq("a5")));
}

#[test]
fn flying_general_counts_as_check_and_can_be_blocked() {
    let position = parse_xiangqi_fen("4k4/9/9/9/9/9/9/9/9/R3K4 w - - 0 1").expect("合法 FEN");
    assert!(position.is_in_check());
    assert_eq!(position.status(), Status::Check);
    let moves = position.legal_moves();
    assert!(!moves.contains(&mv("e0", "e1")));
    assert!(moves.contains(&mv("e0", "d0")));
    assert!(moves.contains(&mv("e0", "f0")));

    let mut position = parse_xiangqi_fen("4k4/9/9/9/9/9/9/9/3A5/R3K4 w - - 0 1").expect("合法 FEN");
    assert!(position.is_in_check());
    assert!(position.legal_moves().contains(&mv("d1", "e2")));
    position.make_move(mv("d1", "e2")).expect("挡将合法");
    assert!(!position.is_in_check());
    assert_eq!(position.status(), Status::Ongoing);
}

#[test]
fn pinned_piece_cannot_expose_its_king() {
    let position = parse_xiangqi_fen("3kr4/9/9/9/9/9/9/9/4R4/4K4 w - - 0 1").expect("合法 FEN");
    assert!(!position.is_in_check());
    let moves = position.legal_moves();
    assert!(!moves.contains(&mv("e1", "a1")));
    assert!(!moves.contains(&mv("e1", "e0")));
    assert!(moves.contains(&mv("e1", "e2")));
    assert!(moves.contains(&mv("e1", "e9")));
}

#[test]
fn cannon_check_requires_exactly_one_screen() {
    // 黑将 e9，黑卒 e7 作炮架，红炮 e1 沿 e 列隔一子将军。
    let position = parse_xiangqi_fen("4k4/9/4p4/9/9/9/9/9/4C4/4K4 b - - 0 1").expect("合法 FEN");
    assert!(position.is_in_check());
    assert_eq!(position.status(), Status::Check);

    let legal = position.legal_moves();
    let king_targets: BTreeSet<Square> = legal
        .iter()
        .filter(|mv| mv.from == sq("e9"))
        .map(|mv| mv.to)
        .collect();
    assert_eq!(king_targets, set(&["d9", "f9"]));
    // 卒 e7 前进后炮架仍在，仍被将军，不能解将。
    assert!(!legal.contains(&mv("e7", "e6")));
    // 将走到 e8 仍与炮之间隔着一个炮架。
    assert!(!legal.contains(&mv("e9", "e8")));
}

#[test]
fn flying_general_pins_advisor() {
    // 红仕 e1 是两将之间唯一挡子。
    let position = parse_xiangqi_fen("4k4/9/9/9/9/9/9/9/4A4/R3K4 w - - 0 1").expect("合法 FEN");
    assert!(!position.is_in_check());
    assert_eq!(position.status(), Status::Ongoing);

    // 仕的四个田字走法都合法，但走开后两将照面，应全部被过滤。
    assert_eq!(
        destinations(position.board(), Color::Red, sq("e1")),
        set(&["d0", "f0", "d2", "f2"])
    );
    let legal = position.legal_moves();
    assert!(legal.iter().all(|mv| mv.from != sq("e1")));

    // 红帅仍可横向移动离开 e 列。
    let king_targets: BTreeSet<Square> = legal
        .iter()
        .filter(|mv| mv.from == sq("e0"))
        .map(|mv| mv.to)
        .collect();
    assert_eq!(king_targets, set(&["d0", "f0"]));
}

#[test]
fn horse_and_pawn_give_check() {
    // 红马 d7 走日攻击 e9 的黑将，马腿 d8 为空。
    let horse_check = parse_xiangqi_fen("4k4/9/3N5/9/9/9/9/9/9/K8 b - - 0 1").expect("合法 FEN");
    assert!(horse_check.is_in_check());
    assert_eq!(horse_check.status(), Status::Check);
    assert!(!horse_check.legal_moves().is_empty());

    // 红兵 e8 向前一步即可吃黑将 e9。
    let pawn_check = parse_xiangqi_fen("4k4/4P4/9/9/9/9/9/9/9/K8 b - - 0 1").expect("合法 FEN");
    assert!(pawn_check.is_in_check());
    assert_eq!(pawn_check.status(), Status::Check);
    assert!(pawn_check.legal_moves().contains(&mv("e9", "e8")));
}

#[test]
fn check_can_be_answered_by_king_capture_or_block() {
    // 移将：红车 e1 沿 e 列将军，黑将横向移到 d9/f9 解将。
    let move_king = parse_xiangqi_fen("4k4/9/9/9/9/9/9/9/4R4/K8 b - - 0 1").expect("合法 FEN");
    assert!(move_king.is_in_check());
    assert!(move_king.legal_moves().contains(&mv("e9", "d9")));
    assert!(move_king.legal_moves().contains(&mv("e9", "f9")));
    assert!(!move_king.legal_moves().contains(&mv("e9", "e8")));

    // 吃掉将军子：红车 e8 贴身将军且无保护，黑将可直接吃掉。
    let capture_checker =
        parse_xiangqi_fen("4k4/4R4/9/9/9/9/9/9/9/K8 b - - 0 1").expect("合法 FEN");
    assert!(capture_checker.is_in_check());
    assert!(capture_checker.legal_moves().contains(&mv("e9", "e8")));

    // 挡将：黑车 a5 平移到 e5 挡住红车 e1 对 e9 的将军。
    let mut block = parse_xiangqi_fen("4k4/9/9/9/r8/9/9/9/4R4/K8 b - - 0 1").expect("合法 FEN");
    assert!(block.is_in_check());
    assert!(block.legal_moves().contains(&mv("a5", "e5")));
    block.make_move(mv("a5", "e5")).expect("挡将合法");
    assert!(!block.is_in_check());
    assert_eq!(block.status(), Status::Ongoing);
}

#[test]
fn status_accessors_match_each_state() {
    let ongoing = Position::startpos();
    assert_eq!(ongoing.status(), Status::Ongoing);
    assert!(!ongoing.status().is_over());
    assert_eq!(ongoing.status().winner(), None);

    let check = parse_xiangqi_fen("4k4/9/9/9/9/9/9/9/9/R3K4 w - - 0 1").expect("合法 FEN");
    assert_eq!(check.status(), Status::Check);
    assert!(!check.status().is_over());
    assert_eq!(check.status().winner(), None);

    let mate = parse_xiangqi_fen("R3k3R/9/9/9/9/9/9/4R4/9/4K4 b - - 0 1").expect("合法 FEN");
    assert_eq!(mate.status(), Status::Checkmate { winner: Color::Red });
    assert!(mate.status().is_over());
    assert_eq!(mate.status().winner(), Some(Color::Red));

    let stalemate = parse_xiangqi_fen("4k4/1N5N1/9/3N5/9/9/9/9/9/3K5 b - - 0 1").expect("合法 FEN");
    assert_eq!(stalemate.status(), Status::Stalemate { winner: Color::Red });
    assert!(stalemate.status().is_over());
    assert_eq!(stalemate.status().winner(), Some(Color::Red));

    let draw = parse_xiangqi_fen("4k4/9/9/9/9/9/9/9/9/3K5 w - - 0 1").expect("合法 FEN");
    assert_eq!(
        draw.status(),
        Status::Draw {
            reason: DrawReason::InsufficientMaterial
        }
    );
    assert!(draw.status().is_over());
    assert_eq!(draw.status().winner(), None);
}

#[test]
fn insufficient_material_is_a_draw() {
    let position = parse_xiangqi_fen("4k4/9/9/9/9/9/9/9/9/3K5 w - - 0 1").expect("合法 FEN");
    assert!(!position.is_in_check());
    assert!(position.is_insufficient_material());
    assert_eq!(
        position.status(),
        Status::Draw {
            reason: DrawReason::InsufficientMaterial
        }
    );

    // 只剩仕、相仍属于子力不足。
    let advisors = parse_xiangqi_fen("4k4/9/9/9/9/9/9/9/3AB4/3K5 w - - 0 1").expect("合法 FEN");
    assert!(advisors.is_insufficient_material());
}

#[test]
fn sixty_move_rule_draws_at_120_halfmoves() {
    let at_threshold = parse_xiangqi_fen("3k5/9/9/9/9/9/9/9/9/R3K4 w - - 120 1").expect("合法 FEN");
    assert!(!at_threshold.is_in_check());
    assert!(!at_threshold.is_insufficient_material());
    assert_eq!(
        at_threshold.status(),
        Status::Draw {
            reason: DrawReason::SixtyMoveRule
        }
    );

    let below = parse_xiangqi_fen("3k5/9/9/9/9/9/9/9/9/R3K4 w - - 119 1").expect("合法 FEN");
    assert_eq!(below.status(), Status::Ongoing);
}

#[test]
fn terminal_positions_take_priority_over_draw() {
    // 将死局面即使已到 120 半步，仍判将死。
    let mate = parse_xiangqi_fen("R3k3R/9/9/9/9/9/9/4R4/9/4K4 b - - 120 1").expect("合法 FEN");
    assert_eq!(mate.status(), Status::Checkmate { winner: Color::Red });

    // 困毙同样优先于自然限着。
    let stalemate =
        parse_xiangqi_fen("4k4/1N5N1/9/3N5/9/9/9/9/9/3K5 b - - 120 1").expect("合法 FEN");
    assert_eq!(stalemate.status(), Status::Stalemate { winner: Color::Red });
}

#[test]
fn checkmate_is_detected() {
    let position = parse_xiangqi_fen("R3k3R/9/9/9/9/9/9/4R4/9/4K4 b - - 0 1").expect("合法 FEN");
    assert!(position.is_in_check());
    assert!(position.legal_moves().is_empty());
    assert_eq!(position.status(), Status::Checkmate { winner: Color::Red });
    assert!(position.status().is_over());
    assert_eq!(position.status().winner(), Some(Color::Red));
}

#[test]
fn stalemate_is_detected_and_loses() {
    let position = parse_xiangqi_fen("4k4/1N5N1/9/3N5/9/9/9/9/9/3K5 b - - 0 1").expect("合法 FEN");
    assert!(!position.is_in_check());
    assert!(position.legal_moves().is_empty());
    assert_eq!(position.status(), Status::Stalemate { winner: Color::Red });
    assert!(position.status().is_over());
    assert_eq!(position.status().winner(), Some(Color::Red));
}

#[test]
fn make_move_switches_side_and_updates_counters() {
    let mut position = Position::startpos();
    assert_eq!(position.fullmove_number(), 1);
    assert_eq!(position.halfmove_clock(), 0);

    position.make_move(mv("b2", "b3")).expect("炮移动合法");
    assert_eq!(position.side_to_move(), Color::Black);
    assert_eq!(position.fullmove_number(), 1);
    assert_eq!(position.halfmove_clock(), 1);

    position.make_move(mv("a9", "a8")).expect("车移动合法");
    assert_eq!(position.side_to_move(), Color::Red);
    assert_eq!(position.fullmove_number(), 2);
    assert_eq!(position.halfmove_clock(), 2);

    // 自然限着只统计是否吃子；兵/卒移动不重置计数。
    let mut position = Position::startpos();
    position.make_move(mv("a3", "a4")).expect("兵移动合法");
    assert_eq!(position.halfmove_clock(), 1);

    let mut position = parse_xiangqi_fen("3k5/9/9/9/p8/9/9/9/9/R3K4 w - - 7 12").expect("合法 FEN");
    position.make_move(mv("a0", "a5")).expect("吃子合法");
    assert_eq!(position.halfmove_clock(), 0);
    assert_eq!(position.fullmove_number(), 12);
    assert_eq!(position.side_to_move(), Color::Black);
}

#[test]
fn make_move_rejects_invalid_moves_without_changing_position() {
    let mut position = Position::startpos();
    let before = position.to_fen();

    assert_eq!(position.make_move(mv("e4", "e5")), Err(MoveError::NoPiece));
    assert_eq!(
        position.make_move(mv("e9", "d9")),
        Err(MoveError::WrongSide)
    );
    assert_eq!(
        position.make_move(mv("e0", "d0")),
        Err(MoveError::CapturesOwnPiece)
    );
    assert_eq!(
        position.make_move(mv("a0", "a4")),
        Err(MoveError::IllegalMove)
    );

    assert_eq!(position.to_fen(), before);
    assert!(position.is_legal(mv("b2", "b3")));
    assert!(!position.is_legal(mv("a0", "a4")));

    // 走法本身符合棋子走法，但会让己方将帅被将军，同样属于非法着法。
    let mut pinned = parse_xiangqi_fen("3kr4/9/9/9/9/9/9/9/4R4/4K4 w - - 0 1").expect("合法 FEN");
    let before = pinned.to_fen();
    assert_eq!(
        pinned.make_move(mv("e1", "a1")),
        Err(MoveError::IllegalMove)
    );
    assert_eq!(pinned.to_fen(), before);
}

const ROUNDTRIP_FENS: [&str; 8] = [
    START_FEN,
    EMPTY_FEN,
    "4k4/9/9/9/9/9/9/9/9/4K4 w - - 0 1",
    "4k4/9/9/9/9/9/9/R8/9/4K4 w - - 0 1",
    "3kr4/9/9/9/9/9/9/9/4R4/4K4 w - - 0 1",
    "R3k3R/9/9/9/9/9/9/4R4/9/4K4 b - - 0 1",
    "4k4/1N5N1/9/3N5/9/9/9/9/9/3K5 b - - 0 1",
    "3k5/9/9/9/p8/9/9/9/9/R3K4 w - - 7 12",
];

#[test]
fn fen_roundtrips_including_side_and_counters() {
    for fen in ROUNDTRIP_FENS {
        let position = parse_xiangqi_fen(fen).expect("合法 FEN");
        assert_eq!(position.to_fen(), fen);
    }

    assert_eq!(
        parse_xiangqi_fen("9/9/9/9/9/9/9/9/9/9")
            .expect("只有棋盘段")
            .to_fen(),
        EMPTY_FEN
    );
    assert_eq!(
        parse_xiangqi_fen("9/9/9/9/9/9/9/9/9/9 b")
            .expect("只有棋盘段与走子方")
            .to_fen(),
        "9/9/9/9/9/9/9/9/9/9 b - - 0 1"
    );
    let position = parse_xiangqi_fen("9/9/9/9/9/9/9/9/9/9 w - - 3 8").expect("完整 FEN");
    assert_eq!(position.side_to_move(), Color::Red);
    assert_eq!(position.halfmove_clock(), 3);
    assert_eq!(position.fullmove_number(), 8);
}

#[test]
fn fen_rejects_invalid_side_and_counters() {
    assert_eq!(
        parse_xiangqi_fen("9/9/9/9/9/9/9/9/9/9 x - - 0 1"),
        Err(FenError::InvalidSide { ch: 'x' })
    );
    assert_eq!(
        parse_xiangqi_fen("9/9/9/9/9/9/9/9/9/9 w - - x 1"),
        Err(FenError::InvalidCounter {
            value: "x".to_string()
        })
    );
    assert_eq!(
        parse_xiangqi_fen("9/9/9/9/9/9/9/9/9/9 w - - 0 -1"),
        Err(FenError::InvalidCounter {
            value: "-1".to_string()
        })
    );
}

fn perft(position: &Position, depth: u32) -> u64 {
    if depth == 0 {
        return 1;
    }
    let mut nodes = 0;
    for mv in position.legal_moves() {
        let mut next = *position;
        if next.make_move(mv).is_ok() {
            nodes += perft(&next, depth - 1);
        }
    }
    nodes
}

#[test]
fn perft_from_start_position() {
    let position = Position::startpos();
    assert_eq!(perft(&position, 1), 44);
    assert_eq!(perft(&position, 2), 1_920);
    assert_eq!(perft(&position, 3), 79_666);
}
