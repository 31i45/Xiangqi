//! 真实引擎残局收束验收：单车胜单将、单马胜单将、L8 对专业参考预算不输。
//!
//! 找不到真实引擎（`XQ_PIKAFISH_BIN` 或 `engine/pikafish/`）时直接返回（视为
//! 跳过）；找到后要求引擎在真实对局中给出合法着法，并按象棋规则收束到正确结果。

use std::path::{Path, PathBuf};

use xq_ai::{
    Engine, EngineProfile, LadderConfig, PikafishConfig, SearchLimits, StrengthLevel,
    create_engine_with, create_ladder_engine_with,
};
use xq_core::{Color, Position, START_FEN, Status, parse_xiangqi_fen};

fn engine_path() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("XQ_PIKAFISH_BIN") {
        return Some(PathBuf::from(path));
    }
    // 未设置环境变量时，验证随应用分发的 `engine/pikafish/` 能被自动发现。
    xq_ai::probe_engine(&PikafishConfig::default())
        .ok()
        .map(|probe| probe.path)
}

fn position_from_fen(fen: &str) -> Position {
    parse_xiangqi_fen(fen).unwrap_or_else(|err| panic!("FEN 非法：{fen}：{err}"))
}

/// 固定的专业引擎配置：单线程、32 MiB 换位表，`skill` 为 `None` 表示引擎默认。
fn professional_config(path: &Path, skill: Option<u8>) -> PikafishConfig {
    PikafishConfig {
        path: Some(path.to_path_buf()),
        threads: 1,
        hash_mb: 32,
        skill,
    }
}

fn engine_with(path: &Path, skill: Option<u8>) -> Box<dyn Engine> {
    let (engine, reason) = create_engine_with(professional_config(path, skill), true);
    assert!(reason.is_none(), "真实引擎应可用：{reason:?}");
    engine
}

/// 按走子方选择引擎：红方用 `red`，黑方用 `black`。
fn engine_for<'a>(
    side: Color,
    red: &'a mut Box<dyn Engine>,
    black: &'a mut Box<dyn Engine>,
) -> &'a mut Box<dyn Engine> {
    if side == Color::Red { red } else { black }
}

/// 单车例胜单将：红方必须在 160 半步内将死或困毙黑方，中途不得判和。
#[test]
fn rook_wins_against_lone_king() {
    let Some(path) = engine_path() else {
        return;
    };

    let mut red = engine_with(&path, None);
    let mut black = engine_with(&path, None);
    let mut position = position_from_fen("4k4/9/9/9/9/9/9/9/9/R2K5 w - - 0 1");

    const MAX_PLIES: u32 = 160;
    const LIMITS: SearchLimits = SearchLimits::new(10, 400);

    for ply in 1..=MAX_PLIES {
        let legal = position.legal_moves();
        let engine = engine_for(position.side_to_move(), &mut red, &mut black);
        let mv = engine.best_move(&position, LIMITS).unwrap_or_else(|err| {
            panic!("第 {ply} 半步搜索失败，FEN={}：{err}", position.to_fen())
        });
        assert!(
            legal.contains(&mv),
            "第 {ply} 半步返回非法着法 {mv}，FEN={}",
            position.to_fen()
        );
        position.make_move(mv).expect("已校验的着法必须合法");

        let status = position.status();
        match status {
            Status::Checkmate { winner: Color::Red } | Status::Stalemate { winner: Color::Red } => {
                eprintln!("单车胜单将：{ply} 半步完成收束");
                return;
            }
            Status::Draw { reason } => {
                panic!(
                    "第 {ply} 半步被判和（{reason:?}），FEN={}",
                    position.to_fen()
                );
            }
            Status::Ongoing | Status::Check => {}
            other => {
                panic!(
                    "第 {ply} 半步出现意外终局 {other:?}，FEN={}",
                    position.to_fen()
                );
            }
        }
    }

    panic!(
        "{MAX_PLIES} 半步内未能以红方获胜收束，FEN={}",
        position.to_fen()
    );
}

/// 单马例胜单将（马擒孤王）：红方必须在 80 半步内将死或困毙黑方，中途不得判和。
#[test]
fn lone_horse_wins_against_lone_king() {
    let Some(path) = engine_path() else {
        return;
    };

    let mut red = engine_with(&path, None);
    let mut black = engine_with(&path, None);
    let mut position = position_from_fen("4k4/9/9/9/9/9/9/9/9/N2K5 w - - 0 1");

    const MAX_PLIES: u32 = 80;
    const LIMITS: SearchLimits = SearchLimits::new(8, 200);

    for ply in 1..=MAX_PLIES {
        let legal = position.legal_moves();
        let engine = engine_for(position.side_to_move(), &mut red, &mut black);
        let mv = engine.best_move(&position, LIMITS).unwrap_or_else(|err| {
            panic!("第 {ply} 半步搜索失败，FEN={}：{err}", position.to_fen())
        });
        assert!(
            legal.contains(&mv),
            "第 {ply} 半步返回非法着法 {mv}，FEN={}",
            position.to_fen()
        );
        position.make_move(mv).expect("已校验的着法必须合法");

        let status = position.status();
        match status {
            Status::Checkmate { winner: Color::Red } | Status::Stalemate { winner: Color::Red } => {
                eprintln!("单马胜单将：{ply} 半步完成收束，FEN={}", position.to_fen());
                return;
            }
            Status::Draw { reason } => {
                panic!(
                    "第 {ply} 半步被判和（{reason:?}），单马例胜单将不应判和，FEN={}",
                    position.to_fen()
                );
            }
            Status::Ongoing | Status::Check => {}
            other => {
                panic!(
                    "第 {ply} 半步出现意外终局 {other:?}，FEN={}",
                    position.to_fen()
                );
            }
        }
    }

    panic!(
        "{MAX_PLIES} 半步内未能以红方获胜收束，FEN={}",
        position.to_fen()
    );
}

/// L8 与同预算专业参考各执一方下 2 局，L8 不得输棋。
#[test]
fn l8_matches_reference_budget_without_loss() {
    let Some(path) = engine_path() else {
        return;
    };

    // 按规格用 LadderConfig 创建 L8（默认 skill=20、深度 16/5s），仅注入可执行文件路径。
    let ladder = LadderConfig {
        pikafish: professional_config(&path, Some(StrengthLevel::L8.skill())),
        ..LadderConfig::new(EngineProfile::for_level(StrengthLevel::L8))
    };
    let (mut l8, reason) = create_ladder_engine_with(ladder);
    assert!(reason.is_none(), "L8 应成功连接真实引擎：{reason:?}");

    let mut reference = engine_with(&path, None);

    const MAX_PLIES: u32 = 80;
    const LIMITS: SearchLimits = SearchLimits::new(10, 300);

    for l8_side in [Color::Red, Color::Black] {
        let opponent = l8_side.opposite();
        let mut position = position_from_fen(START_FEN);
        let mut result = format!("达到 {MAX_PLIES} 半步上限（视为和棋）");
        let mut plies = 0;

        for ply in 1..=MAX_PLIES {
            plies = ply;
            let side = position.side_to_move();
            let engine = if side == l8_side {
                &mut l8
            } else {
                &mut reference
            };
            let legal = position.legal_moves();
            let mv = engine.best_move(&position, LIMITS).unwrap_or_else(|err| {
                panic!(
                    "L8 执 {l8_side:?} 第 {ply} 半步搜索失败，FEN={}：{err}",
                    position.to_fen()
                )
            });
            assert!(
                legal.contains(&mv),
                "L8 执 {l8_side:?} 第 {ply} 半步返回非法着法 {mv}，FEN={}",
                position.to_fen()
            );
            position.make_move(mv).expect("已校验的着法必须合法");

            match position.status() {
                Status::Ongoing | Status::Check => {}
                Status::Draw { reason } => {
                    result = format!("第 {ply} 半步判和（{reason:?}）");
                    break;
                }
                Status::Checkmate { winner }
                | Status::Stalemate { winner }
                | Status::Forfeit { winner, .. } => {
                    assert!(
                        winner != opponent,
                        "L8 执 {l8_side:?} 在第 {ply} 半步输给对手 {opponent:?}，FEN={}",
                        position.to_fen()
                    );
                    result = format!("第 {ply} 半步 {winner:?} 方获胜");
                    break;
                }
            }
        }

        eprintln!("L8 执 {l8_side:?}：{result}，共 {plies} 半步");
    }
}
