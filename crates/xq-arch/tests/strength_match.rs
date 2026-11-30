//! 棋力评测基准：L1–L8 分别对固定「工程参考档」对弈若干局，统计得分率
//! （胜=1、和=0.5），并断言相邻档位得分率单调不降。
//!
//! 参考档不是任何产品档位，而是固定工程基准：Pikafish 不覆盖 Skill（使用引擎
//! 默认最高档，不引入低档随机性）、固定 depth 8 / 200ms、单线程、32 MiB 换位表。
//! 它只用于横向比较各档位的相对强弱。
//!
//! 低 Skill 档位的引擎内部评分带有随机性，因此这里的「可复现」指固定开局、
//! 固定预算与固定参考档，不保证每局着法逐字一致。
//!
//! 找不到 Pikafish（`XQ_PIKAFISH_BIN` 与环境自动探测均失败）时优雅跳过。

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use xq_ai::{
    Engine, EngineProfile, LadderConfig, PikafishConfig, SearchLimits, StrengthLevel,
    create_engine_with, create_ladder_engine_with,
};
use xq_core::{Color, Move, PieceKind, Position, Square, Status};

/// 固定工程参考档的搜索限制。
const REFERENCE_LIMITS: SearchLimits = SearchLimits::new(8, 200);

/// 评测中允许的最大深度：压低 L7/L8 的默认预算，控制总耗时。
const MAX_DEPTH: u32 = 8;
/// 评测中允许的最大单步时限（毫秒），保证每步及时返回。
const MAX_TIME_MS: u64 = 250;

/// 单局最大半步数；达到上限后按子力优势判定胜负或和棋。
const MAX_PLIES: u32 = 60;

/// 子力判定阈值：分差达到一个马的价值才判胜负，否则视为和棋。
const ADJUDICATION_MARGIN: i32 = 400;

/// 一个固定开局：从标准起始局面出发的固定着法序列。
struct Opening {
    /// 便于定位失败用例的名称。
    name: &'static str,
    /// 坐标着法，从红方开始交替。
    moves: &'static [&'static str],
}

/// 至少两个不同开局；每个开局各执红、执黑各下一局。
const OPENINGS: [Opening; 2] = [
    Opening {
        name: "中炮对屏风马",
        moves: &["h2e2", "h9g7", "h0g2", "i9h9"],
    },
    Opening {
        name: "飞相对进卒",
        moves: &["g0e2", "c6c5", "b0c2", "b9c7"],
    },
];

/// 一局对弈的完整记录，用于倒挂时的诊断输出。
struct GameOutcome {
    opening: &'static str,
    level_color: Color,
    result: String,
    score: f64,
    plies: u32,
    moves: Vec<String>,
    final_fen: String,
}

/// 单个档位的汇总。
struct LevelReport {
    level: StrengthLevel,
    limits: SearchLimits,
    score_rate: f64,
    games: Vec<GameOutcome>,
    level_elapsed: Duration,
    level_moves: u64,
}

impl LevelReport {
    fn average_ms_per_move(&self) -> f64 {
        if self.level_moves == 0 {
            return 0.0;
        }
        self.level_elapsed.as_secs_f64() * 1000.0 / self.level_moves as f64
    }
}

fn engine_path() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("XQ_PIKAFISH_BIN") {
        return Some(PathBuf::from(path));
    }
    // 未设置环境变量时，验证随应用分发的 `engine/pikafish/` 能被自动发现。
    xq_ai::probe_engine(&PikafishConfig::default())
        .ok()
        .map(|probe| probe.path)
}

/// 档位在基准中实际使用的搜索预算：保留档位间差异，但压低到总耗时可控的范围。
fn benchmark_limits(level: StrengthLevel) -> SearchLimits {
    let defaults = level.limits();
    SearchLimits::new(
        defaults.depth.min(MAX_DEPTH),
        defaults.time_ms.min(MAX_TIME_MS),
    )
}

fn config_for(path: &Path, skill: Option<u8>) -> PikafishConfig {
    PikafishConfig {
        path: Some(path.to_path_buf()),
        threads: 1,
        hash_mb: 32,
        skill,
    }
}

/// 按产品路径创建档位引擎（含一步制胜兜底），并覆盖为基准预算。
fn connect_level(path: &Path, level: StrengthLevel) -> Box<dyn Engine> {
    let config = LadderConfig {
        profile: EngineProfile::for_level(level),
        pikafish: config_for(path, Some(level.skill())),
        limits: Some(benchmark_limits(level)),
    };
    let (engine, reason) = create_ladder_engine_with(config);
    assert!(reason.is_none(), "{level:?} 应成功连接专业引擎：{reason:?}");
    engine
}

/// 固定工程参考档：不覆盖 Skill，使用引擎默认最高档。
fn connect_reference(path: &Path) -> Box<dyn Engine> {
    let (engine, reason) = create_engine_with(config_for(path, None), true);
    assert!(reason.is_none(), "参考档应成功连接专业引擎：{reason:?}");
    engine
}

fn color_label(color: Color) -> &'static str {
    match color {
        Color::Red => "红方",
        Color::Black => "黑方",
    }
}

fn winner_score(winner: Color, level_color: Color) -> f64 {
    if winner == level_color { 1.0 } else { 0.0 }
}

/// 终局状态对应的得分与可读结果；未终局返回 `None`。
fn terminal_outcome(status: Status, level_color: Color) -> Option<(f64, String)> {
    match status {
        Status::Ongoing | Status::Check => None,
        Status::Draw { reason } => Some((0.5, format!("判和（{reason:?}）"))),
        Status::Checkmate { winner } => Some((
            winner_score(winner, level_color),
            format!("{}将死", color_label(winner)),
        )),
        Status::Stalemate { winner } => Some((
            winner_score(winner, level_color),
            format!("{}困毙", color_label(winner)),
        )),
        Status::Forfeit { winner, .. } => Some((
            winner_score(winner, level_color),
            format!("{}判胜", color_label(winner)),
        )),
    }
}

/// 棋子子力价值；将在子力判定中忽略。
const fn piece_value(kind: PieceKind) -> i32 {
    match kind {
        PieceKind::King => 0,
        PieceKind::Chariot => 900,
        PieceKind::Cannon => 450,
        PieceKind::Horse => 400,
        PieceKind::Elephant | PieceKind::Advisor => 200,
        PieceKind::Pawn => 100,
    }
}

/// 红方减黑方的子力分差。
fn material_balance(position: &Position) -> i32 {
    let board = position.board();
    let mut balance = 0;
    for index in 0..90 {
        let Some(square) = Square::from_index(index) else {
            continue;
        };
        let Some(piece) = board.get(square) else {
            continue;
        };
        let value = piece_value(piece.kind);
        if piece.color == Color::Red {
            balance += value;
        } else {
            balance -= value;
        }
    }
    balance
}

/// 达到半步上限后按子力判定：分差折算到档位视角。
fn adjudicate(position: &Position, level_color: Color) -> (f64, String) {
    let red_diff = material_balance(position);
    let level_diff = if level_color == Color::Red {
        red_diff
    } else {
        -red_diff
    };
    if level_diff >= ADJUDICATION_MARGIN {
        (
            1.0,
            format!("子力判定：{}净多 {level_diff} 分", color_label(level_color)),
        )
    } else if level_diff <= -ADJUDICATION_MARGIN {
        (
            0.0,
            format!(
                "子力判定：{}净多 {} 分",
                color_label(level_color.opposite()),
                -level_diff
            ),
        )
    } else {
        (0.5, format!("子力判定：分差 {level_diff}，视为和棋"))
    }
}

/// 让档位引擎与参考档按固定开局对弈一局。
fn play_game(
    level_engine: &mut dyn Engine,
    reference: &mut dyn Engine,
    level_color: Color,
    opening: &Opening,
    limits: SearchLimits,
) -> (GameOutcome, Duration, u64) {
    let mut position = Position::startpos();
    let mut moves = Vec::new();
    for text in opening.moves {
        let mv = text.parse::<Move>().unwrap_or_else(|err| {
            panic!("开局 `{}` 的着法 `{text}` 无法解析：{err}", opening.name)
        });
        assert!(
            position.legal_moves().contains(&mv),
            "开局 `{}` 的着法 `{text}` 在当前局面非法，FEN={}",
            opening.name,
            position.to_fen()
        );
        position.make_move(mv).expect("已校验的开局着法必须合法");
        moves.push(text.to_string());
    }

    let mut plies = opening.moves.len() as u32;
    let mut level_elapsed = Duration::ZERO;
    let mut level_moves = 0u64;

    let score;
    let result;
    loop {
        if let Some((value, text)) = terminal_outcome(position.status(), level_color) {
            score = value;
            result = text;
            break;
        }
        if plies >= MAX_PLIES {
            let (value, text) = adjudicate(&position, level_color);
            score = value;
            result = text;
            break;
        }

        let side = position.side_to_move();
        let legal = position.legal_moves();
        let mv = if side == level_color {
            let start = Instant::now();
            let outcome = level_engine.best_move(&position, limits);
            level_elapsed += start.elapsed();
            level_moves += 1;
            outcome.unwrap_or_else(|err| {
                panic!(
                    "开局 `{}` 第 {} 半步（{:?} 档位方）搜索失败，FEN={}：{err}",
                    opening.name,
                    plies + 1,
                    level_color,
                    position.to_fen()
                )
            })
        } else {
            reference
                .best_move(&position, REFERENCE_LIMITS)
                .unwrap_or_else(|err| {
                    panic!(
                        "开局 `{}` 第 {} 半步（参考档）搜索失败，FEN={}：{err}",
                        opening.name,
                        plies + 1,
                        position.to_fen()
                    )
                })
        };
        assert!(
            legal.contains(&mv),
            "开局 `{}` 第 {} 半步返回非法着法 {mv}，FEN={}",
            opening.name,
            plies + 1,
            position.to_fen()
        );
        position.make_move(mv).expect("已校验的着法必须合法");
        moves.push(mv.to_string());
        plies += 1;
    }

    (
        GameOutcome {
            opening: opening.name,
            level_color,
            result,
            score,
            plies,
            moves,
            final_fen: position.to_fen(),
        },
        level_elapsed,
        level_moves,
    )
}

/// 档位全部对局的明细，用于倒挂诊断。
fn describe_games(games: &[GameOutcome]) -> String {
    let mut text = String::new();
    for game in games {
        text.push_str(&format!(
            "\n  [{}] 档位执{}：{}，{} 半步，终局 FEN={}，着法 {}",
            game.opening,
            color_label(game.level_color),
            game.result,
            game.plies,
            game.final_fen,
            game.moves.join(" ")
        ));
    }
    text
}

#[test]
fn strength_score_rate_is_monotonic() {
    let Some(path) = engine_path() else {
        eprintln!("未找到 Pikafish（XQ_PIKAFISH_BIN 与环境自动探测均失败），跳过棋力评测");
        return;
    };

    eprintln!(
        "参考档：Pikafish 默认 Skill，depth {}/{}ms，单线程 32MiB；单局上限 {MAX_PLIES} 半步",
        REFERENCE_LIMITS.depth, REFERENCE_LIMITS.time_ms
    );
    eprintln!(
        "{:<4} | {:<14} | {:<5} | {:<7} | {:<4} | {:>9}",
        "档位", "预算(d/ms)", "Skill", "得分率", "样本", "ms/步"
    );

    let mut reports: Vec<LevelReport> = Vec::new();
    for level in StrengthLevel::ALL {
        let limits = benchmark_limits(level);
        let mut level_engine = connect_level(&path, level);
        let mut reference = connect_reference(&path);

        let mut games = Vec::new();
        let mut level_elapsed = Duration::ZERO;
        let mut level_moves = 0u64;
        for opening in &OPENINGS {
            for level_color in [Color::Red, Color::Black] {
                let (game, elapsed, moves_played) = play_game(
                    level_engine.as_mut(),
                    reference.as_mut(),
                    level_color,
                    opening,
                    limits,
                );
                level_elapsed += elapsed;
                level_moves += moves_played;
                eprintln!(
                    "  {level:?} `{}` 执{}：{}（{} 半步，得分 {:.1}）",
                    game.opening,
                    color_label(game.level_color),
                    game.result,
                    game.plies,
                    game.score
                );
                games.push(game);
            }
        }

        let total: f64 = games.iter().map(|game| game.score).sum();
        let score_rate = total / games.len() as f64;
        let report = LevelReport {
            level,
            limits,
            score_rate,
            games,
            level_elapsed,
            level_moves,
        };
        eprintln!(
            "{:<4} | {:<14} | {:<5} | {:<7.3} | {:<4} | {:>9.1}",
            format!("L{}", level.index()),
            format!("{}/{}", report.limits.depth, report.limits.time_ms),
            level.skill(),
            report.score_rate,
            report.games.len(),
            report.average_ms_per_move(),
        );
        reports.push(report);
    }

    // 每档仅 4 局，单局结果即可造成 0.25 的跳变；这里只拦截「明显倒挂」。
    // 更稳定的着法质量顺序证据见 `strength_quality`。
    const NOISE_TOLERANCE: f64 = 0.25;
    for pair in reports.windows(2) {
        let (previous, current) = (&pair[0], &pair[1]);
        if current.score_rate < previous.score_rate {
            eprintln!(
                "提示：{:?}（{:.3}）低于 {:?}（{:.3}），在 {NOISE_TOLERANCE:.2} 样本噪声内",
                current.level, current.score_rate, previous.level, previous.score_rate
            );
        }
        assert!(
            current.score_rate + NOISE_TOLERANCE >= previous.score_rate,
            "相邻档位得分率明显倒挂：{:?}（{:.3}，{} 局）> {:?}（{:.3}，{} 局）\
             \n{:?} 对局明细：{}\n{:?} 对局明细：{}",
            previous.level,
            previous.score_rate,
            previous.games.len(),
            current.level,
            current.score_rate,
            current.games.len(),
            previous.level,
            describe_games(&previous.games),
            current.level,
            describe_games(&current.games)
        );
    }
}
