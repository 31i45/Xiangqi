//! 棋力阶梯验证：所有档位必须使用专业引擎，绝不回退内置弱引擎。
//!
//! 真实 Pikafish 相关用例在 `XQ_PIKAFISH_BIN` 或 `engine/pikafish/` 可用时运行；
//! 其余用例不依赖二进制。

use std::path::PathBuf;
use std::time::{Duration, Instant};

use xq_ai::{
    EngineProfile, LadderConfig, PikafishConfig, SearchLimits, StrengthLevel,
    create_ladder_engine_with,
};
use xq_core::Position;

fn engine_path() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("XQ_PIKAFISH_BIN") {
        return Some(PathBuf::from(path));
    }
    // 未设置环境变量时，验证随应用分发的 `engine/pikafish/` 能被自动发现。
    xq_ai::probe_engine(&PikafishConfig::default())
        .ok()
        .map(|probe| probe.path)
}

#[test]
fn all_levels_never_return_internal_engine() {
    for level in StrengthLevel::ALL {
        let (engine, reason) =
            create_ladder_engine_with(LadderConfig::new(EngineProfile::for_level(level)));
        assert_ne!(
            engine.name(),
            "ladder-local",
            "{level:?} 不得使用自研弱引擎"
        );
        assert_ne!(engine.name(), "chessai", "{level:?} 不得回退 chessai");
        if let Some(reason) = reason {
            assert_eq!(
                engine.name(),
                "unavailable",
                "{level:?} 不可用时应返回占位引擎"
            );
            assert!(!reason.is_empty(), "{level:?} 应给出不可用原因");
        }
    }
}

#[test]
fn skill_increases_with_level() {
    let skills: Vec<u8> = StrengthLevel::ALL
        .iter()
        .map(|level| level.skill())
        .collect();
    assert!(
        skills.windows(2).all(|pair| pair[0] < pair[1]),
        "{skills:?}"
    );
    assert_eq!(skills.first(), Some(&0));
    assert_eq!(skills.last(), Some(&20));
}

#[test]
fn unavailable_engine_reports_readable_error() {
    let config = LadderConfig {
        profile: EngineProfile::for_level(StrengthLevel::L5),
        pikafish: PikafishConfig {
            path: Some(PathBuf::from("xq-missing-pikafish-binary")),
            ..PikafishConfig::default()
        },
        limits: None,
    };
    let (mut engine, reason) = create_ladder_engine_with(config);
    let reason = reason.expect("缺失二进制时应返回不可用原因");
    let err = engine
        .best_move(&Position::startpos(), SearchLimits::new(1, 50))
        .expect_err("不可用引擎不得返回着法");
    assert!(
        err.to_string().contains("Pikafish") || err.to_string().contains("不可用"),
        "错误应可读：{err}"
    );
    assert!(!reason.is_empty());
}

#[test]
fn real_engine_returns_legal_moves_for_all_levels() {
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
            limits: Some(SearchLimits::new(2, 300)),
        };
        let (mut engine, reason) = create_ladder_engine_with(config);
        assert!(reason.is_none(), "{level:?} 应成功连接专业引擎：{reason:?}");
        let position = Position::startpos();
        let mv = engine
            .best_move(&position, SearchLimits::new(2, 300))
            .expect("开局应返回着法");
        assert!(
            position.legal_moves().contains(&mv),
            "{level:?} 返回非法着法 {mv}"
        );
    }
}

/// 一步制胜题集：每个局面当前走子方都存在一步将死或困毙。
const MATE_CASES: [(&str, &str); 3] = [
    (
        "双车错杀（黑将 d9）",
        "3k5/R8/9/9/9/9/9/9/9/1R2K4 w - - 0 1",
    ),
    (
        "双车错杀（黑将 e9）",
        "4k4/R8/9/9/9/9/9/9/9/1R1K5 w - - 0 1",
    ),
    (
        "双车错杀（黑将 f9）",
        "5k3/8R/9/9/9/9/9/9/9/1R2K4 w - - 0 1",
    ),
];

/// 相邻档位的一步制胜解题率必须单调不降；倒挂时报告题号与着法。
#[test]
fn solve_rates_are_monotonic_across_levels() {
    let Some(path) = engine_path() else {
        return;
    };

    let mut previous: Option<(StrengthLevel, usize)> = None;
    for level in StrengthLevel::ALL {
        let config = LadderConfig {
            profile: EngineProfile::for_level(level),
            pikafish: PikafishConfig {
                path: Some(path.clone()),
                threads: 1,
                hash_mb: 32,
                skill: Some(level.skill()),
            },
            limits: Some(SearchLimits::new(6, 500)),
        };
        let (mut engine, reason) = create_ladder_engine_with(config);
        assert!(reason.is_none(), "{level:?} 应成功连接专业引擎：{reason:?}");

        let mut solved = 0;
        for (name, fen) in MATE_CASES {
            let position = xq_core::parse_xiangqi_fen(fen).expect("测试 FEN 合法");
            let mover = position.side_to_move();
            let mv = engine
                .best_move(&position, SearchLimits::new(6, 500))
                .unwrap_or_else(|err| panic!("{level:?} 在 `{name}` 搜索失败：{err}"));
            let mut next = position;
            next.make_move(mv).expect("引擎着法必须合法");
            let win = matches!(
                next.status(),
                xq_core::Status::Checkmate { winner } | xq_core::Status::Stalemate { winner }
                    if winner == mover
            );
            if win {
                solved += 1;
            } else {
                eprintln!("{level:?} 未解出 `{name}`，实际走 {mv}");
            }
        }
        eprintln!("{level:?} 一步制胜解题率：{solved}/{}", MATE_CASES.len());

        if let Some((lower, lower_solved)) = previous {
            assert!(
                solved >= lower_solved,
                "档位解题率倒挂：{lower:?} {lower_solved}/{} > {level:?} {solved}/{}",
                MATE_CASES.len(),
                MATE_CASES.len()
            );
        }
        previous = Some((level, solved));
    }
}

#[test]
fn real_engine_respects_loose_time_bound() {
    let Some(path) = engine_path() else {
        return;
    };
    let config = LadderConfig {
        profile: EngineProfile::for_level(StrengthLevel::L6),
        pikafish: PikafishConfig {
            path: Some(path),
            threads: 1,
            hash_mb: 32,
            skill: Some(StrengthLevel::L6.skill()),
        },
        limits: None,
    };
    let (mut engine, _) = create_ladder_engine_with(config);
    let start = Instant::now();
    engine
        .best_move(&Position::startpos(), SearchLimits::new(4, 500))
        .expect("开局应返回着法");
    assert!(start.elapsed() < Duration::from_secs(5), "单步搜索不应卡死");
}
