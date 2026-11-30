//! 架构级战术基线：用一组内建残局/战术局面固定各档位的走子能力。
//!
//! 找不到任何真实引擎（环境变量或 `engine/pikafish/`）时，所有档位必须返回
//! 不可用引擎并拒绝走子，绝不能退化成随机着法；找到后则验证真实引擎在全部
//! 战术局面上的合法性，并要求 L7/L8 找到一步制胜。战术局面全部在测试内构造。

use std::path::PathBuf;
use std::time::{Duration, Instant};

use xq_ai::{
    EngineProfile, LadderConfig, PikafishConfig, SearchLimits, StrengthLevel,
    create_ladder_engine_with,
};
use xq_core::{Position, Status, parse_xiangqi_fen};

/// 单步搜索的宽松上限；真实引擎正常耗时远低于该值，仅用于避免死等。
const MOVE_TIME_BUDGET: Duration = Duration::from_secs(10);

/// 一个战术测试局面。
struct TacticalCase {
    /// 便于定位失败用例的名称。
    name: &'static str,
    /// 完整 FEN（含走子方与计数器）。
    fen: &'static str,
    /// 当前走子方是否存在一步杀。
    mate_in_one: bool,
}

/// 覆盖一步杀、抽子/白吃、保车、解将（移将与垫将）与残局推进。
const CASES: [TacticalCase; 8] = [
    TacticalCase {
        name: "双车错杀（黑将 e9）",
        fen: "4k4/R8/9/9/9/9/9/9/9/1R1K5 w - - 0 1",
        mate_in_one: true,
    },
    TacticalCase {
        name: "双车错杀（黑将 d9）",
        fen: "3k5/R8/9/9/9/9/9/9/9/1R2K4 w - - 0 1",
        mate_in_one: true,
    },
    TacticalCase {
        name: "双车错杀（黑将 f9）",
        fen: "5k3/8R/9/9/9/9/9/9/9/1R2K4 w - - 0 1",
        mate_in_one: true,
    },
    TacticalCase {
        name: "抽车/白吃黑车",
        fen: "r3k4/9/9/9/9/9/9/9/9/R2K5 w - - 0 1",
        mate_in_one: false,
    },
    TacticalCase {
        name: "车被牵制需保车",
        fen: "3kr4/9/9/9/9/4R4/9/9/9/4K4 w - - 0 1",
        mate_in_one: false,
    },
    TacticalCase {
        name: "被将军后移将解将",
        fen: "3kr4/9/9/9/9/9/9/9/9/4K4 w - - 0 1",
        mate_in_one: false,
    },
    TacticalCase {
        name: "被将军后垫子解将",
        fen: "3kr4/9/9/9/9/9/9/9/R8/4K4 w - - 0 1",
        mate_in_one: false,
    },
    TacticalCase {
        name: "单车例胜单将残局",
        fen: "4k4/9/9/9/9/9/9/9/9/R2K5 w - - 0 1",
        mate_in_one: false,
    },
];

fn engine_path() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("XQ_PIKAFISH_BIN") {
        return Some(PathBuf::from(path));
    }
    // 未设置环境变量时，验证随应用分发的 `engine/pikafish/` 能被自动发现。
    xq_ai::probe_engine(&PikafishConfig::default())
        .ok()
        .map(|probe| probe.path)
}

fn case_position(case: &TacticalCase) -> Position {
    parse_xiangqi_fen(case.fen).unwrap_or_else(|err| panic!("`{}` 的 FEN 非法：{err}", case.name))
}

/// 在测试内用规则引擎校验每个局面合法，并确认一步杀用例确实存在将杀着法。
#[test]
fn tactical_cases_are_rule_legal() {
    for case in &CASES {
        let position = case_position(case);
        let legal = position.legal_moves();
        assert!(
            !legal.is_empty(),
            "`{}` 局面必须至少存在一个合法着法",
            case.name
        );
        if case.mate_in_one {
            let side = position.side_to_move();
            // 中国象棋中困毙（无子可动）同样判负，因此一步制胜包含将死与困毙。
            let has_mate = legal.iter().any(|&mv| {
                let mut next = position;
                next.make_move(mv).is_ok()
                    && matches!(
                        next.status(),
                        Status::Checkmate { winner }
                            | Status::Stalemate { winner }
                            if winner == side
                    )
            });
            assert!(has_mate, "`{}` 应存在一步制胜着法", case.name);
        }
    }
}

/// 没有真实引擎时，任何档位都不得返回着法，更不能随机走子。
#[test]
fn unavailable_engine_refuses_tactical_positions() {
    if engine_path().is_some() {
        return;
    }

    for level in StrengthLevel::ALL {
        let (mut engine, reason) =
            create_ladder_engine_with(LadderConfig::new(EngineProfile::for_level(level)));
        assert_eq!(
            engine.name(),
            "unavailable",
            "{level:?} 在没有真实引擎时必须返回不可用引擎"
        );
        assert!(reason.is_some(), "{level:?} 应同时给出不可用原因");

        for case in &CASES {
            let position = case_position(case);
            let result = engine.best_move(&position, SearchLimits::new(1, 50));
            assert!(
                result.is_err(),
                "`{}` 在 {level:?} 不可用引擎下必须返回错误，实际为 {result:?}",
                case.name
            );
        }
    }
}

/// 有真实引擎时：所有档位在所有局面都必须给出合法着法，L7/L8 必须命中一步杀。
#[test]
fn real_engine_plays_tactical_baseline() {
    let Some(path) = engine_path() else {
        return;
    };

    for level in StrengthLevel::ALL {
        let config = LadderConfig {
            profile: EngineProfile::for_level(level),
            pikafish: PikafishConfig {
                path: Some(path.clone()),
                threads: 1,
                hash_mb: 32,
                skill: Some(level.skill()),
            },
            limits: None,
        };
        let (mut engine, reason) = create_ladder_engine_with(config);
        assert!(reason.is_none(), "{level:?} 应成功连接真实引擎：{reason:?}");

        // 弱档给短预算即可，L7/L8 留足时间寻找一步杀；均远低于 10 秒上限。
        let limits = if level.is_external() {
            SearchLimits::new(12, 3_000)
        } else {
            SearchLimits::new(8, 1_000)
        };

        let mut slowest = Duration::ZERO;
        for case in &CASES {
            let position = case_position(case);
            let start = Instant::now();
            let mv = engine
                .best_move(&position, limits)
                .unwrap_or_else(|err| panic!("`{}` 在 {level:?} 搜索失败：{err}", case.name));
            let elapsed = start.elapsed();
            slowest = slowest.max(elapsed);

            assert!(
                position.legal_moves().contains(&mv),
                "`{}` 在 {level:?} 返回非法着法 {mv}",
                case.name
            );
            assert!(
                elapsed < MOVE_TIME_BUDGET,
                "`{}` 在 {level:?} 单步耗时 {elapsed:?}，超过 {MOVE_TIME_BUDGET:?}",
                case.name
            );

            // 弱档只要求能力完整（能给出合法着法），不要求命中杀棋。
            if case.mate_in_one && level.is_external() {
                let mut next = position;
                next.make_move(mv).expect("已校验的着法必须合法");
                assert!(
                    matches!(
                        next.status(),
                        Status::Checkmate { winner } | Status::Stalemate { winner }
                            if winner == position.side_to_move()
                    ),
                    "`{}` 在 {level:?} 未找到一步制胜，实际走 {mv}",
                    case.name
                );
            }
        }
        eprintln!("{level:?} 战术基线单步最慢耗时：{slowest:?}");
    }
}
