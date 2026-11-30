//! 残局题库：题目模型、参考解法校验、提示与进度持久化。
//!
//! 题库以内置 JSON（`puzzles.json`）描述，题目局面使用标准中国象棋 FEN，
//! 参考解法使用 `xq-core` 的坐标记谱（如 `a1e1`），每一手都可由规则引擎复现。

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};
use xq_core::{Color, Move, Position, parse_xiangqi_fen};

use crate::error::SessionError;

/// 残局进度文件格式版本。
const PROGRESS_VERSION: u32 = 1;

/// 内置题库的原始 JSON 文本。
const BUNDLED_PUZZLES_JSON: &str = include_str!("../puzzles.json");

/// 解析后的内置题库，只初始化一次。
static BUNDLED: OnceLock<Vec<Puzzle>> = OnceLock::new();

/// 一道残局题。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Puzzle {
    /// 题目唯一标识，用于进度记录。
    pub id: String,
    /// 题名。
    pub name: String,
    /// 初始局面 FEN。
    pub fen: String,
    /// 目标描述，如「红先胜」。
    pub objective: String,
    /// 参考解法，坐标着法序列（如 `["a1e1"]`）。
    pub solution: Vec<String>,
    /// 可选文字提示。
    #[serde(default)]
    pub hint: Option<String>,
    /// 可选难度标签。
    #[serde(default)]
    pub difficulty: Option<String>,
}

impl Puzzle {
    /// 解析题目初始局面。
    pub fn initial_position(&self) -> Result<Position, SessionError> {
        parse_xiangqi_fen(&self.fen).map_err(SessionError::Fen)
    }

    /// 校验题目完整可用。
    ///
    /// 规则：FEN 合法、解法非空、每一手在当前局面合法、终局且胜方与
    /// `objective` 中的「红先胜 / 黑先胜」一致。目标无法识别时只要求已终局。
    pub fn validate(&self) -> Result<(), SessionError> {
        if self.solution.is_empty() {
            return Err(SessionError::Parse(format!(
                "残局题 `{}` 缺少参考解法",
                self.id
            )));
        }

        let mut position = self.initial_position()?;
        for (ply, text) in self.solution.iter().enumerate() {
            let mv = text.parse::<Move>().map_err(|err| {
                SessionError::Parse(format!(
                    "残局题 `{}` 第 {ply} 手 `{text}` 无法解析：{err}",
                    self.id
                ))
            })?;
            position
                .make_move(mv)
                .map_err(|err| SessionError::IllegalMove {
                    ply,
                    mv: text.clone(),
                    reason: err.to_string(),
                })?;
        }

        let status = position.status();
        if !status.is_over() {
            return Err(SessionError::Parse(format!(
                "残局题 `{}` 的参考解法未形成终局（当前状态 {status:?}）",
                self.id
            )));
        }

        if let Some(expected) = self.expected_winner()
            && status.winner() != Some(expected)
        {
            return Err(SessionError::Parse(format!(
                "残局题 `{}` 的目标为「{}」，但解法终局胜方为 {:?}",
                self.id,
                self.objective,
                status.winner()
            )));
        }

        Ok(())
    }

    /// 从目标描述中解析预期胜方；无法识别时返回 `None`。
    fn expected_winner(&self) -> Option<Color> {
        if self.objective.contains("红先胜") {
            Some(Color::Red)
        } else if self.objective.contains("黑先胜") {
            Some(Color::Black)
        } else {
            None
        }
    }
}

/// 返回内置残局题库。
///
/// 解析失败时返回空切片而不是 panic；测试保证内置 JSON 始终合法且至少 30 题。
#[must_use]
pub fn bundled_puzzles() -> &'static [Puzzle] {
    BUNDLED
        .get_or_init(|| serde_json::from_str(BUNDLED_PUZZLES_JSON).unwrap_or_default())
        .as_slice()
}

/// 一次落子的结果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PuzzleOutcome {
    /// 与参考解法一致，但尚未走到解法末尾。
    Correct,
    /// 走到参考解法末尾，题目完成。
    Solved,
    /// 与参考解法不一致；附带期望的下一手坐标文本。
    WrongMove {
        /// 期望的着法文本（如 `a1e1`）。
        expected: String,
    },
}

/// 一道残局的作答会话。
#[derive(Clone, Debug)]
pub struct PuzzleSession {
    /// 题目本身。
    puzzle: Puzzle,
    /// 初始局面，`reset` 时复用。
    initial: Position,
    /// 当前局面。
    position: Position,
    /// 已正确走出的步数，也即下一手在 `solution` 中的下标。
    index: usize,
    /// 本次作答已请求的提示次数。
    hints_used: u32,
}

impl PuzzleSession {
    /// 创建作答会话；题目会先经过 [`Puzzle::validate`] 校验。
    pub fn new(puzzle: Puzzle) -> Result<Self, SessionError> {
        puzzle.validate()?;
        let initial = puzzle.initial_position()?;
        Ok(Self {
            puzzle,
            initial,
            position: initial,
            index: 0,
            hints_used: 0,
        })
    }

    /// 尝试落子。
    ///
    /// 与 `solution[index]` 不一致时返回 [`PuzzleOutcome::WrongMove`] 且不改变局面；
    /// 一致时落子，走到解法末尾返回 [`PuzzleOutcome::Solved`]，否则返回
    /// [`PuzzleOutcome::Correct`]。已完成后再落子仍返回 `Solved`。
    pub fn try_move(&mut self, mv: Move) -> Result<PuzzleOutcome, SessionError> {
        let Some(expected_text) = self.puzzle.solution.get(self.index) else {
            return Ok(PuzzleOutcome::Solved);
        };
        let expected = expected_text.parse::<Move>().map_err(|err| {
            SessionError::Parse(format!(
                "残局题 `{}` 第 {} 手 `{expected_text}` 无法解析：{err}",
                self.puzzle.id, self.index
            ))
        })?;
        if mv != expected {
            return Ok(PuzzleOutcome::WrongMove {
                expected: expected_text.clone(),
            });
        }

        let mut next = self.position;
        next.make_move(mv)
            .map_err(|err| SessionError::IllegalMove {
                ply: self.index,
                mv: mv.to_string(),
                reason: err.to_string(),
            })?;
        self.position = next;
        self.index += 1;

        if self.index == self.puzzle.solution.len() {
            Ok(PuzzleOutcome::Solved)
        } else {
            Ok(PuzzleOutcome::Correct)
        }
    }

    /// 返回下一手的（起点, 终点）文本，并把本次提示计数加一；已完成时返回 `None`。
    pub fn hint(&mut self) -> Option<(String, String)> {
        let text = self.puzzle.solution.get(self.index)?;
        let mv = text.parse::<Move>().ok()?;
        self.hints_used += 1;
        Some((mv.from.to_string(), mv.to.to_string()))
    }

    /// 回到初始局面，并清空本次提示计数。
    pub fn reset(&mut self) {
        self.position = self.initial;
        self.index = 0;
        self.hints_used = 0;
    }

    /// 当前局面。
    #[must_use]
    pub fn position(&self) -> Position {
        self.position
    }

    /// 进度：已走步数与总步数。
    #[must_use]
    pub fn progress(&self) -> (usize, usize) {
        (self.index, self.puzzle.solution.len())
    }

    /// 本次作答已使用的提示次数。
    #[must_use]
    pub fn hints_used(&self) -> u32 {
        self.hints_used
    }

    /// 题目引用。
    #[must_use]
    pub fn puzzle(&self) -> &Puzzle {
        &self.puzzle
    }
}

/// 闯关进度：已解题目集合与每题提示次数。
///
/// 序列化为 JSON 时形如 `{"solved":["id"],"hints":{"id":2}}`；
/// 使用 `BTreeSet` / `BTreeMap` 保证输出顺序稳定。
/// 落盘时外层再包一层 `{"version":1,"data":...}` 信封。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PuzzleProgress {
    /// 已解出的题目 id。
    pub solved: BTreeSet<String>,
    /// 每道题累计使用的提示次数。
    pub hints: BTreeMap<String, u32>,
}

impl PuzzleProgress {
    /// 标记题目已解出。
    pub fn mark_solved(&mut self, id: &str) {
        self.solved.insert(id.to_string());
    }

    /// 题目是否已解出。
    #[must_use]
    pub fn is_solved(&self, id: &str) -> bool {
        self.solved.contains(id)
    }

    /// 按给定顺序返回第一个未解出的题目 id；全部解出时返回 `None`。
    #[must_use]
    pub fn next_unsolved<'a>(&self, ids: &'a [String]) -> Option<&'a str> {
        ids.iter()
            .map(String::as_str)
            .find(|id| !self.is_solved(id))
    }

    /// 记录一次提示请求。
    pub fn record_hint(&mut self, id: &str) {
        *self.hints.entry(id.to_string()).or_insert(0) += 1;
    }

    /// 原子保存到 JSON 文件（版本信封 + 美化 JSON）。
    pub fn save(&self, path: &Path) -> Result<(), SessionError> {
        xq_store::save_versioned(path, PROGRESS_VERSION, self)?;
        Ok(())
    }

    /// 从 JSON 文件读取。
    ///
    /// 文件不存在时视为空进度（首次运行），兼容旧版无版本信封的裸 JSON；
    /// 其余读取或解析错误原样返回。
    pub fn load(path: &Path) -> Result<Self, SessionError> {
        let progress =
            xq_store::load_versioned::<Self>(path, PROGRESS_VERSION, |_, value| Ok(value))?;
        Ok(progress.unwrap_or_default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use xq_core::Status;

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    /// 进程唯一的临时文件，析构时 best-effort 清理。
    struct TempFile(PathBuf);

    impl TempFile {
        fn new() -> Self {
            let unique = format!(
                "xq-session-puzzle-{}-{}.json",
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

    /// 合法且终局的三手示例，用于覆盖多步进度。
    fn three_ply_puzzle() -> Puzzle {
        Puzzle {
            id: "test-mate-in-two".to_string(),
            name: "测试：两步杀".to_string(),
            fen: "3ckc3/9/9/9/9/9/9/9/R8/3K5 w - - 0 1".to_string(),
            objective: "红先胜".to_string(),
            solution: vec!["a1a2".to_string(), "d9c9".to_string(), "a2e2".to_string()],
            hint: None,
            difficulty: None,
        }
    }

    fn first_bundled() -> Puzzle {
        bundled_puzzles().first().expect("内置题库非空").clone()
    }

    fn parse(text: &str) -> Move {
        text.parse::<Move>().expect("测试着法可解析")
    }

    #[test]
    fn bundled_puzzles_are_valid_and_mate() {
        let puzzles = bundled_puzzles();
        assert!(puzzles.len() >= 30, "内置题库至少 30 题");

        let mut ids = BTreeSet::new();
        for puzzle in puzzles {
            assert!(ids.insert(puzzle.id.clone()), "题目 id 重复：{}", puzzle.id);
            puzzle
                .validate()
                .unwrap_or_else(|err| panic!("题目 `{}` 校验失败：{err}", puzzle.id));

            let mut position = puzzle.initial_position().expect("初始局面合法");
            for (ply, text) in puzzle.solution.iter().enumerate() {
                let mv = text.parse::<Move>().expect("解法着法可解析");
                position.make_move(mv).unwrap_or_else(|err| {
                    panic!("题目 `{}` 第 {ply} 手 `{text}` 非法：{err}", puzzle.id)
                });
            }
            let status = position.status();
            assert!(
                matches!(status, Status::Checkmate { .. }),
                "题目 `{}` 应以将死结束，实际 {status:?}",
                puzzle.id
            );
            let expected = puzzle.expected_winner();
            assert_eq!(
                status.winner(),
                expected,
                "题目 `{}` 胜方应与目标一致",
                puzzle.id
            );
        }
    }

    #[test]
    fn correct_sequence_reports_correct_then_solved() {
        let puzzle = three_ply_puzzle();
        let mut session = PuzzleSession::new(puzzle.clone()).expect("题目合法");

        for (index, text) in puzzle.solution.iter().enumerate() {
            let outcome = session.try_move(parse(text)).expect("落子成功");
            if index + 1 == puzzle.solution.len() {
                assert_eq!(outcome, PuzzleOutcome::Solved);
            } else {
                assert_eq!(outcome, PuzzleOutcome::Correct);
            }
            assert_eq!(session.progress(), (index + 1, puzzle.solution.len()));
        }

        // 已完成后再落子保持 Solved，且不改变进度。
        assert_eq!(
            session.try_move(parse("a2e2")).expect("落子成功"),
            PuzzleOutcome::Solved
        );
        assert_eq!(session.progress(), (3, 3));
    }

    #[test]
    fn wrong_move_keeps_position_and_progress() {
        let mut session = PuzzleSession::new(three_ply_puzzle()).expect("题目合法");
        let before_position = session.position();
        let before_progress = session.progress();

        let outcome = session.try_move(parse("a1a3")).expect("比较成功");
        assert_eq!(
            outcome,
            PuzzleOutcome::WrongMove {
                expected: "a1a2".to_string()
            }
        );
        assert_eq!(session.position(), before_position);
        assert_eq!(session.progress(), before_progress);
        assert_eq!(session.hints_used(), 0);

        // 错误着法之后仍可继续走正确着法。
        assert_eq!(
            session.try_move(parse("a1a2")).expect("落子成功"),
            PuzzleOutcome::Correct
        );
    }

    #[test]
    fn hint_reports_next_move_and_counts_until_solved() {
        let puzzle = three_ply_puzzle();
        let mut session = PuzzleSession::new(puzzle.clone()).expect("题目合法");

        assert_eq!(session.hint(), Some(("a1".to_string(), "a2".to_string())));
        assert_eq!(session.hints_used(), 1);
        assert_eq!(session.hint(), Some(("a1".to_string(), "a2".to_string())));
        assert_eq!(session.hints_used(), 2);

        for text in &puzzle.solution {
            session.try_move(parse(text)).expect("落子成功");
        }
        assert_eq!(session.hint(), None);
        assert_eq!(session.hints_used(), 2);
    }

    #[test]
    fn reset_restores_initial_state() {
        let puzzle = three_ply_puzzle();
        let initial = puzzle.initial_position().expect("初始局面合法");
        let mut session = PuzzleSession::new(puzzle).expect("题目合法");

        session.try_move(parse("a1a2")).expect("落子成功");
        let _ = session.hint();
        assert_eq!(session.progress(), (1, 3));

        session.reset();
        assert_eq!(session.position(), initial);
        assert_eq!(session.progress(), (0, 3));
        assert_eq!(session.hints_used(), 0);
    }

    #[test]
    fn progress_json_and_file_roundtrip() {
        let mut progress = PuzzleProgress::default();
        progress.mark_solved("alpha");
        progress.mark_solved("beta");
        progress.record_hint("alpha");
        progress.record_hint("alpha");
        progress.record_hint("beta");

        assert!(progress.is_solved("alpha"));
        assert!(!progress.is_solved("gamma"));
        assert_eq!(progress.hints.get("alpha"), Some(&2));

        let json = serde_json::to_string(&progress).expect("序列化成功");
        let restored: PuzzleProgress = serde_json::from_str(&json).expect("反序列化成功");
        assert_eq!(restored, progress);

        let file = TempFile::new();
        progress.save(file.path()).expect("保存成功");
        let loaded = PuzzleProgress::load(file.path()).expect("读取成功");
        assert_eq!(loaded, progress);
    }

    #[test]
    fn load_missing_file_returns_empty_progress() {
        let file = TempFile::new();
        assert_eq!(
            PuzzleProgress::load(file.path()).expect("缺省文件按空进度处理"),
            PuzzleProgress::default()
        );
    }

    #[test]
    fn load_corrupt_file_reports_parse_error() {
        let file = TempFile::new();
        fs::write(file.path(), "{not json").expect("写入临时文件");
        assert!(matches!(
            PuzzleProgress::load(file.path()),
            Err(SessionError::Parse(_))
        ));
    }

    #[test]
    fn save_writes_versioned_envelope() {
        let file = TempFile::new();
        let mut progress = PuzzleProgress::default();
        progress.mark_solved("alpha");
        progress.record_hint("alpha");

        progress.save(file.path()).expect("保存成功");
        let text = fs::read_to_string(file.path()).expect("读取文件");
        let value: serde_json::Value = serde_json::from_str(&text).expect("合法 JSON");
        assert_eq!(value["version"], 1);
        assert_eq!(value["data"]["solved"], serde_json::json!(["alpha"]));
    }

    #[test]
    fn load_accepts_legacy_bare_progress() {
        let file = TempFile::new();
        fs::write(file.path(), r#"{"solved":["legacy"],"hints":{"legacy":3}}"#)
            .expect("写入旧格式文件");

        let loaded = PuzzleProgress::load(file.path()).expect("旧格式必须可读取");
        assert!(loaded.is_solved("legacy"));
        assert_eq!(loaded.hints.get("legacy"), Some(&3));
    }

    #[test]
    fn load_newer_version_reports_parse_error() {
        let file = TempFile::new();
        fs::write(
            file.path(),
            r#"{"version":999,"data":{"solved":[],"hints":{}}}"#,
        )
        .expect("写入更高版本文件");

        assert!(matches!(
            PuzzleProgress::load(file.path()),
            Err(SessionError::Parse(_))
        ));
    }

    #[test]
    fn next_unsolved_skips_solved_ids() {
        let ids: Vec<String> = ["a", "b", "c"].into_iter().map(String::from).collect();
        let mut progress = PuzzleProgress::default();
        assert_eq!(progress.next_unsolved(&ids), Some("a"));

        progress.mark_solved("a");
        assert_eq!(progress.next_unsolved(&ids), Some("b"));

        progress.mark_solved("b");
        progress.mark_solved("c");
        assert_eq!(progress.next_unsolved(&ids), None);
    }

    #[test]
    fn solving_all_bundled_puzzles_marks_progress() {
        let puzzles = bundled_puzzles();
        let ids: Vec<String> = puzzles.iter().map(|puzzle| puzzle.id.clone()).collect();
        let mut progress = PuzzleProgress::default();

        for puzzle in puzzles {
            let mut session = PuzzleSession::new(puzzle.clone()).expect("题目合法");
            let total = puzzle.solution.len();
            for (index, text) in puzzle.solution.iter().enumerate() {
                let outcome = session.try_move(parse(text)).expect("解法合法");
                if index + 1 == total {
                    assert_eq!(outcome, PuzzleOutcome::Solved);
                }
            }
            progress.mark_solved(&puzzle.id);
        }

        assert_eq!(progress.next_unsolved(&ids), None);
    }

    #[test]
    fn invalid_puzzles_fail_validation() {
        let base = first_bundled();

        let mut bad_fen = base.clone();
        bad_fen.fen = "bad".to_string();
        assert!(matches!(bad_fen.validate(), Err(SessionError::Fen(_))));
        assert!(matches!(
            PuzzleSession::new(bad_fen),
            Err(SessionError::Fen(_))
        ));

        let mut empty_solution = base.clone();
        empty_solution.solution.clear();
        assert!(matches!(
            empty_solution.validate(),
            Err(SessionError::Parse(_))
        ));

        let mut illegal_solution = base.clone();
        illegal_solution.solution = vec!["a0a1".to_string()];
        assert!(matches!(
            illegal_solution.validate(),
            Err(SessionError::IllegalMove { ply: 0, .. })
        ));

        let mut unfinished = base.clone();
        unfinished.solution = vec!["a1a2".to_string()];
        assert!(matches!(unfinished.validate(), Err(SessionError::Parse(_))));

        let mut wrong_winner = base;
        wrong_winner.objective = "黑先胜".to_string();
        assert!(matches!(
            wrong_winner.validate(),
            Err(SessionError::Parse(_))
        ));
    }
}
