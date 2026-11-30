//! 棋谱记录：初始局面、元数据与着法序列。

use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};
use xq_core::{Move, Position, parse_xiangqi_fen};

use crate::error::SessionError;
use crate::notation;

/// 棋谱文件格式版本。
const RECORD_VERSION: u32 = 1;

/// 对局元数据；所有字段均可缺省。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GameMetadata {
    /// 红方名称。
    pub red: Option<String>,
    /// 黑方名称。
    pub black: Option<String>,
    /// 赛事或对局名称。
    pub event: Option<String>,
    /// 对局日期，格式由调用方约定。
    pub date: Option<String>,
}

/// 一局棋谱。
///
/// `initial_fen` 与 `moves` 共同决定整局过程；`moves` 中保存的是
/// `xq-core` 的坐标记谱文本（如 `a3a4`）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GameRecord {
    /// 初始局面 FEN。
    pub initial_fen: String,
    /// 对局元数据。
    pub metadata: GameMetadata,
    /// 着法序列。
    pub moves: Vec<String>,
    /// 终局结果文本（`1-0` / `0-1` / `1/2-1/2`）；未结束时为 `None`。
    ///
    /// 认输、超时与协议和棋不改变棋盘，必须由该字段与导出结果携带；
    /// 旧版文件缺少该字段时按 `None` 处理。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
}

impl GameRecord {
    /// 由初始局面创建空棋谱。
    #[must_use]
    pub fn new(initial: Position) -> Self {
        Self {
            initial_fen: initial.to_fen(),
            metadata: GameMetadata::default(),
            moves: Vec::new(),
            result: None,
        }
    }

    /// 解析初始局面。
    pub fn initial_position(&self) -> Result<Position, SessionError> {
        parse_xiangqi_fen(&self.initial_fen).map_err(SessionError::Fen)
    }

    /// 追加一手着法；只记录文本，不在此时校验合法性。
    pub fn push(&mut self, mv: Move) {
        self.moves.push(mv.to_string());
    }

    /// 重放前 `ply` 手后的局面；`ply` 超出着法数时返回错误。
    ///
    /// 失败时为从 0 开始的着法序号。
    pub fn position_at(&self, ply: usize) -> Result<Position, SessionError> {
        if ply > self.moves.len() {
            return Err(SessionError::Parse(format!(
                "复盘位置 {ply} 超出着法数 {}",
                self.moves.len()
            )));
        }

        let mut position = self.initial_position()?;
        for (index, text) in self.moves.iter().take(ply).enumerate() {
            let mv = text.parse::<Move>().map_err(|err| {
                SessionError::Parse(format!("第 {index} 手着法 `{text}` 无法解析：{err}"))
            })?;
            position
                .make_move(mv)
                .map_err(|err| SessionError::IllegalMove {
                    ply: index,
                    mv: text.clone(),
                    reason: err.to_string(),
                })?;
        }
        Ok(position)
    }

    /// 导出人类可读棋谱文本。
    #[must_use]
    pub fn export_text(&self) -> String {
        notation::export_record(self)
    }

    /// 严格解析棋谱文本。
    pub fn import_text(text: &str) -> Result<Self, SessionError> {
        notation::import_record(text)
    }

    /// 序列化为裸数据 JSON（不含版本信封）。
    ///
    /// 用于文本交换；落盘请使用 [`GameRecord::save`]，后者会额外包一层
    /// `{"version":1,"data":...}` 信封。
    pub fn to_json(&self) -> Result<String, SessionError> {
        serde_json::to_string(self)
            .map_err(|err| SessionError::Parse(format!("序列化棋谱失败：{err}")))
    }

    /// 从裸数据 JSON 反序列化，并校验初始局面与着法可完整重放。
    ///
    /// 兼容 [`GameRecord::to_json`] 与旧版棋谱文件；带版本信封的文件请用
    /// [`GameRecord::load`] 读取。
    pub fn from_json(text: &str) -> Result<Self, SessionError> {
        let record: Self = serde_json::from_str(text)
            .map_err(|err| SessionError::Parse(format!("解析 JSON 棋谱失败：{err}")))?;
        record.validate()?;
        Ok(record)
    }

    /// 原子保存到文件（版本信封 + 美化 JSON）。
    pub fn save(&self, path: &Path) -> Result<(), SessionError> {
        xq_store::save_versioned(path, RECORD_VERSION, self)?;
        Ok(())
    }

    /// 从文件读取并校验。
    ///
    /// 兼容旧版无版本信封的裸 JSON；文件不存在时报 `Io` 错误。
    pub fn load(path: &Path) -> Result<Self, SessionError> {
        let Some(record) =
            xq_store::load_versioned::<Self>(path, RECORD_VERSION, |_, value| Ok(value))?
        else {
            return Err(SessionError::Io(io::Error::new(
                io::ErrorKind::NotFound,
                "棋谱文件不存在",
            )));
        };
        record.validate()?;
        Ok(record)
    }

    fn validate(&self) -> Result<(), SessionError> {
        self.position_at(self.moves.len())?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use xq_core::START_FEN;

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    /// 进程唯一的临时文件，析构时 best-effort 清理。
    struct TempFile(PathBuf);

    impl TempFile {
        fn new() -> Self {
            let unique = format!(
                "xq-session-test-{}-{}.json",
                std::process::id(),
                COUNTER.fetch_add(1, Ordering::Relaxed)
            );
            TempFile(std::env::temp_dir().join(unique))
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempFile {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }

    fn legal_sequence(initial: Position, count: usize) -> Vec<Move> {
        let mut position = initial;
        let mut moves = Vec::new();
        for _ in 0..count {
            let mv = position.legal_moves()[0];
            position.make_move(mv).expect("动态选择的着法必须合法");
            moves.push(mv);
        }
        moves
    }

    fn record_with(initial: Position, count: usize) -> GameRecord {
        let moves = legal_sequence(initial, count);
        let mut record = GameRecord::new(initial);
        for mv in moves {
            record.push(mv);
        }
        record
    }

    fn replay(initial: Position, moves: &[Move], count: usize) -> Position {
        let mut position = initial;
        for mv in &moves[..count] {
            position.make_move(*mv).expect("预设着法必须合法");
        }
        position
    }

    #[test]
    fn position_at_matches_sequential_replay_from_startpos() {
        let initial = Position::startpos();
        let moves = legal_sequence(initial, 8);
        let record = record_with(initial, 8);

        for ply in 0..=moves.len() {
            assert_eq!(
                record.position_at(ply).expect("复盘位置合法"),
                replay(initial, &moves, ply)
            );
        }
        assert!(record.position_at(moves.len() + 1).is_err());
    }

    #[test]
    fn position_at_matches_replay_from_custom_fen() {
        let fen = "3k5/9/9/9/9/9/9/9/9/4K4 w - - 0 1";
        let initial = parse_xiangqi_fen(fen).expect("自定义 FEN 合法");
        let moves = legal_sequence(initial, 6);
        let record = record_with(initial, 6);

        for ply in 0..=moves.len() {
            assert_eq!(
                record.position_at(ply).expect("复盘位置合法"),
                replay(initial, &moves, ply)
            );
        }
    }

    #[test]
    fn export_import_roundtrip_preserves_everything() {
        let mut record = record_with(Position::startpos(), 6);
        record.metadata = GameMetadata {
            red: Some("红方".to_string()),
            black: Some("黑方".to_string()),
            event: Some("测试 \"杯\"".to_string()),
            date: Some("2026.11.28".to_string()),
        };

        let text = record.export_text();
        assert!(text.contains("[Event \"测试 \\\"杯\\\"\"]"));
        assert!(text.contains("[Red \"红方\"]"));
        assert!(text.contains("[Black \"黑方\"]"));
        assert!(text.contains("[Date \"2026.11.28\"]"));
        assert!(text.contains("[FEN \""));
        assert!(text.contains("[Result \""));

        let imported = GameRecord::import_text(&text).expect("导出文本必须可导入");
        assert_eq!(imported.initial_fen, record.initial_fen);
        assert_eq!(imported.metadata, record.metadata);
        assert_eq!(imported.moves, record.moves);
    }

    #[test]
    fn export_import_roundtrip_with_black_to_move() {
        let fen = "3k5/9/9/9/9/9/9/9/9/4K4 b - - 1 1";
        let initial = parse_xiangqi_fen(fen).expect("自定义 FEN 合法");
        let record = record_with(initial, 5);

        let text = record.export_text();
        assert!(text.contains("1. ... "));
        let mut imported = GameRecord::import_text(&text).expect("黑先文本可导入");
        // 导出会按终局局面写入 Result，导入后保存在 result 字段；其余字段必须完全一致。
        imported.result = record.result.clone();
        assert_eq!(imported, record);
    }

    #[test]
    fn json_roundtrip_preserves_record() {
        let mut record = record_with(Position::startpos(), 5);
        record.metadata.event = Some("JSON 往返".to_string());

        let json = record.to_json().expect("序列化成功");
        let restored = GameRecord::from_json(&json).expect("反序列化成功");
        assert_eq!(restored, record);
    }

    #[test]
    fn from_json_rejects_invalid_records() {
        assert!(GameRecord::from_json("{not json").is_err());

        let illegal_move =
            format!(r#"{{"initial_fen":"{START_FEN}","metadata":{{}},"moves":["a3a2"]}}"#);
        assert!(matches!(
            GameRecord::from_json(&illegal_move),
            Err(SessionError::IllegalMove { ply: 0, .. })
        ));

        let bad_fen = r#"{"initial_fen":"bad","metadata":{},"moves":[]}"#;
        assert!(matches!(
            GameRecord::from_json(bad_fen),
            Err(SessionError::Fen(_))
        ));
    }

    #[test]
    fn failed_import_does_not_mutate_existing_record() {
        let mut record = record_with(Position::startpos(), 2);
        let before = record.clone();
        let err = GameRecord::import_text("1. a3a2\n").expect_err("非法着法必须被拒绝");
        assert!(matches!(err, SessionError::IllegalMove { ply: 0, .. }));
        assert_eq!(record, before);

        record.push(record.moves[0].parse::<Move>().expect("可解析"));
        assert_eq!(record.moves.len(), 3);
    }

    #[test]
    fn save_and_load_roundtrip() {
        let file = TempFile::new();
        let mut record = record_with(Position::startpos(), 4);
        record.metadata.red = Some("保存测试".to_string());

        record.save(file.path()).expect("保存成功");
        let loaded = GameRecord::load(file.path()).expect("读取成功");
        assert_eq!(loaded, record);
    }

    #[test]
    fn load_missing_file_reports_io_error() {
        let file = TempFile::new();
        assert!(matches!(
            GameRecord::load(file.path()),
            Err(SessionError::Io(_))
        ));
    }

    #[test]
    fn save_writes_versioned_envelope() {
        let file = TempFile::new();
        let record = record_with(Position::startpos(), 2);

        record.save(file.path()).expect("保存成功");
        let text = fs::read_to_string(file.path()).expect("读取文件");
        let value: serde_json::Value = serde_json::from_str(&text).expect("合法 JSON");
        assert_eq!(value["version"], 1);
        assert_eq!(
            value["data"]["moves"],
            serde_json::json!(record.moves),
            "数据应位于 data 字段内"
        );
        assert!(
            value.get("initial_fen").is_none(),
            "顶层不应出现裸字段，避免与旧格式混淆"
        );
    }

    #[test]
    fn load_accepts_legacy_bare_json() {
        let file = TempFile::new();
        let record = record_with(Position::startpos(), 3);
        fs::write(file.path(), record.to_json().expect("裸 JSON")).expect("写入旧格式文件");

        let loaded = GameRecord::load(file.path()).expect("旧格式必须可读取");
        assert_eq!(loaded, record);
    }

    #[test]
    fn load_rejects_corrupt_file() {
        let file = TempFile::new();
        fs::write(file.path(), "{not json").expect("写入损坏文件");
        assert!(matches!(
            GameRecord::load(file.path()),
            Err(SessionError::Parse(_))
        ));
    }

    #[test]
    fn to_json_remains_bare_data() {
        let record = record_with(Position::startpos(), 1);
        let value: serde_json::Value =
            serde_json::from_str(&record.to_json().expect("序列化成功")).expect("合法 JSON");

        assert!(value.get("version").is_none(), "to_json 不应包含版本信封");
        assert!(value.get("initial_fen").is_some());
        let restored = GameRecord::from_json(&record.to_json().expect("序列化成功"))
            .expect("裸 JSON 可反序列化");
        assert_eq!(restored, record);
    }
}
