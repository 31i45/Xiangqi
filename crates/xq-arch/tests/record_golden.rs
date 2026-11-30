//! 棋谱文本黄金样本：固定导出格式，并验证导出→导入→导出幂等。

use xq_core::{Move, Position};
use xq_session::{GameRecord, GameSession};

/// `a3a4 a9a8 b2b3` 在标准开局下的完整导出文本。
///
/// 元数据全部缺省（导出为空字符串），不存在日期等易变字段。
const GOLDEN: &str = concat!(
    "[Event \"\"]\n",
    "[Red \"\"]\n",
    "[Black \"\"]\n",
    "[Date \"\"]\n",
    "[FEN \"rnbakabnr/9/1c5c1/p1p1p1p1p/9/9/P1P1P1P1P/1C5C1/9/RNBAKABNR w - - 0 1\"]\n",
    "[Result \"*\"]\n",
    "\n",
    "1. a3a4 a9a8\n",
    "2. b2b3\n",
);

fn golden_session() -> GameSession {
    let mut session = GameSession::new(Position::startpos());
    for text in ["a3a4", "a9a8", "b2b3"] {
        let mv = text.parse::<Move>().expect("黄金棋谱着法必须可解析");
        session.play(mv).expect("黄金棋谱着法必须合法");
    }
    session
}

#[test]
fn export_text_matches_golden_record() {
    let session = golden_session();
    assert_eq!(session.cursor(), 3);
    assert_eq!(session.export_text(), GOLDEN);
}

#[test]
fn export_import_export_is_idempotent() {
    let text = golden_session().export_text();
    let record = GameRecord::import_text(&text).expect("黄金棋谱文本必须可导入");
    let restored = GameSession::from_record(record).expect("导入的棋谱必须可完整重放");
    assert_eq!(restored.export_text(), text);
    assert_eq!(restored.export_text(), GOLDEN);
}
