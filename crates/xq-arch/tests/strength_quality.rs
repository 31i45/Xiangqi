//! 着法质量评测（`#[ignore]`）：比短对局更稳定的档位区分度证据。
//!
//! 构造 12 个固定局面（2 个固定开局的 6 个历史节点），让 L5–L8 各用**产品真实
//! 预算**走一步，再用固定 oracle（Pikafish，skill 20、depth 16、1500ms）评估
//! 走完后的新局面，并把分数折算成「刚走子一方」视角（走子方为正），得到该步
//! 质量分。质量分越高，说明该档位的着法越接近 oracle。
//!
//! 运行方式：
//! `cargo test -p xq-arch --test strength_quality -- --ignored --nocapture`
//!
//! 引擎自动探测工作区随包的 `engine/pikafish/`，不读取任何环境变量；找不到时
//! 打印提示并跳过。

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use xq_ai::{
    Engine, EngineProfile, LadderConfig, PikafishConfig, Score, SearchLimits, StrengthLevel,
    create_engine_with, create_ladder_engine_with, probe_engine,
};
use xq_core::{Color, Move, Position, Status};

/// 参与质量评测的档位，从弱到强。
const LEVELS: [StrengthLevel; 4] = [
    StrengthLevel::L5,
    StrengthLevel::L6,
    StrengthLevel::L7,
    StrengthLevel::L8,
];

/// oracle 的固定分析预算：不随档位变化，保证横向可比。
const ORACLE_LIMITS: SearchLimits = SearchLimits::new(16, 1_500);
/// oracle 固定使用引擎最高 Skill。
const ORACLE_SKILL: u8 = 20;

/// 顺序性断言允许的倒挂容差（厘兵），覆盖 oracle 的搜索抖动。
const ORDER_TOLERANCE_CP: i32 = 20;

/// 两个固定开局各取这些历史节点（半步数）作为评测局面。
const NODE_PLIES: [usize; 6] = [2, 4, 6, 8, 10, 12];

/// 一个固定开局：从标准起始局面出发的固定着法序列，红黑交替。
struct Opening {
    /// 便于定位失败用例的名称。
    name: &'static str,
    /// 坐标着法，从红方开始交替。
    moves: &'static [&'static str],
}

/// 两个固定开局，各 12 半步，供抽取历史节点。
const OPENINGS: [Opening; 2] = [
    Opening {
        name: "中炮对屏风马",
        moves: &[
            "h2e2", "h9g7", "h0g2", "i9h9", "i0h0", "b9c7", "b0c2", "g6g5", "g3g4", "c6c5", "c3c4",
            "a6a5",
        ],
    },
    Opening {
        name: "飞相对进卒",
        moves: &[
            "g0e2", "c6c5", "b0c2", "b9c7", "h2f2", "h9g7", "h0g2", "i9h9", "i0h0", "a6a5", "a3a4",
            "g6g5",
        ],
    },
];

/// 单个局面的评测样本。
struct Sample {
    opening: &'static str,
    plies: usize,
    mover: Color,
    quality_cp: i32,
    elapsed: Duration,
    movetext: String,
}

/// 单个档位的汇总。
struct LevelReport {
    level: StrengthLevel,
    limits: SearchLimits,
    samples: Vec<Sample>,
}

impl LevelReport {
    fn average_quality(&self) -> f64 {
        if self.samples.is_empty() {
            return 0.0;
        }
        let total: i64 = self
            .samples
            .iter()
            .map(|sample| i64::from(sample.quality_cp))
            .sum();
        total as f64 / self.samples.len() as f64
    }

    fn average_ms_per_move(&self) -> f64 {
        if self.samples.is_empty() {
            return 0.0;
        }
        let total: f64 = self
            .samples
            .iter()
            .map(|sample| sample.elapsed.as_secs_f64() * 1000.0)
            .sum();
        total / self.samples.len() as f64
    }
}

/// 在工作区随包的 `engine/pikafish/` 中查找引擎可执行文件（不读环境变量）。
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
            eprintln!("探测 `{}` 失败，跳过着法质量评测：{err}", path.display());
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

/// 固定 oracle：不覆盖 Skill 之外的任何随机性，固定最高 Skill 与预算。
fn connect_oracle(path: &Path) -> Box<dyn Engine> {
    let config = PikafishConfig {
        path: Some(path.to_path_buf()),
        threads: 1,
        hash_mb: 64,
        skill: Some(ORACLE_SKILL),
    };
    let (engine, reason) = create_engine_with(config, true);
    assert!(reason.is_none(), "oracle 应成功连接专业引擎：{reason:?}");
    engine
}

fn color_label(color: Color) -> &'static str {
    match color {
        Color::Red => "红方",
        Color::Black => "黑方",
    }
}

/// 按固定开局着法序列推进到指定半步数。
fn position_at(opening: &Opening, plies: usize) -> Position {
    let mut position = Position::startpos();
    for text in &opening.moves[..plies] {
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
    position
}

/// 用档位走一步，再用 oracle 评估新局面，返回该步质量分（走子方视角）。
fn evaluate_sample(
    level_engine: &mut dyn Engine,
    oracle: &mut dyn Engine,
    level: StrengthLevel,
    opening: &Opening,
    plies: usize,
) -> Sample {
    let position = position_at(opening, plies);
    let mover = position.side_to_move();
    let legal = position.legal_moves();

    let start = Instant::now();
    let mv = level_engine
        .best_move(&position, level.limits())
        .unwrap_or_else(|err| {
            panic!(
                "{level:?} 在 `{}` 第 {plies} 半步局面搜索失败，FEN={}：{err}",
                opening.name,
                position.to_fen()
            )
        });
    let elapsed = start.elapsed();

    assert!(
        legal.contains(&mv),
        "{level:?} 在 `{}` 第 {plies} 半步局面返回非法着法 {mv}，FEN={}",
        opening.name,
        position.to_fen()
    );
    let mut next = position;
    next.make_move(mv).expect("已校验的着法必须合法");

    let quality_cp = if matches!(
        next.status(),
        Status::Checkmate { winner } | Status::Stalemate { winner } if winner == mover
    ) {
        // 直接制胜：按 oracle 的将死表示取上限。
        Score::Mate(1).centipawns()
    } else {
        oracle
            .best_move(&next, ORACLE_LIMITS)
            .unwrap_or_else(|err| {
                panic!(
                    "oracle 评估 `{}` 第 {plies} 半步新局面失败，FEN={}：{err}",
                    opening.name,
                    next.to_fen()
                )
            });
        let oracle_score = oracle
            .last_score()
            .unwrap_or_else(|| panic!("oracle 未报告评估分，FEN={}", next.to_fen()));
        // oracle 分数以新局面走子方（对手）为正，取反得到刚走子一方视角。
        -oracle_score.centipawns()
    };

    Sample {
        opening: opening.name,
        plies,
        mover,
        quality_cp,
        elapsed,
        movetext: mv.to_string(),
    }
}

fn describe_samples(report: &LevelReport) -> String {
    let mut text = String::new();
    for sample in &report.samples {
        text.push_str(&format!(
            "\n  [{} 第 {} 半步，{}走] {} → 质量 {} cp，{}ms",
            sample.opening,
            sample.plies,
            color_label(sample.mover),
            sample.movetext,
            sample.quality_cp,
            sample.elapsed.as_secs_f64() * 1000.0,
        ));
    }
    text
}

#[test]
#[ignore = "着法质量评测需数分钟，显式使用 --ignored 运行"]
fn level_move_quality_is_ordered() {
    let Some(path) = engine_path() else {
        eprintln!("未在 engine/pikafish 找到 Pikafish 可执行文件，跳过着法质量评测");
        return;
    };

    eprintln!(
        "着法质量评测：{} 个固定局面（{} 个开局 × {} 个历史节点），oracle Skill {} / depth {}/{}ms",
        OPENINGS.len() * NODE_PLIES.len(),
        OPENINGS.len(),
        NODE_PLIES.len(),
        ORACLE_SKILL,
        ORACLE_LIMITS.depth,
        ORACLE_LIMITS.time_ms,
    );
    eprintln!(
        "{:<4} | {:<16} | {:>12} | {:>8}",
        "档位", "预算(d/ms)", "平均质量(cp)", "平均耗时(ms)"
    );

    let suite_start = Instant::now();
    let mut oracle = connect_oracle(&path);
    let mut reports: Vec<LevelReport> = Vec::new();

    for level in LEVELS {
        let limits = level.limits();
        let mut level_engine = connect_level(&path, level);

        let mut samples = Vec::new();
        for opening in &OPENINGS {
            for plies in NODE_PLIES {
                samples.push(evaluate_sample(
                    level_engine.as_mut(),
                    oracle.as_mut(),
                    level,
                    opening,
                    plies,
                ));
            }
        }

        let report = LevelReport {
            level,
            limits,
            samples,
        };
        eprintln!(
            "{:<4} | {:<16} | {:>12.1} | {:>8.1}",
            format!("L{}", level.index()),
            format!("{}/{}", report.limits.depth, report.limits.time_ms),
            report.average_quality(),
            report.average_ms_per_move(),
        );
        reports.push(report);
    }

    eprintln!(
        "着法质量评测总耗时 {:.1}s",
        suite_start.elapsed().as_secs_f64()
    );

    for pair in reports.windows(2) {
        let (previous, current) = (&pair[0], &pair[1]);
        eprintln!(
            "顺序性：L{}（{:.1} cp，{} 样本）-> L{}（{:.1} cp）：{}",
            previous.level.index(),
            previous.average_quality(),
            previous.samples.len(),
            current.level.index(),
            current.average_quality(),
            if current.average_quality()
                >= previous.average_quality() - f64::from(ORDER_TOLERANCE_CP)
            {
                "满足"
            } else {
                "倒挂"
            }
        );
    }

    for pair in reports.windows(2) {
        let (previous, current) = (&pair[0], &pair[1]);
        assert!(
            current.average_quality() >= previous.average_quality() - f64::from(ORDER_TOLERANCE_CP),
            "着法质量倒挂：L{}（{:.1} cp）< L{}（{:.1} cp）- 容差 {ORDER_TOLERANCE_CP} cp\
             \nL{} 明细：{}\nL{} 明细：{}",
            current.level.index(),
            current.average_quality(),
            previous.level.index(),
            previous.average_quality(),
            previous.level.index(),
            describe_samples(previous),
            current.level.index(),
            describe_samples(current),
        );
    }
}
