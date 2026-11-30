//! 对局可靠性门禁：随机对局的状态一致性、棋谱往返、长将/限着与终局声明清理。
//!
//! 全部用例使用确定性 xorshift 随机数，不依赖外部二进制或网络。

use xq_core::{Color, DrawReason, ForfeitReason, Move, Position, Status, parse_xiangqi_fen};
use xq_session::{GameRecord, GameSession, SessionError};

/// 随机对局数量。
const GAME_COUNT: usize = 100;
/// 单局最大半步数，避免偶然的长局拖慢测试。
const MAX_PLIES: usize = 300;
/// 长限着构造的目标半步数。
const QUIET_PLIES: usize = 120;

/// 确定性 xorshift64 随机数发生器。
struct XorShift64(u64);

impl XorShift64 {
    fn new(seed: u64) -> Self {
        // 种子不能为 0，否则状态永远停在 0。
        Self(seed | 1)
    }

    fn next_u64(&mut self) -> u64 {
        let mut value = self.0;
        value ^= value << 13;
        value ^= value >> 7;
        value ^= value << 17;
        self.0 = value;
        value
    }

    fn below(&mut self, upper: usize) -> usize {
        assert!(upper > 0, "随机上界必须为正");
        (self.next_u64() % upper as u64) as usize
    }
}

/// 校验会话状态与其当前局面自洽，并返回本次查询到的状态。
fn check_position_status_consistency(session: &GameSession) -> Status {
    let status = session.status();
    let position = session.position();
    let base = position.status();

    assert_eq!(session.fen(), position.to_fen(), "会话 FEN 应与局面一致");

    if base.is_over() {
        // 棋盘本身分出的胜负必须优先于会话层的重复/限着裁决。
        assert_eq!(
            status, base,
            "终局局面 {base:?} 与会话状态 {status:?} 不一致"
        );
        return status;
    }

    assert!(
        !matches!(status, Status::Checkmate { .. } | Status::Stalemate { .. }),
        "未终局局面不得被会话判成将死/困毙：{status:?}"
    );
    if status == Status::Check {
        assert!(position.is_in_check(), "会话判将军时局面必须确实被将军");
    }
    if status == Status::Ongoing {
        assert!(!position.is_in_check(), "会话判进行中时局面不得处于将军");
    }
    status
}

/// 终局后的语义必须稳定，且不得继续落子。
fn check_terminal_semantics(session: &mut GameSession) {
    let status = session.status();
    assert_eq!(status, session.status(), "重复查询终局状态必须一致");
    if !status.is_over() {
        return;
    }

    let position = session.position();
    match status {
        Status::Checkmate { winner } | Status::Stalemate { winner } => {
            assert!(
                position.legal_moves().is_empty(),
                "将死/困毙局面不得还有合法着法"
            );
            assert_eq!(
                winner,
                position.side_to_move().opposite(),
                "胜方应为当前走子方的对手"
            );
        }
        Status::Draw { .. } | Status::Forfeit { .. } => {}
        Status::Ongoing | Status::Check => unreachable!("is_over() 已排除这两个状态"),
    }

    let cursor = session.cursor();
    let position = session.position();
    let probe = "a0a1".parse::<Move>().expect("坐标格式合法");
    let result = session.play(probe);
    assert!(
        matches!(result, Err(SessionError::GameOver)),
        "终局后继续落子必须返回 GameOver，实际为 {result:?}"
    );
    assert_eq!(session.cursor(), cursor, "终局后失败的落子不得改变游标");
    assert_eq!(session.position(), position, "终局后失败的落子不得改变局面");
}

/// 从标准开局随机走子，返回走完后的会话。
fn random_game(seed: u64) -> GameSession {
    let mut session = GameSession::new(Position::startpos());
    let mut rng = XorShift64::new(seed);
    let mut status = session.status();

    for _ in 0..MAX_PLIES {
        if status.is_over() {
            break;
        }
        let legal = session.position().legal_moves();
        assert!(!legal.is_empty(), "非终局局面必须存在合法着法");
        let mv = legal[rng.below(legal.len())];
        session
            .play(mv)
            .unwrap_or_else(|err| panic!("随机合法着法 {mv} 被拒绝：{err}"));
        status = check_position_status_consistency(&session);
    }

    check_terminal_semantics(&mut session);
    session
}

/// 任意文本输入不得导致解析器 panic；错误必须是可读 `Err`。
#[test]
fn malformed_inputs_never_panic() {
    let mut rng = XorShift64::new(0x5EED_1234);
    for _ in 0..1_000 {
        let len = rng.below(160);
        let text: String = (0..len)
            .map(|_| char::from(32 + rng.below(95) as u8))
            .collect();
        let _ = GameRecord::import_text(&text);
        let _ = parse_xiangqi_fen(&text);
        let _ = text.parse::<Move>();
    }
}

#[test]
fn random_games_are_consistent_and_roundtrip() {
    let mut records = Vec::with_capacity(GAME_COUNT);

    for seed in 1..=GAME_COUNT as u64 {
        let session = random_game(seed);
        let record = session.to_record();

        let text = record.export_text();
        let imported = GameRecord::import_text(&text)
            .unwrap_or_else(|err| panic!("第 {seed} 局棋谱无法导入：{err}"));
        assert_eq!(
            imported.export_text(),
            text,
            "第 {seed} 局导出→导入→导出文本必须完全一致"
        );
        assert!(
            text.contains("[Result \""),
            "第 {seed} 局导出文本必须包含 Result 头字段"
        );

        records.push(record);
    }

    for record in records.iter().take(20) {
        let json = record.to_json().expect("棋谱应可序列化为 JSON");
        let restored = GameRecord::from_json(&json).expect("裸 JSON 必须可反序列化");
        assert_eq!(&restored, record, "JSON 往返必须保持棋谱完全相等");
    }
}

/// 长限着用例的初始局面：黑方完整底线，红方双车与帅分列两侧。
const LONG_QUIET_FEN: &str = "rnbakabnr/9/9/9/9/9/1P7/9/9/R2K4R w - - 0 1";

fn push_move(position: &mut Position, record: &mut GameRecord, text: &str) {
    let mv = text.parse::<Move>().expect("长序列着法坐标合法");
    position.make_move(mv).expect("长序列着法必须合法");
    record.push(mv);
}

/// 构造 120 个半步无吃子的长序列。
///
/// 六十回合规则由 [`Position::status`] 统一判定（同时覆盖吃子与兵/卒移动），
/// 会话层直接采用该结果；三次重复局面在装载时不拦截。
fn long_quiet_session() -> GameSession {
    let initial = parse_xiangqi_fen(LONG_QUIET_FEN).expect("长限着初始 FEN 必须合法");
    let mut position = initial;
    let mut record = GameRecord::new(initial);

    // 红方先行：红车与黑将各走一个来回，形成 120 个无吃子、无兵动的半步。
    let cycle = ["a0a1", "e9e8", "a1a0", "e8e9"];
    while record.moves.len() < QUIET_PLIES {
        for text in cycle {
            if record.moves.len() == QUIET_PLIES {
                break;
            }
            push_move(&mut position, &mut record, text);
        }
    }
    assert_eq!(record.moves.len(), QUIET_PLIES);

    GameSession::from_record(record).expect("长棋谱必须可恢复")
}

#[test]
fn sixty_move_rule_draws_after_120_quiet_plies() {
    let session = long_quiet_session();

    assert_eq!(session.cursor(), QUIET_PLIES, "应恰好走满 120 个半步");
    assert_eq!(
        session.status(),
        Status::Draw {
            reason: DrawReason::SixtyMoveRule
        },
        "连续 120 个半步无吃子应判和"
    );

    let initial = parse_xiangqi_fen(LONG_QUIET_FEN).expect("FEN 合法");
    assert_eq!(
        session.position().board().pieces().count(),
        initial.board().pieces().count(),
        "长序列中不得发生吃子"
    );
}

#[test]
fn declared_outcomes_do_not_leak_across_undo_replay_or_restart() {
    let mut session = GameSession::new(Position::startpos());
    for text in ["a3a4", "a9a8", "b2b3"] {
        session
            .play(text.parse::<Move>().expect("着法可解析"))
            .expect("着法合法");
    }

    assert!(session.resign(Color::Red));
    assert!(matches!(
        session.status(),
        Status::Forfeit {
            winner: Color::Black,
            reason: ForfeitReason::Resignation
        }
    ));
    assert_eq!(session.record().result.as_deref(), Some("0-1"));

    // 复盘到中间位置时不得沿用终局声明。
    session.first().expect("回到起点");
    assert_eq!(session.status(), Status::Ongoing);
    assert!(!session.status().is_over());
    session.goto(1).expect("跳转合法");
    assert_eq!(session.status(), Status::Ongoing);
    session.last().expect("跳到末尾");
    assert!(matches!(session.status(), Status::Forfeit { .. }));

    // 悔棋必须清除认输结果。
    assert!(session.undo());
    assert_eq!(session.declared_outcome(), None);
    assert_eq!(session.record().result, None);
    assert!(!session.status().is_over());
    assert!(
        !session.export_text().contains("[Result \"0-1\"]"),
        "悔棋后导出不得残留认输结果"
    );

    // 重开是全新会话，不继承任何声明。
    let restarted = GameSession::new(Position::startpos());
    assert_eq!(restarted.declared_outcome(), None);
    assert_eq!(restarted.status(), Status::Ongoing);

    // 超时声明同样不应在复盘或悔棋后残留。
    let mut timed = GameSession::new(Position::startpos());
    timed
        .play("a3a4".parse::<Move>().expect("着法可解析"))
        .expect("着法合法");
    assert!(timed.declare_timeout(Color::Black));
    assert!(matches!(
        timed.status(),
        Status::Forfeit {
            reason: ForfeitReason::Timeout,
            ..
        }
    ));

    timed.step_back();
    assert_eq!(timed.status(), Status::Ongoing);
    timed.step_forward();
    assert!(matches!(timed.status(), Status::Forfeit { .. }));

    assert!(timed.undo());
    assert_eq!(timed.declared_outcome(), None);
    assert_eq!(timed.record().result, None);
    assert!(!timed.status().is_over());
}
