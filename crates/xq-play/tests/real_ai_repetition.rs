//! 真实 Pikafish 人机回归：验证 AI 自陷护栏接入对局后，真实引擎对局不会出现
//! AI（黑方）自我判负，且每一步都合法落地。
//!
//! 找不到随包引擎或 `new_preferred_strength` 未用上 Pikafish 时优雅跳过，
//! 不依赖网络，也不修改环境变量。

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use xq_core::{Color, Position, Status};
use xq_play::{AiEvent, AiGame, StrengthLevel};

/// 单步等待 AI 结果的上限。
const AI_TIMEOUT: Duration = Duration::from_secs(30);

/// 最多进行的「人类一手 + AI 一手」回合数（合计不超过 8 手）。
const MAX_ROUNDS: usize = 4;

/// 定位工作区随包引擎；不存在时返回 `None`。
fn bundled_engine() -> Option<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .ok()?;
    let engine = root.join("engine").join("pikafish").join("pikafish.exe");
    engine.is_file().then_some(engine)
}

/// AI（执黑）是否自我判负：判负胜方为红方即为自陷。
fn ai_self_forfeit(status: Status) -> bool {
    matches!(
        status,
        Status::Forfeit {
            winner: Color::Red,
            ..
        }
    )
}

/// 走子方必须与已落子数奇偶一致：偶数手后轮到红方。
fn assert_side_matches_cursor(game: &AiGame) {
    let session = game.session();
    let expected = if session.cursor().is_multiple_of(2) {
        Color::Red
    } else {
        Color::Black
    };
    assert_eq!(
        session.position().side_to_move(),
        expected,
        "走子方必须与游标 {} 的奇偶一致",
        session.cursor()
    );
}

#[test]
fn real_pikafish_never_self_forfeits() {
    let Some(engine) = bundled_engine() else {
        eprintln!("未找到随包引擎 engine/pikafish/pikafish.exe，跳过真实 Pikafish 回归");
        return;
    };

    let (mut game, reason) =
        AiGame::new_preferred_strength(Position::startpos(), Color::Black, StrengthLevel::L1);
    if let Some(reason) = reason {
        eprintln!("未用上 Pikafish（回退原因：{reason}），跳过真实引擎回归");
        return;
    }
    eprintln!("使用引擎：{}", engine.display());

    let started = Instant::now();
    let mut ai_moves = 0usize;

    for round in 0..MAX_ROUNDS {
        // 人类（红方）选第一个不吃子的合法着法，其次退回第一个合法着法。
        let position = game.session().position();
        let legal = position.legal_moves();
        let Some(human_move) = legal
            .iter()
            .find(|mv| position.board().get(mv.to).is_none())
            .or_else(|| legal.first())
            .copied()
        else {
            break;
        };
        if game.play_human(human_move).is_err() {
            break;
        }
        if game.session().status().is_over() {
            break;
        }

        // 等待 AI 落子，带超时防止引擎异常时卡死。
        let deadline = Instant::now() + AI_TIMEOUT;
        let event = loop {
            if let Some(event) = game.poll() {
                break event;
            }
            assert!(
                Instant::now() < deadline,
                "第 {} 回合等待 AI 落子超过 {AI_TIMEOUT:?}",
                round + 1
            );
            std::thread::sleep(Duration::from_millis(10));
        };

        match event {
            AiEvent::Moved(mv) => {
                ai_moves += 1;
                let session = game.session();
                assert_eq!(
                    session.record().moves.last(),
                    Some(&mv.to_string()),
                    "AI 着法必须已落地到棋谱"
                );
                assert!(
                    !ai_self_forfeit(session.status()),
                    "AI（黑方）不得自我判负，第 {} 回合状态：{:?}",
                    round + 1,
                    session.status()
                );
            }
            AiEvent::Failed(reason) => panic!("真实引擎 AI 失败：{reason}"),
        }

        assert_side_matches_cursor(&game);
        if game.session().status().is_over() {
            break;
        }
    }

    assert!(ai_moves >= 1, "真实引擎 AI 至少应成功落子一次");
    assert_side_matches_cursor(&game);
    eprintln!(
        "真实 Pikafish 回归完成：AI 落子 {ai_moves} 手，累计 {} 手，耗时 {:?}",
        game.session().cursor(),
        started.elapsed()
    );
}
