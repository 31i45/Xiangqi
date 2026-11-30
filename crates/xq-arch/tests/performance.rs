//! 性能门禁：着法生成、状态查询与棋谱导出在宽松上限内完成。
//!
//! 阈值刻意放宽，避免 CI 抖动；注释中给出本机实测依据。

use std::hint::black_box;
use std::time::{Duration, Instant};

use xq_core::{Move, Position, parse_xiangqi_fen};
use xq_session::{GameRecord, GameSession, notation};

/// 合法着法生成的目标调用次数。
const LEGAL_MOVE_CALLS: usize = 5000;
/// 长棋谱的半步数。
const LONG_GAME_PLIES: usize = 500;
/// 状态查询次数。
const STATUS_QUERIES: usize = 1000;
/// 导出类调用次数。
const EXPORT_CALLS: usize = 50;

/// 确定性 xorshift64，仅用于生成固定中局。
struct XorShift64(u64);

impl XorShift64 {
    fn new(seed: u64) -> Self {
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

/// 由标准开局确定性随机走子得到的中局局面（再经 FEN 往返，确保是真实 FEN）。
fn midgame_positions() -> Vec<Position> {
    let mut positions = vec![Position::startpos()];
    for seed in [0xA11CE_u64, 0xB0B_u64, 0xC0FFEE_u64] {
        let mut position = Position::startpos();
        let mut rng = XorShift64::new(seed);
        for _ in 0..40 {
            let legal = position.legal_moves();
            if legal.is_empty() {
                break;
            }
            position
                .make_move(legal[rng.below(legal.len())])
                .expect("随机挑选的合法着法必须可落子");
        }
        if !position.legal_moves().is_empty() {
            positions.push(parse_xiangqi_fen(&position.to_fen()).expect("自身 FEN 应可解析"));
        }
    }
    positions
}

#[test]
fn legal_move_generation_stays_within_budget() {
    let positions = midgame_positions();
    assert!(positions.len() >= 3, "应准备若干中局局面");

    let start = Instant::now();
    let mut generated = 0usize;
    while generated < LEGAL_MOVE_CALLS {
        for position in &positions {
            black_box(position.legal_moves());
            generated += 1;
            if generated == LEGAL_MOVE_CALLS {
                break;
            }
        }
    }
    let elapsed = start.elapsed();

    // 本机 debug 实测远低于 1 秒；3 秒用于抵御 CI 抖动。
    assert!(
        elapsed < Duration::from_secs(3),
        "{LEGAL_MOVE_CALLS} 次合法着法生成耗时 {elapsed:?}，超过 3s"
    );
}

/// 构造 500 半步的静默循环棋谱：红车 a0↔a1，黑将 e9↔e8。
fn long_cycle_record() -> GameRecord {
    let initial =
        parse_xiangqi_fen("4k4/9/9/9/9/9/9/9/9/R2K5 w - - 0 1").expect("长棋谱初始 FEN 合法");
    let mut record = GameRecord::new(initial);
    let mut position = initial;
    let cycle = ["a0a1", "e9e8", "a1a0", "e8e9"];

    while record.moves.len() < LONG_GAME_PLIES {
        for text in cycle {
            let mv = text.parse::<Move>().expect("循环着法坐标合法");
            position.make_move(mv).expect("循环着法必须合法");
            record.push(mv);
            if record.moves.len() == LONG_GAME_PLIES {
                break;
            }
        }
    }

    record
}

#[test]
fn session_status_queries_stay_within_budget() {
    let record = long_cycle_record();
    let session = GameSession::from_record(record).expect("长棋谱必须可恢复");
    assert_eq!(session.cursor(), LONG_GAME_PLIES);

    let start = Instant::now();
    for _ in 0..STATUS_QUERIES {
        black_box(session.status());
    }
    let elapsed = start.elapsed();

    // 本机 debug 实测约数十毫秒；1 秒用于抵御 CI 抖动。
    assert!(
        elapsed < Duration::from_secs(1),
        "{STATUS_QUERIES} 次 status() 耗时 {elapsed:?}，超过 1s"
    );
}

#[test]
fn notation_export_stays_within_budget() {
    let record = long_cycle_record();

    let start = Instant::now();
    for _ in 0..EXPORT_CALLS {
        black_box(notation::chinese_record_lines(&record).expect("长棋谱应可生成中文记谱"));
    }
    let chinese = start.elapsed();
    assert!(
        chinese < Duration::from_secs(2),
        "{EXPORT_CALLS} 次中文记谱耗时 {chinese:?}，超过 2s"
    );

    let start = Instant::now();
    for _ in 0..EXPORT_CALLS {
        black_box(record.export_text());
    }
    let export = start.elapsed();
    assert!(
        export < Duration::from_secs(2),
        "{EXPORT_CALLS} 次 export_text() 耗时 {export:?}，超过 2s"
    );
}
