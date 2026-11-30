//! 深预算棋力评测（`#[ignore]`）：使用各档位**产品真实预算**
//! （[`StrengthLevel::limits`]，不做封顶）对相邻高档位做对抗：每组 2 个固定开局、
//! 红黑各一局（共 4 局），用于验证 L6/L7/L8 等高档位的区分度。
//!
//! 运行方式：
//! `cargo test -p xq-arch --test strength_deep_match -- --ignored --nocapture`
//!
//! 引擎完全由本文件自动探测工作区随包的 `engine/pikafish/`，不读取任何环境变量；
//! 找不到引擎时打印提示并跳过。

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use xq_ai::{
    Engine, EngineProfile, LadderConfig, PikafishConfig, SearchLimits, StrengthLevel,
    create_ladder_engine_with, probe_engine,
};
use xq_core::{Color, Move, PieceKind, Position, Square, Status};

/// 单局最大半步数；达到上限后按子力优势判定胜负或和棋。
const MAX_PLIES: u32 = 60;

/// 子力判定阈值：分差达到一个马的价值才判胜负，否则视为和棋。
const ADJUDICATION_MARGIN: i32 = 400;

/// 得分率容差：短对局样本噪声大，只要求高档不明显低于低档（4 局即 0.25/局）。
const SCORE_TOLERANCE: f64 = 0.25;

/// 一个固定开局：从标准起始局面出发的固定着法序列。
struct Opening {
    /// 便于定位失败用例的名称。
    name: &'static str,
    /// 坐标着法，从红方开始交替。
    moves: &'static [&'static str],
}

/// 相邻高档位评测使用的固定开局；每个开局红黑各一局。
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

/// 每组对抗：(高档位, 低档位)，每组 2 个开局 × 红黑各一局 = 4 局。
const PAIRS: [(StrengthLevel, StrengthLevel); 3] = [
    (StrengthLevel::L6, StrengthLevel::L5),
    (StrengthLevel::L7, StrengthLevel::L6),
    (StrengthLevel::L8, StrengthLevel::L7),
];

/// 一局对弈的记录，得分按高档位视角计算。
struct GameOutcome {
    opening: &'static str,
    high_color: Color,
    result: String,
    high_score: f64,
    plies: u32,
    total_elapsed: Duration,
    high_elapsed: Duration,
    high_moves: u64,
    low_elapsed: Duration,
    low_moves: u64,
}

impl GameOutcome {
    fn average_ms(elapsed: Duration, moves: u64) -> f64 {
        if moves == 0 {
            return 0.0;
        }
        elapsed.as_secs_f64() * 1000.0 / moves as f64
    }
}

/// 在工作区随包的 `engine/pikafish/` 中查找引擎可执行文件。
///
/// 依次检查：测试 crate 所在工作区根、当前目录及其上级、测试可执行文件所在目录
/// 及其上级；不读取环境变量。
fn bundled_engine() -> Option<PathBuf> {
    let names: &[&str] = if cfg!(windows) {
        &["pikafish.exe", "pikafish"]
    } else {
        &["pikafish", "pikafish.exe"]
    };

    let mut roots: Vec<PathBuf> = Vec::new();
    roots.push(Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join(".."));

    if let Ok(cwd) = std::env::current_dir() {
        let mut dir: Option<&Path> = Some(cwd.as_path());
        for _ in 0..3 {
            let Some(current) = dir else { break };
            roots.push(current.to_path_buf());
            dir = current.parent();
        }
    }

    if let Ok(exe) = std::env::current_exe() {
        let mut dir = exe.parent();
        for _ in 0..4 {
            let Some(current) = dir else { break };
            roots.push(current.to_path_buf());
            dir = current.parent();
        }
    }

    for root in roots {
        let dir = root.join("engine").join("pikafish");
        for name in names {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// 自动探测并握手引擎；失败返回 `None`（由调用方打印提示后跳过）。
fn engine_path() -> Option<PathBuf> {
    let path = bundled_engine()?;
    let config = PikafishConfig {
        path: Some(path.clone()),
        ..PikafishConfig::default()
    };
    match probe_engine(&config) {
        Ok(_) => Some(path),
        Err(err) => {
            eprintln!("探测 `{}` 失败，跳过深预算评测：{err}", path.display());
            None
        }
    }
}

/// 按产品路径与档位真实预算创建引擎（含一步制胜兜底）。
fn connect_level(path: &Path, level: StrengthLevel) -> Box<dyn Engine> {
    let config = LadderConfig {
        profile: EngineProfile::for_level(level),
        pikafish: PikafishConfig {
            path: Some(path.to_path_buf()),
            threads: 1,
            hash_mb: 64,
            skill: Some(level.skill()),
        },
        limits: Some(level.limits()),
    };
    let (engine, reason) = create_ladder_engine_with(config);
    assert!(reason.is_none(), "{level:?} 应成功连接专业引擎：{reason:?}");
    engine
}

fn color_label(color: Color) -> &'static str {
    match color {
        Color::Red => "红方",
        Color::Black => "黑方",
    }
}

/// 终局状态对应的得分（高档位视角）与可读结果；未终局返回 `None`。
fn terminal_outcome(status: Status, high_color: Color) -> Option<(f64, String)> {
    let winner_score = |winner: Color| if winner == high_color { 1.0 } else { 0.0 };
    match status {
        Status::Ongoing | Status::Check => None,
        Status::Draw { reason } => Some((0.5, format!("判和（{reason:?}）"))),
        Status::Checkmate { winner } => {
            Some((winner_score(winner), format!("{}将死", color_label(winner))))
        }
        Status::Stalemate { winner } => {
            Some((winner_score(winner), format!("{}困毙", color_label(winner))))
        }
        Status::Forfeit { winner, .. } => {
            Some((winner_score(winner), format!("{}判胜", color_label(winner))))
        }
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

/// 达到半步上限后按子力判定：分差折算到高档位视角。
fn adjudicate(position: &Position, high_color: Color) -> (f64, String) {
    let red_diff = material_balance(position);
    let high_diff = if high_color == Color::Red {
        red_diff
    } else {
        -red_diff
    };
    if high_diff >= ADJUDICATION_MARGIN {
        (
            1.0,
            format!("子力判定：{}净多 {high_diff} 分", color_label(high_color)),
        )
    } else if high_diff <= -ADJUDICATION_MARGIN {
        (
            0.0,
            format!(
                "子力判定：{}净多 {} 分",
                color_label(high_color.opposite()),
                -high_diff
            ),
        )
    } else {
        (0.5, format!("子力判定：分差 {high_diff}，视为和棋"))
    }
}

/// 让高档位与低档位按固定开局各用产品真实预算对弈一局。
fn play_game(
    high_engine: &mut dyn Engine,
    low_engine: &mut dyn Engine,
    high: StrengthLevel,
    low: StrengthLevel,
    high_color: Color,
    opening: &Opening,
) -> GameOutcome {
    let mut position = Position::startpos();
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
    }

    let mut plies = opening.moves.len() as u32;
    let mut high_elapsed = Duration::ZERO;
    let mut high_moves = 0u64;
    let mut low_elapsed = Duration::ZERO;
    let mut low_moves = 0u64;
    let game_start = Instant::now();

    let (high_score, result);
    loop {
        if let Some((value, text)) = terminal_outcome(position.status(), high_color) {
            high_score = value;
            result = text;
            break;
        }
        if plies >= MAX_PLIES {
            let (value, text) = adjudicate(&position, high_color);
            high_score = value;
            result = text;
            break;
        }

        let side = position.side_to_move();
        let legal = position.legal_moves();
        let start = Instant::now();
        let (mv, level) = if side == high_color {
            let mv = high_engine
                .best_move(&position, high.limits())
                .unwrap_or_else(|err| {
                    panic!(
                        "开局 `{}` 第 {} 半步（{high:?}）搜索失败，FEN={}：{err}",
                        opening.name,
                        plies + 1,
                        position.to_fen()
                    )
                });
            (mv, high)
        } else {
            let mv = low_engine
                .best_move(&position, low.limits())
                .unwrap_or_else(|err| {
                    panic!(
                        "开局 `{}` 第 {} 半步（{low:?}）搜索失败，FEN={}：{err}",
                        opening.name,
                        plies + 1,
                        position.to_fen()
                    )
                });
            (mv, low)
        };
        let elapsed = start.elapsed();
        if side == high_color {
            high_elapsed += elapsed;
            high_moves += 1;
        } else {
            low_elapsed += elapsed;
            low_moves += 1;
        }

        assert!(
            legal.contains(&mv),
            "开局 `{}` 第 {} 半步（{level:?}）返回非法着法 {mv}，FEN={}",
            opening.name,
            plies + 1,
            position.to_fen()
        );
        position.make_move(mv).expect("已校验的着法必须合法");
        plies += 1;
    }

    GameOutcome {
        opening: opening.name,
        high_color,
        result,
        high_score,
        plies,
        total_elapsed: game_start.elapsed(),
        high_elapsed,
        high_moves,
        low_elapsed,
        low_moves,
    }
}

fn limits_label(level: StrengthLevel) -> String {
    let limits: SearchLimits = level.limits();
    format!("L{}({}/{}ms)", level.index(), limits.depth, limits.time_ms)
}

#[test]
#[ignore = "深预算评测需数分钟，显式使用 --ignored 运行"]
fn deep_budget_neighbor_levels_are_ordered() {
    let Some(path) = engine_path() else {
        eprintln!("未在 engine/pikafish 找到 Pikafish 可执行文件，跳过深预算评测");
        return;
    };

    eprintln!(
        "深预算评测：产品真实预算（不封顶），{} 个固定开局 × 红黑各一局，\
         单局上限 {MAX_PLIES} 半步，超限按子力分差 ≥{ADJUDICATION_MARGIN} 判胜负",
        OPENINGS.len()
    );
    eprintln!(
        "{:<14} | {:<26} | {:<28} | {:>14} | {:>9}",
        "对局", "双方档位与预算", "结果", "每步avg(高/低,ms)", "总耗时(s)"
    );

    let suite_start = Instant::now();
    let mut summary: Vec<(StrengthLevel, StrengthLevel, f64, f64, String)> = Vec::new();

    for (high, low) in PAIRS {
        let mut high_engine = connect_level(&path, high);
        let mut low_engine = connect_level(&path, low);

        let mut games = Vec::new();
        for opening in &OPENINGS {
            for high_color in [Color::Red, Color::Black] {
                let game = play_game(
                    high_engine.as_mut(),
                    low_engine.as_mut(),
                    high,
                    low,
                    high_color,
                    opening,
                );
                eprintln!(
                    "{:<14} | {:<26} | {:<28} | {:>14} | {:>9.1}",
                    format!("{}#{}", game.opening, color_label(high_color)),
                    format!(
                        "{} vs {}（高执{}）",
                        limits_label(high),
                        limits_label(low),
                        color_label(high_color)
                    ),
                    game.result,
                    format!(
                        "{:.1}/{:.1}",
                        GameOutcome::average_ms(game.high_elapsed, game.high_moves),
                        GameOutcome::average_ms(game.low_elapsed, game.low_moves)
                    ),
                    game.total_elapsed.as_secs_f64(),
                );
                games.push(game);
            }
        }

        let high_score = games.iter().map(|game| game.high_score).sum::<f64>() / games.len() as f64;
        let low_score = 1.0 - high_score;
        eprintln!(
            "对抗 L{} vs L{}：L{} 得分率 {high_score:.3}，L{} 得分率 {low_score:.3}（共 {} 局，累计 {:.1}s）",
            high.index(),
            low.index(),
            high.index(),
            low.index(),
            games.len(),
            game_total(&games),
        );
        summary.push((high, low, high_score, low_score, describe_games(&games)));
    }

    eprintln!(
        "深预算评测总耗时 {:.1}s",
        suite_start.elapsed().as_secs_f64()
    );
    for (high, low, high_score, low_score, _) in &summary {
        eprintln!(
            "参考性顺序：L{} 得分率 {high_score:.3} vs L{} 得分率 {low_score:.3}：{}",
            high.index(),
            low.index(),
            if *high_score >= *low_score - SCORE_TOLERANCE {
                "未明显倒挂"
            } else {
                "明显倒挂"
            }
        );
    }

    // 短对局（60 半步）+ 子力裁决的样本噪声很大：4 局里任一局翻转就会带来
    // 0.25 的得分率波动，因此这里只要求高档位不明显低于低档位，仅作参考。
    for (high, low, high_score, low_score, detail) in &summary {
        assert!(
            *high_score >= *low_score - SCORE_TOLERANCE,
            "高档位得分率明显倒挂：L{}（{high_score:.3}）< L{}（{low_score:.3}）- 容差 {SCORE_TOLERANCE}\n对局明细：{detail}",
            high.index(),
            low.index(),
        );
    }
}

fn game_total(games: &[GameOutcome]) -> f64 {
    games
        .iter()
        .map(|game| game.total_elapsed.as_secs_f64())
        .sum()
}

fn describe_games(games: &[GameOutcome]) -> String {
    let mut text = String::new();
    for game in games {
        text.push_str(&format!(
            "\n  [{}] 高执{}：{}，{} 半步，{}s",
            game.opening,
            color_label(game.high_color),
            game.result,
            game.plies,
            game.total_elapsed.as_secs_f64(),
        ));
    }
    text
}
