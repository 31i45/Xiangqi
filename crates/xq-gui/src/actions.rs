//! 对局交互：把键盘/鼠标与面板操作翻译为 [`Command`] 并更新界面状态。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::TryRecvError;
use std::time::Duration;

use egui::Key;
use serde::{Deserialize, Serialize};
use xq_core::{Board, Color, Move, Piece, PieceKind, Position, Square, Status, parse_xiangqi_fen};
use xq_play::{
    ClockSnapshot, Command, MatchConfig, Mode as PlayMode, PeerStatus, PikafishConfig, Play,
    PlayEvent, PuzzleProgress, TimeControl, probe_engine,
};

use crate::app::{Mode, ReviewJob, XiangqiApp, local_play};
use crate::input::{self, UiAction};
use crate::labels::{color_name, piece_text, status_text};
use crate::prefs;
use crate::sound::Cue;

/// 自动恢复点格式版本。
const RECOVERY_VERSION: u32 = 1;

/// 「最近对局」目录中自动副本的保留数量上限。
///
/// 每次保存棋谱都会追加一份副本，若不清理会无限增长；只保留最新的若干份，
/// 既满足回看需求，也让目录大小有上界。
const RECENT_COPY_LIMIT: usize = 20;

/// 剩余时间低于该阈值时发出低时提醒（毫秒）。
pub(crate) const LOW_TIME_WARNING_MS: u64 = 10_000;

/// 判断当前快照是否需要发出低时提醒；每方每局只提醒一次。
///
/// 暂停计时（`active == None`）时不提醒，继续计时后由当前计时方触发；
/// 时间回到阈值以上会重置该方的提醒状态。
fn low_time_warning(clock: &ClockSnapshot, warned: &mut [bool; 2]) -> Option<Color> {
    for (index, (color, remaining)) in [(Color::Red, clock.red_ms), (Color::Black, clock.black_ms)]
        .iter()
        .enumerate()
    {
        if *remaining > LOW_TIME_WARNING_MS {
            warned[index] = false;
            continue;
        }
        if warned[index] || clock.active != Some(*color) {
            continue;
        }
        warned[index] = true;
        return Some(*color);
    }
    None
}

/// 常用让子/教学局面：标准开局移除黑方指定棋子。
///
/// 让子局面仍由红方先行；用于在本地人机对局中练习少子方或体验优势局面。
pub(crate) const HANDICAP_PRESETS: [(&str, &str); 3] = [
    (
        "黑方少双马",
        "r1bakab1r/9/1c5c1/p1p1p1p1p/9/9/P1P1P1P1P/1C5C1/9/RNBAKABNR w - - 0 1",
    ),
    (
        "黑方少双车",
        "1nbakabn1/9/1c5c1/p1p1p1p1p/9/9/P1P1P1P1P/1C5C1/9/RNBAKABNR w - - 0 1",
    ),
    (
        "黑方少车马炮",
        "2bakab2/9/9/p1p1p1p1p/9/9/P1P1P1P1P/1C5C1/9/RNBAKABNR w - - 0 1",
    ),
];

/// 可视化摆棋编辑器。
///
/// 只保存编辑中的棋盘、画笔、行棋方与最近一次校验错误；不触碰当前对局。
#[derive(Clone, Debug)]
pub(crate) struct BoardEditor {
    /// 编辑中的棋盘。
    pub(crate) board: Board,
    /// 当前画笔；`None` 表示橡皮擦。
    pub(crate) palette: Option<Piece>,
    /// 新局面的行棋方。
    pub(crate) side_to_move: Color,
    /// 最近一次校验错误；成功放置或切换时清空。
    pub(crate) error: Option<String>,
}

impl BoardEditor {
    /// 以标准开局打开编辑器，默认画笔为红帅。
    pub(crate) fn new() -> Self {
        Self {
            board: Board::startpos(),
            palette: Some(Piece::new(Color::Red, PieceKind::King)),
            side_to_move: Color::Red,
            error: None,
        }
    }

    /// 在坐标上放置当前画笔；橡皮擦即清空。
    pub(crate) fn place(&mut self, square: Square) {
        self.board.set(square, self.palette);
        self.error = None;
    }

    /// 清空棋盘，便于从零开始摆棋。
    pub(crate) fn clear(&mut self) {
        self.board = Board::empty();
        self.error = None;
    }

    /// 恢复标准开局与红方先行。
    pub(crate) fn standard(&mut self) {
        *self = Self::new();
    }

    /// 载入一个现有局面继续摆棋；用于从复盘或当前对局微调。
    pub(crate) fn load_from(&mut self, position: &Position) {
        self.board = *position.board();
        self.side_to_move = position.side_to_move();
        self.error = None;
    }

    /// 把编辑中的棋盘转换为可开局局面；非法时返回中文原因。
    pub(crate) fn to_position(&self) -> Result<Position, String> {
        let count = |color: Color, kind: PieceKind| {
            self.board
                .pieces()
                .filter(|(_, piece)| piece.color == color && piece.kind == kind)
                .count()
        };
        for color in [Color::Red, Color::Black] {
            let kings = count(color, PieceKind::King);
            if kings != 1 {
                return Err(format!(
                    "{}必须恰好有一个将/帅（当前 {} 个）",
                    color_name(color),
                    kings
                ));
            }
        }
        let limits = [
            (PieceKind::Advisor, 2),
            (PieceKind::Elephant, 2),
            (PieceKind::Chariot, 2),
            (PieceKind::Horse, 2),
            (PieceKind::Cannon, 2),
            (PieceKind::Pawn, 5),
        ];
        for color in [Color::Red, Color::Black] {
            for (kind, limit) in limits {
                let placed = count(color, kind);
                if placed > limit {
                    return Err(format!(
                        "{}最多 {} 个（当前 {} 个）",
                        piece_text(Piece::new(color, kind)),
                        limit,
                        placed
                    ));
                }
            }
        }
        for (square, piece) in self.board.pieces() {
            match piece.kind {
                PieceKind::King | PieceKind::Advisor if !in_palace(piece.color, square) => {
                    return Err(format!("{}必须在九宫内", piece_text(piece)));
                }
                PieceKind::Elephant if !on_own_side(piece.color, square) => {
                    return Err(format!("{}必须在本方半场", piece_text(piece)));
                }
                PieceKind::Pawn
                    if (piece.color == Color::Red && square.rank == 0)
                        || (piece.color == Color::Black && square.rank == 9) =>
                {
                    return Err(format!("{}不能在底线", piece_text(piece)));
                }
                _ => {}
            }
        }
        // 轮走方可以被将军；但另一方不能已经被将军，否则轮走方可以直接吃将。
        let opponent = self.side_to_move.opposite();
        if Position::new(self.board, opponent).is_in_check() {
            return Err("局面非法：轮到走子的一方可以直接吃掉对方将/帅".to_string());
        }
        Ok(Position::new(self.board, self.side_to_move))
    }
}

/// 坐标是否位于该方九宫。
fn in_palace(color: Color, square: Square) -> bool {
    (3..=5).contains(&square.file)
        && match color {
            Color::Red => (0..=2).contains(&square.rank),
            Color::Black => (7..=9).contains(&square.rank),
        }
}

/// 坐标是否位于该方半场。
fn on_own_side(color: Color, square: Square) -> bool {
    match color {
        Color::Red => square.rank <= 4,
        Color::Black => square.rank >= 5,
    }
}

/// 恢复点中的对局模式。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum RecoveryMode {
    /// 本地双人。
    Local,
    /// 人机对战。
    Ai,
    /// 残局挑战。
    Puzzle,
}

/// 恢复点中的时间制。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct RecoveryTimeControl {
    /// 每方初始毫秒。
    initial_ms: u64,
    /// 每步加秒毫秒。
    increment_ms: u64,
}

/// 恢复点中的外部引擎搜索上限。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct RecoveryEnginePrefs {
    /// 最大搜索深度。
    depth: u32,
    /// 最长搜索时间（毫秒）。
    time_ms: u64,
    /// 搜索线程数。
    threads: u8,
}

impl From<prefs::EnginePrefs> for RecoveryEnginePrefs {
    fn from(prefs: prefs::EnginePrefs) -> Self {
        Self {
            depth: prefs.depth,
            time_ms: prefs.time_ms,
            threads: prefs.threads,
        }
    }
}

impl From<RecoveryEnginePrefs> for prefs::EnginePrefs {
    fn from(prefs: RecoveryEnginePrefs) -> Self {
        Self {
            depth: prefs.depth,
            time_ms: prefs.time_ms,
            threads: prefs.threads,
        }
    }
}

/// 自动恢复点：模式、棋谱、计时与引擎配置。
///
/// 以版本化 JSON 落盘；旧版裸棋谱 JSON 恢复点仍按本地复盘兼容读取。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct RecoveryPoint {
    /// 格式版本。
    version: u32,
    /// 对局模式。
    mode: RecoveryMode,
    /// AI 执方，`"red"` 或 `"black"`。
    #[serde(default)]
    ai_color: Option<String>,
    /// AI 棋力档位，例如 `"l5"`。
    #[serde(default)]
    strength: Option<String>,
    /// 残局题 id。
    #[serde(default)]
    puzzle_id: Option<String>,
    /// 可无损往返的棋谱文本。
    record_text: String,
    /// 棋谱着法数，用于判断残局是否有作答。
    #[serde(default)]
    move_count: usize,
    /// 时间制；`None` 表示不限时。
    #[serde(default)]
    time_control: Option<RecoveryTimeControl>,
    /// 红方剩余毫秒。
    #[serde(default)]
    red_ms: u64,
    /// 黑方剩余毫秒。
    #[serde(default)]
    black_ms: u64,
    /// 外部引擎可执行文件路径引用。
    #[serde(default)]
    engine_bin: Option<String>,
    /// 外部引擎搜索上限。
    #[serde(default)]
    engine: Option<RecoveryEnginePrefs>,
    /// 引擎回退说明。
    #[serde(default)]
    engine_note: Option<String>,
}

impl RecoveryPoint {
    /// 从当前应用状态收集恢复点。
    fn capture(app: &XiangqiApp) -> Self {
        let snapshot = app.game.snapshot();
        let mode = match app.mode {
            Mode::Ai => RecoveryMode::Ai,
            Mode::Puzzle => RecoveryMode::Puzzle,
            Mode::Local | Mode::Lan => RecoveryMode::Local,
        };
        let (ai_color, strength) = match mode {
            RecoveryMode::Ai => (
                snapshot
                    .my_color
                    .map(|color| color_key(color.opposite()).to_string()),
                snapshot.strength.map(|level| format!("l{}", level.index())),
            ),
            RecoveryMode::Local | RecoveryMode::Puzzle => (None, None),
        };
        let puzzle_id = match mode {
            RecoveryMode::Puzzle => snapshot.puzzle.map(|puzzle| puzzle.id),
            RecoveryMode::Local | RecoveryMode::Ai => None,
        };
        let (time_control, red_ms, black_ms) = match snapshot.clock {
            Some(clock) => (
                Some(RecoveryTimeControl {
                    initial_ms: clock.initial_ms,
                    increment_ms: clock.increment_ms,
                }),
                clock.red_ms,
                clock.black_ms,
            ),
            None => (None, 0, 0),
        };
        let engine_bin = {
            let text = app.engine_bin_text.trim();
            (!text.is_empty()).then(|| text.to_string())
        };
        Self {
            version: RECOVERY_VERSION,
            mode,
            ai_color,
            strength,
            puzzle_id,
            record_text: app.game.export_text(),
            move_count: snapshot.moves.len(),
            time_control,
            red_ms,
            black_ms,
            engine_bin,
            engine: app.engine_prefs.map(RecoveryEnginePrefs::from),
            engine_note: snapshot.engine_note,
        }
    }

    /// 恢复点中的时间制。
    fn control(&self) -> Option<TimeControl> {
        self.time_control
            .map(|control| TimeControl::new(control.initial_ms, control.increment_ms))
    }

    /// 恢复点中的 AI 执方；缺失时按默认黑方。
    fn ai_color(&self) -> Color {
        self.ai_color
            .as_deref()
            .and_then(color_from_key)
            .unwrap_or(Color::Black)
    }

    /// 恢复点中的棋力档位；缺失或非法时按默认档位。
    fn strength(&self) -> xq_play::StrengthLevel {
        self.strength
            .as_deref()
            .and_then(|text| text.parse().ok())
            .unwrap_or(prefs::DEFAULT_STRENGTH)
    }

    /// 恢复点中的外部引擎路径。
    fn engine_bin(&self) -> Option<PathBuf> {
        self.engine_bin.as_deref().map(PathBuf::from)
    }

    /// 恢复点中的引擎上限。
    fn engine_prefs(&self) -> Option<prefs::EnginePrefs> {
        self.engine.map(prefs::EnginePrefs::from)
    }
}

/// 颜色的稳定文本键。
fn color_key(color: Color) -> &'static str {
    match color {
        Color::Red => "red",
        Color::Black => "black",
    }
}

/// 由文本键解析颜色。
fn color_from_key(text: &str) -> Option<Color> {
    match text {
        "red" => Some(Color::Red),
        "black" => Some(Color::Black),
        _ => None,
    }
}

/// 原子写入恢复点：先写同目录临时文件，再 rename 覆盖。
///
/// 任一步骤失败都不会破坏原恢复点文件。
fn write_recovery_point(path: &Path, point: &RecoveryPoint) -> Result<(), String> {
    let json =
        serde_json::to_string_pretty(point).map_err(|err| format!("序列化恢复点失败：{err}"))?;
    let parent = path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .ok_or_else(|| "恢复点路径缺少父目录".to_string())?;
    fs::create_dir_all(parent).map_err(|err| format!("创建恢复点目录失败：{err}"))?;

    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    let temp = parent.join(format!(
        ".{}.{}.{}.tmp",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("recovery"),
        std::process::id(),
        stamp
    ));
    if let Err(err) = fs::write(&temp, json) {
        let _ = fs::remove_file(&temp);
        return Err(format!("写入恢复点失败：{err}"));
    }
    if let Err(err) = fs::rename(&temp, path) {
        let _ = fs::remove_file(&temp);
        return Err(format!("写入恢复点失败：{err}"));
    }
    Ok(())
}

/// 只保留最新的 [`RECENT_COPY_LIMIT`] 份自动对局副本。
///
/// 仅处理本程序生成的 `game-<毫秒>.json`，不会删除用户手动保存到该目录的其他棋谱。
fn prune_recent_copies(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut copies: Vec<(std::time::SystemTime, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if !is_generated_copy(&path) {
                return None;
            }
            entry
                .metadata()
                .ok()
                .and_then(|meta| meta.modified().ok())
                .map(|time| (time, path))
        })
        .collect();
    if copies.len() <= RECENT_COPY_LIMIT {
        return;
    }
    copies.sort_by_key(|(time, _)| std::cmp::Reverse(*time));
    for (_, path) in copies.into_iter().skip(RECENT_COPY_LIMIT) {
        let _ = fs::remove_file(path);
    }
}

/// 判断路径是否为本程序生成的自动对局副本 `game-<毫秒>.json`。
fn is_generated_copy(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    let Some(stem) = name.strip_suffix(".json") else {
        return false;
    };
    let Some(stamp) = stem.strip_prefix("game-") else {
        return false;
    };
    !stamp.is_empty() && stamp.bytes().all(|byte| byte.is_ascii_digit())
}

/// 需要二次确认的危险操作。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PendingAction {
    /// 认输。
    Resign,
    /// 退出人机对局。
    LeaveAiGame,
    /// 放弃当前棋谱并重开。
    Restart,
    /// 按面板选择开始新对局。
    NewGame,
    /// 应用自定义 FEN 起始局面。
    ApplyFen,
}

impl PendingAction {
    /// 确认对话框中的提示文本。
    pub(crate) const fn prompt(self) -> &'static str {
        match self {
            Self::Resign => "确定认输吗？本局将立即判负。",
            Self::LeaveAiGame => "确定退出当前人机对局吗？退出后将返回本地棋盘。",
            Self::Restart => "确定重开吗？当前棋谱将被清空。",
            Self::NewGame => "确定开始新对局吗？当前未结束的棋谱将被清空。",
            Self::ApplyFen => "确定应用自定义起始局面吗？当前棋谱将被清空。",
        }
    }
}

/// 复盘导航动作。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NavAction {
    /// 跳到起点。
    First,
    /// 后退一手。
    Back,
    /// 前进一手。
    Forward,
    /// 跳到末尾。
    Last,
}

impl XiangqiApp {
    /// 处理一个按键；返回 `true` 表示应退出程序。
    ///
    /// 语义与 TUI 一致：方向键移动光标、`Enter`/空格确认、`Esc` 取消选择
    /// 或退出、`u` 悔棋、`r` 重开、`T` 切换主题。
    pub fn handle_key(&mut self, key: Key) -> bool {
        // 确认框是模态的：只允许 Esc 取消；Enter/空格交给 egui 的焦点按钮，
        // 首次打开时焦点在「取消」，因此回车不会误确认危险操作。
        if self.pending_action.is_some() {
            if key == Key::Escape {
                self.cancel_confirm();
            }
            return false;
        }
        // 摆棋弹窗是模态的：只允许 Esc 关闭，其余快捷键全部让位。
        if self.editor.is_some() {
            if key == Key::Escape {
                self.cancel_board_editor();
            }
            return false;
        }
        match input::map_key(key) {
            Some(UiAction::MoveCursor { dx, dy }) => {
                // 翻转棋盘后方向键必须跟随视觉方向，而不是逻辑坐标。
                let (dx, dy) = if self.board_flipped {
                    (-dx, -dy)
                } else {
                    (dx, dy)
                };
                self.move_cursor(dx, dy);
                false
            }
            Some(UiAction::Confirm) => {
                self.confirm();
                false
            }
            Some(UiAction::Escape) => {
                if self.show_record_window {
                    // 棋谱窗口是优先于退出的可关闭浮层。
                    self.show_record_window = false;
                    self.message = Some("已关闭棋谱窗口".to_string());
                    false
                } else if self.selected.is_some() {
                    self.clear_selection();
                    self.message = Some("已取消选择".to_string());
                    false
                } else {
                    true
                }
            }
            Some(UiAction::Undo) => {
                self.undo();
                false
            }
            Some(UiAction::Restart) => {
                // 与面板「重开」一致：已有着法时先二次确认，残局与联机保持原语义。
                if self.mode != Mode::Puzzle && !self.is_online() && self.ply() > 0 {
                    self.request_confirm(PendingAction::Restart);
                } else {
                    self.restart();
                }
                false
            }
            Some(UiAction::ToggleTheme) => {
                self.set_theme(self.theme_kind.next());
                false
            }
            Some(UiAction::Hint) => {
                if self.is_online() {
                    self.message = Some("联机对局不支持提示".to_string());
                } else {
                    self.show_hint();
                }
                false
            }
            Some(UiAction::FlipBoard) => {
                self.set_board_flipped(!self.board_flipped);
                false
            }
            Some(UiAction::SpeakPosition) => {
                self.announce_position();
                false
            }
            None => false,
        }
    }

    /// 设置主题并尽力持久化；主题未变化时不写文件。
    pub(crate) fn set_theme(&mut self, kind: crate::theme::ThemeKind) {
        if self.theme_kind == kind {
            return;
        }
        self.theme_kind = kind;
        if let Some(path) = &self.theme_path {
            let _ = prefs::save_theme(path, kind);
        }
    }

    /// 设置音效开关并尽力持久化；状态未变化时不写文件。
    pub(crate) fn set_sound_enabled(&mut self, enabled: bool) {
        if self.sound.enabled() == enabled {
            return;
        }
        self.sound.set_enabled(enabled);
        // 开关变化后清除上一次试听结果，避免旧状态误导。
        self.sound_test_note = None;
        self.save_sound_prefs();
    }

    /// 设置音量百分比并尽力持久化；超出 0–100 的值会被钳制。
    pub(crate) fn set_sound_volume(&mut self, volume: u8) {
        let volume = volume.min(100);
        if self.sound.volume() == volume {
            return;
        }
        self.sound.set_volume(volume);
        self.sound_test_note = None;
        self.save_sound_prefs();
    }

    /// 把当前开关与音量一起写盘，避免只保存其中一个导致另一个被重置。
    fn save_sound_prefs(&self) {
        if let Some(path) = &self.sound_path {
            let _ = prefs::save_sound_prefs(
                path,
                prefs::SoundPrefs {
                    enabled: self.sound.enabled(),
                    volume: self.sound.volume(),
                },
            );
        }
    }

    /// 开关评估条与最佳着箭头；关闭时立即取消并清空评估。
    pub(crate) fn set_show_eval(&mut self, enabled: bool) {
        if self.show_eval == enabled {
            return;
        }
        self.show_eval = enabled;
        if !enabled {
            self.game.cancel_eval();
        }
        self.save_view_prefs();
    }

    /// 开关减少动效；落子动画与将军脉冲都会遵循该设置。
    pub(crate) fn set_reduce_motion(&mut self, enabled: bool) {
        if self.reduce_motion == enabled {
            return;
        }
        self.reduce_motion = enabled;
        if enabled {
            self.move_anim = None;
        }
        self.save_view_prefs();
    }

    /// 复制当前局面 FEN；复盘时复制游标所在局面，便于带到外部引擎分析。
    pub(crate) fn copy_position_fen(&mut self, ctx: &egui::Context) {
        ctx.copy_text(self.position().to_fen());
        self.message = Some("已复制当前局面 FEN".to_string());
    }

    /// 开关棋盘坐标；关闭后棋盘四边不再绘制坐标标签。
    pub(crate) fn set_show_coords(&mut self, enabled: bool) {
        if self.show_coords == enabled {
            return;
        }
        self.show_coords = enabled;
        self.save_view_prefs();
    }

    /// 翻转棋盘并记住视角；键盘 F 与面板复选框共用。
    pub(crate) fn set_board_flipped(&mut self, flipped: bool) {
        if self.board_flipped == flipped {
            return;
        }
        self.board_flipped = flipped;
        self.cursor_visible = false;
        self.save_view_prefs();
    }

    /// 写入视图偏好；无路径或写入失败时静默，不影响对局。
    fn save_view_prefs(&self) {
        let Some(path) = &self.view_path else {
            return;
        };
        let _ = prefs::save_view(
            path,
            prefs::ViewPrefs {
                show_eval: self.show_eval,
                reduce_motion: self.reduce_motion,
                show_coords: self.show_coords,
                flipped: self.board_flipped,
            },
        );
    }

    /// 关闭首启引导并写入标记文件，下次启动不再显示。
    pub(crate) fn dismiss_welcome(&mut self) {
        self.welcome_pending = false;
        if let Some(path) = prefs::default_welcome_path() {
            let _ = prefs::save_welcome(&path);
        }
    }

    /// 当前配置的外部引擎可执行文件路径。
    pub(crate) fn engine_bin(&self) -> Option<PathBuf> {
        let text = self.engine_bin_text.trim();
        (!text.is_empty()).then(|| PathBuf::from(text))
    }

    /// 当前是否为人机对局。
    pub(crate) fn is_ai(&self) -> bool {
        self.mode == Mode::Ai
    }

    /// 是否为联机对局。
    pub(crate) fn is_online(&self) -> bool {
        self.game.snapshot().role.is_some()
    }

    /// AI 执方；非人机对局返回 `None`。
    pub(crate) fn ai_color(&self) -> Option<Color> {
        if !self.is_ai() {
            return None;
        }
        self.game.snapshot().my_color.map(Color::opposite)
    }

    /// 残局闯关进度；非残局模式返回 `None`。
    pub(crate) fn puzzle_progress(&self) -> Option<&PuzzleProgress> {
        self.game.progress()
    }

    /// 当前残局题 id。
    pub(crate) fn puzzle_id(&self) -> Option<String> {
        self.game.snapshot().puzzle.map(|puzzle| puzzle.id)
    }

    /// 当前残局题已走正确步数。
    #[cfg(test)]
    pub(crate) fn puzzle_step(&self) -> usize {
        self.game.snapshot().puzzle.map_or(0, |puzzle| puzzle.step)
    }

    /// 当前残局题是否已解出。
    pub(crate) fn puzzle_solved(&self) -> bool {
        self.game
            .snapshot()
            .puzzle
            .is_some_and(|puzzle| puzzle.solved)
    }

    /// 当前残局本次作答已使用的提示次数。
    #[cfg(test)]
    pub(crate) fn puzzle_hints_used(&self) -> u32 {
        self.game
            .snapshot()
            .puzzle
            .map_or(0, |puzzle| puzzle.hints_used)
    }

    /// 当前对局的初始局面。
    pub(crate) fn initial_position(&self) -> Position {
        parse_xiangqi_fen(&self.game.initial_fen()).unwrap_or_else(|_| Position::startpos())
    }

    /// 导出当前棋谱文本。
    pub(crate) fn export_text(&self) -> String {
        self.game.export_text()
    }

    /// 导出中文记谱，按手数连接为一行。
    pub(crate) fn export_chinese_text(&self) -> String {
        self.move_lines()
            .into_iter()
            .map(|(_, _, text)| text)
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// 最近一手的中文记谱；用于读屏播报。
    ///
    /// 以当前复盘游标为准；只在游标或局面变化时重算，避免每帧重放整局。
    pub(crate) fn last_move_notation(&mut self) -> Option<String> {
        let snapshot = self.game.snapshot();
        let cursor = snapshot.cursor;
        let fen = snapshot.position.to_fen();
        if let Some((cached_cursor, cached_fen, note)) = &self.last_move_note_cache
            && *cached_cursor == cursor
            && *cached_fen == fen
        {
            return note.clone();
        }
        let note = if cursor == 0 {
            None
        } else {
            self.game.chinese_lines().get(cursor - 1).cloned()
        };
        self.last_move_note_cache = Some((cursor, fen, note.clone()));
        note
    }

    /// 生成走子记录文本，红黑分色显示；元组为 (手数, 走子方, 文本)。
    pub(crate) fn move_lines(&self) -> Vec<(usize, Color, String)> {
        let initial = self.initial_position();
        let start_side = initial.side_to_move();
        let start_number = initial.fullmove_number();
        let moves = self.game.chinese_lines();

        moves
            .iter()
            .enumerate()
            .map(|(index, text)| {
                let side = if index % 2 == 0 {
                    start_side
                } else {
                    start_side.opposite()
                };
                let number = start_number + (index / 2) as u32;
                let prefix = match side {
                    Color::Red => format!("{number}. "),
                    Color::Black => format!("{number}… "),
                };
                (index + 1, side, format!("{prefix}{text}"))
            })
            .collect()
    }

    /// 通过匹配服务启动快速匹配。
    pub(crate) fn start_quick_match(&mut self) {
        if self.game.snapshot().peer == PeerStatus::Matching {
            return;
        }
        let hub_addr = self.hub_addr.trim().to_string();
        if hub_addr.is_empty() {
            self.lan_status = "请填写匹配服务地址".to_string();
            return;
        }

        let name = self.identity_display_name.clone();
        self.game = Play::start_quick_match(hub_addr.clone(), name);
        self.lan_backup = None;
        self.mode = Mode::Lan;
        self.clear_recovery();
        self.lan_status = format!("正在连接 {hub_addr} 并排队…");
        self.message = None;
        self.last_move = None;
        self.clear_selection();
        self.clear_review();
    }

    /// 以局域网直连方式创建房间并等待对手连接。
    ///
    /// 端口非法时保留当前对局并提示；绑定失败时同样保留当前对局。
    pub(crate) fn host_lan_room(&mut self) {
        let Ok(port) = self.lan_port.trim().parse::<u16>() else {
            self.message = Some("端口应为 0-65535 的数字".to_string());
            return;
        };
        match Play::lan_host(
            port,
            Position::startpos().to_fen(),
            self.identity_display_name.clone(),
        ) {
            Ok(play) => {
                self.game = play;
                self.lan_backup = None;
                self.mode = Mode::Lan;
                self.lan_status = "已创建房间，等待对手连接…".to_string();
                self.message = None;
                self.last_move = None;
                self.clear_selection();
                self.clear_review();
                self.clear_recovery();
            }
            Err(err) => {
                self.message = Some(format!("创建房间失败：{err}"));
                self.lan_status = "创建房间失败".to_string();
            }
        }
    }

    /// 以局域网直连方式加入对手创建的房间；连接结果由后续轮询上报。
    pub(crate) fn join_lan_room(&mut self) {
        let addr = self.lan_peer_addr.trim().to_string();
        if addr.is_empty() {
            self.message = Some("请填写对手地址（IP 与端口）".to_string());
            return;
        }
        let next = Play::lan_join(addr.clone(), self.identity_display_name.clone());
        let previous = std::mem::replace(&mut self.game, next);
        if self.lan_backup.is_none() {
            self.lan_backup = Some(previous);
        }
        self.mode = Mode::Lan;
        self.lan_status = format!("正在连接 {addr}…");
        self.message = None;
        self.last_move = None;
        self.clear_selection();
        self.clear_review();
    }

    /// 断开联机并回到本地对局。
    pub(crate) fn leave_lan(&mut self) {
        if self.is_online() {
            let _ = self.game.dispatch(Command::Leave);
        }
        self.game = local_play(Position::startpos());
        self.lan_backup = None;
        self.mode = Mode::Local;
        self.new_mode = Mode::Local;
        self.lan_status = "已断开".to_string();
        self.last_move = None;
        self.clear_selection();
        self.clear_recovery();
        self.message = Some("已退出联机".to_string());
    }

    /// 退出人机对局并回到本地对局；非人机模式不做任何事。
    ///
    /// 先向人机对局下发 [`Command::Leave`] 使其进入终态，再用本地对局替换，
    /// 保证退出后不会因轮询重新启动 AI 思考。联机模式不受影响。
    pub(crate) fn leave_ai_game(&mut self) {
        if !self.is_ai() {
            return;
        }
        let initial = self.initial_position();
        let _ = self.game.dispatch(Command::Leave);
        self.game = local_play(initial);
        self.lan_backup = None;
        self.mode = Mode::Local;
        self.new_mode = Mode::Local;
        self.last_move = None;
        self.clear_selection();
        self.puzzle_hint = None;
        self.clear_review();
        self.clear_recovery();
        self.message = Some("已退出对局".to_string());
    }

    /// 根据「新对局」面板的选择重建对局。
    /// 探测当前配置的专业引擎，并更新界面状态。
    pub(crate) fn refresh_engine_status(&mut self) {
        #[cfg(test)]
        if let Some(ok) = self.engine_probe_stub {
            self.engine_ready = ok;
            self.engine_status = if ok {
                "已连接：测试引擎".to_string()
            } else {
                "未连接：测试桩".to_string()
            };
            return;
        }
        let config = PikafishConfig {
            path: self.engine_bin(),
            threads: 1,
            hash_mb: 64,
            skill: Some(self.new_strength.skill()),
        };
        match probe_engine(&config) {
            Ok(probe) => {
                self.engine_ready = true;
                self.engine_status = format!(
                    "已连接：{}（线程 {}，哈希 {} MB，{}）",
                    probe.name,
                    config.threads,
                    config.hash_mb,
                    probe.path.display()
                );
                // 自动探测结果不写入偏好：保持随包分发的可移植性，
                // 只有用户显式填写的路径才会持久化。
            }
            Err(err) => {
                self.engine_ready = false;
                self.engine_status = format!("未连接：{err}");
            }
        }
    }

    /// 面板「开始」入口：未结束的棋谱先二次确认，避免误点清空。
    pub(crate) fn request_start_new_game(&mut self) {
        if self.ply() > 0 && !self.status().is_over() {
            self.request_confirm(PendingAction::NewGame);
        } else {
            self.start_new_game();
        }
    }

    /// 解析并应用「起始局面」输入框中的 FEN；有未结束棋谱时先确认。
    pub(crate) fn apply_start_fen(&mut self) {
        let text = self.start_fen_text.trim();
        let position = match parse_xiangqi_fen(text) {
            Ok(position) => position,
            Err(err) => {
                self.message = Some(format!("自定义起始局面无效：{err}"));
                return;
            }
        };
        // 回写规范化 FEN，避免用户输入中的多余空白影响后续复制与比较。
        self.start_fen_text = position.to_fen();
        if self.ply() > 0 && !self.status().is_over() {
            self.pending_fen = Some(position);
            self.request_confirm(PendingAction::ApplyFen);
        } else {
            self.start_new_game_from(position);
        }
    }

    /// 恢复标准开局并立即应用；用于从自定义局面回到常规对局。
    pub(crate) fn apply_standard_start(&mut self) {
        self.start_fen_text = xq_core::START_FEN.to_string();
        self.apply_start_fen();
    }

    /// 应用常用让子局面预设；与手动粘贴 FEN 走同一校验与确认流程。
    pub(crate) fn apply_handicap_preset(&mut self, fen: &str) {
        self.start_fen_text = fen.to_string();
        self.apply_start_fen();
    }

    /// 把当前局面 FEN 填入输入框，便于从复盘位置开始新对局。
    pub(crate) fn fill_start_fen_from_current(&mut self) {
        self.start_fen_text = self.position().to_fen();
        self.message = Some("已填入当前局面 FEN".to_string());
    }

    /// 打开可视化摆棋编辑器；默认标准开局，不触碰当前对局。
    pub(crate) fn open_board_editor(&mut self) {
        self.editor = Some(BoardEditor::new());
        self.message = None;
    }

    /// 关闭摆棋编辑器并丢弃编辑内容。
    pub(crate) fn cancel_board_editor(&mut self) {
        self.editor = None;
    }

    /// 校验摆棋结果并开始新对局；非法时保留编辑器并显示原因。
    pub(crate) fn start_from_editor(&mut self) {
        let Some(editor) = self.editor.as_ref() else {
            return;
        };
        match editor.to_position() {
            Ok(position) => {
                self.start_fen_text = position.to_fen();
                self.editor = None;
                self.apply_start_fen();
            }
            Err(err) => {
                if let Some(editor) = self.editor.as_mut() {
                    editor.error = Some(err);
                }
            }
        }
    }

    pub(crate) fn start_new_game(&mut self) {
        let initial = self.initial_position();
        self.start_new_game_from(initial);
    }

    /// 以指定初始局面开始新对局；面板设置与持久化逻辑不变。
    fn start_new_game_from(&mut self, initial: Position) {
        self.pending_action = None;
        self.pending_fen = None;
        self.low_time_warned = [false; 2];
        let starting_ai = self.new_mode == Mode::Ai;
        if starting_ai {
            self.refresh_engine_status();
            if !self.engine_ready {
                self.message = Some(format!(
                    "无法开始人机（{}）。请配置 Pikafish 后点击「检测引擎」。",
                    self.engine_status
                ));
                return;
            }
        }
        let play = match self.new_mode {
            Mode::Ai => Play::new_configured(
                MatchConfig {
                    mode: PlayMode::Ai {
                        ai_color: self.new_ai_color,
                        strength: self.new_strength,
                    },
                    initial,
                },
                prefs::ladder_config(
                    self.new_strength,
                    self.engine_prefs,
                    self.engine_bin().as_deref(),
                ),
            ),
            _ => Play::new(MatchConfig {
                mode: PlayMode::Local,
                initial,
            }),
        };
        match play {
            Ok(play) => {
                self.game = play;
                self.lan_backup = None;
                self.mode = if self.new_mode == Mode::Ai {
                    Mode::Ai
                } else {
                    Mode::Local
                };
                // 人类视角优先：AI 执红时人类执黑，默认翻转棋盘。
                if self.mode == Mode::Ai {
                    self.board_flipped = self.new_ai_color == Color::Red;
                }
            }
            Err(err) => {
                self.message = Some(format!("无法开始新对局：{err}"));
                return;
            }
        }
        self.clear_recovery();
        if starting_ai {
            if let Some(path) = &self.strength_path {
                let _ = prefs::save_strength(path, self.new_strength);
            }
            if let (Some(path), Some(engine)) = (&self.engine_prefs_path, self.engine_prefs) {
                let _ = prefs::save_engine(path, engine);
            }
            if let Some(path) = &self.engine_bin_path {
                let _ = prefs::save_engine_bin(path, self.engine_bin().as_deref());
            }
        }
        self.game.set_time_control(self.new_time_control.control());
        if let Some(path) = &self.last_game_path {
            let _ = prefs::save_last_game(
                path,
                prefs::LastGame {
                    mode: self.mode,
                    ai_color: self.new_ai_color,
                    strength: self.new_strength,
                    time_control: self.new_time_control,
                },
            );
        }
        self.last_move = None;
        self.clear_selection();
        self.fork_notice = None;
        self.puzzle_hint = None;
        self.message = Some(format!("已开始新对局：{}", self.mode.name()));
        self.clear_review();
        if self.show_record_window {
            self.record_text = self.export_text();
        }
    }

    /// 从「新对局」面板进入残局挑战；加载失败保留当前对局并返回 `false`。
    ///
    /// 尚未持有进度路径时采用默认路径，保证进入残局后进度与提示计数可持久化。
    pub(crate) fn start_puzzle(&mut self) -> bool {
        let path = self
            .puzzle_progress_path
            .clone()
            .or_else(crate::app::default_progress_path);
        match Play::new_puzzle_with_path(None, path.clone()) {
            Ok(play) => {
                self.game = play;
                self.lan_backup = None;
                self.mode = Mode::Puzzle;
                self.puzzle_progress_path = path;
                self.last_move = None;
                self.clear_selection();
                self.fork_notice = None;
                self.puzzle_hint = None;
                self.clear_review();
                self.clear_recovery();
                self.message = Some("已开始残局挑战".to_string());
                true
            }
            Err(err) => {
                self.message = Some(format!("题目加载失败：{err}"));
                false
            }
        }
    }

    /// 当前对局实际使用的引擎名称。
    ///
    /// 所有人机档位统一使用专业引擎；不可用时明确显示，不伪装为弱引擎。
    pub(crate) fn engine_label(&self) -> &'static str {
        let snapshot = self.game.snapshot();
        if snapshot.engine_note.is_some() {
            "未连接（专业引擎不可用）"
        } else if snapshot.strength.is_some() {
            "Pikafish（专业引擎）"
        } else {
            "—"
        }
    }

    /// 切换到第 `index` 道内置残局；题目加载失败或越界返回 `false`。
    pub(crate) fn select_puzzle(&mut self, index: usize) -> bool {
        let Some(id) = self
            .game
            .snapshot()
            .puzzle
            .and_then(|puzzle| puzzle.items.get(index).map(|item| item.id.clone()))
        else {
            return false;
        };
        if self.mode == Mode::Puzzle {
            let events = self.game.dispatch(Command::SelectPuzzle(id.clone()));
            let failed = events
                .iter()
                .any(|event| matches!(event, PlayEvent::Error(_)));
            self.apply_control_events(events);
            if !failed && self.puzzle_id().as_deref() == Some(id.as_str()) {
                self.last_move = None;
                self.clear_selection();
                self.puzzle_hint = None;
                return true;
            }
        }
        match Play::new_puzzle_with_path(Some(&id), self.puzzle_progress_path.clone()) {
            Ok(play) => {
                self.game = play;
                self.lan_backup = None;
                self.mode = Mode::Puzzle;
                self.last_move = None;
                self.clear_selection();
                self.puzzle_hint = None;
                self.message = None;
                true
            }
            Err(err) => {
                self.message = Some(format!("题目加载失败：{err}"));
                false
            }
        }
    }

    /// 按进度顺序跳到下一道未解题目；全部解出时留在当前题并提示。
    pub(crate) fn next_puzzle(&mut self) -> bool {
        let before = self.puzzle_id();
        let events = self.game.dispatch(Command::NextPuzzle);
        self.apply_control_events(events);
        if self.puzzle_id() == before {
            return false;
        }
        self.last_move = None;
        self.clear_selection();
        self.puzzle_hint = None;
        true
    }

    /// 显示当前题的下一手提示并计数。
    pub(crate) fn show_hint(&mut self) {
        let events = self.game.dispatch(Command::Hint);
        self.apply_control_events(events);
    }

    /// 朗读当前局面：把逐子坐标写入提示区。
    ///
    /// 提示区是无障碍实时区域，读屏会在按下 `V` 后主动播报整盘棋子位置。
    pub(crate) fn announce_position(&mut self) {
        self.message = Some(crate::labels::position_text(self.position()));
    }

    /// 清空复盘失误与子力差曲线，并取消仍在运行的后台分析。
    fn clear_review(&mut self) {
        self.review.clear();
        self.review_curve.clear();
        self.review_job = None;
    }

    /// 是否正在后台分析复盘。
    pub(crate) const fn is_reviewing(&self) -> bool {
        self.review_job.is_some()
    }

    /// 在后台分析当前棋谱，避免教学引擎搜索冻结界面。
    pub(crate) fn analyze_review(&mut self) {
        if self.review_job.is_some() {
            return;
        }
        let text = self.game.export_text();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let report = xq_play::review_report_teaching_from_text(&text);
            let _ = tx.send(report);
        });
        self.review_job = Some(ReviewJob { rx });
        self.review.clear();
        self.review_curve.clear();
        self.message = Some("复盘分析中…".to_string());
    }

    /// 每帧轮询后台复盘结果；任务未完成时请求续帧。
    pub(crate) fn poll_review(&mut self, ctx: &egui::Context) {
        let Some(job) = &self.review_job else {
            return;
        };
        let result = job.rx.try_recv();
        match result {
            Ok(Ok(report)) => {
                self.review = report.marks;
                self.review_curve = report.curve;
                self.review_job = None;
                self.message = Some(if self.review.is_empty() {
                    "复盘分析完成：未发现明显失误".to_string()
                } else {
                    format!("复盘分析完成：发现 {} 处明显失误", self.review.len())
                });
            }
            Ok(Err(err)) => {
                self.review_job = None;
                self.message = Some(format!("复盘分析失败：{err}"));
            }
            Err(TryRecvError::Empty) => {
                ctx.request_repaint_after(Duration::from_millis(100));
            }
            Err(TryRecvError::Disconnected) => {
                self.review_job = None;
                self.message = Some("复盘分析失败：后台任务已退出".to_string());
            }
        }
    }

    /// 重置当前残局题并清空本次提示显示。
    pub(crate) fn reset_puzzle(&mut self) {
        let events = self.game.dispatch(Command::Restart);
        self.apply_control_events(events);
        self.last_move = None;
        self.clear_selection();
        self.puzzle_hint = None;
    }

    /// 把提示、消息与错误类事件映射到界面状态。
    fn apply_control_events(&mut self, events: Vec<PlayEvent>) {
        for event in events {
            match event {
                PlayEvent::Hint {
                    from,
                    to,
                    text,
                    reason,
                } => {
                    let text =
                        crate::labels::hint_text(&from, &to, text.as_deref(), reason.as_deref());
                    self.puzzle_hint = Some(text.clone());
                    self.message = Some(text);
                }
                PlayEvent::Message(text) | PlayEvent::Error(text) => {
                    self.message = Some(text);
                }
                PlayEvent::DrawOffered { by } => {
                    self.message = Some(format!("{}提议和棋，等待对方决定", color_name(by)));
                }
                PlayEvent::Finished { winner } => {
                    self.message = Some(match winner {
                        Some(winner) => format!("对局结束：{}胜", color_name(winner)),
                        None => "对局结束：和棋".to_string(),
                    });
                    self.review = self.game.review_marks();
                    self.review_curve.clear();
                    // 终局后不再提供「继续未完成对局」，避免恢复点复活已结束的对局。
                    self.clear_recovery();
                }
                _ => {}
            }
        }
    }

    /// 局中重连专业引擎；保持棋谱与棋力档位不变。
    pub(crate) fn reconnect_engine(&mut self) {
        if !self.is_ai() {
            self.message = Some("仅人机对局支持重连引擎".to_string());
            return;
        }
        self.refresh_engine_status();
        if !self.engine_ready {
            self.message = Some(format!("无法重连（{}）", self.engine_status));
            return;
        }
        let config = PikafishConfig {
            path: self.engine_bin(),
            threads: 1,
            hash_mb: 64,
            skill: Some(self.new_strength.skill()),
        };
        match self.game.reconnect_ai(config) {
            Ok(()) => self.message = Some("引擎已重连，对局继续".to_string()),
            Err(err) => self.message = Some(format!("重连失败：{err}")),
        }
    }

    /// 检查低时并提醒；每方每局只提醒一次。
    pub(crate) fn poll_low_time(&mut self) {
        let Some(clock) = self.clock() else {
            return;
        };
        if let Some(side) = low_time_warning(&clock, &mut self.low_time_warned) {
            self.message = Some(format!(
                "{}剩余不足 {} 秒",
                color_name(side),
                LOW_TIME_WARNING_MS / 1000
            ));
            self.sound.play(Cue::LowTime);
        }
    }

    /// 暂停或继续对局计时。
    pub(crate) fn toggle_clock(&mut self) {
        let paused =
            self.clock().is_some_and(|clock| clock.active.is_none()) && !self.status().is_over();
        let command = if paused {
            Command::ResumeClock
        } else {
            Command::PauseClock
        };
        let events = self.game.dispatch(command);
        self.apply_control_events(events);
    }

    /// 人机对局是否因引擎故障暂停。
    pub(crate) fn ai_paused(&self) -> bool {
        self.game.ai_paused()
    }

    /// 认输：人机由人类方认输，本地由当前走子方认输。
    pub(crate) fn resign(&mut self) {
        let events = self.game.dispatch(Command::Resign);
        self.apply_control_events(events);
        self.clear_selection();
    }

    /// 提议和棋；人机由 AI 按评估阈值决定。
    pub(crate) fn offer_draw(&mut self) {
        let events = self.game.dispatch(Command::OfferDraw);
        self.apply_control_events(events);
    }

    /// 接受和棋提议。
    pub(crate) fn accept_draw(&mut self) {
        let events = self.game.dispatch(Command::AcceptDraw);
        self.apply_control_events(events);
        self.clear_selection();
    }

    /// 拒绝和棋提议。
    pub(crate) fn decline_draw(&mut self) {
        let events = self.game.dispatch(Command::DeclineDraw);
        self.apply_control_events(events);
    }

    /// 当前待处理的和棋提议方。
    pub(crate) fn draw_offer(&self) -> Option<Color> {
        self.game.snapshot().draw_offer
    }

    /// 从文本导入棋谱；失败时保留当前对局并显示错误。
    pub(crate) fn import_record(&mut self, text: &str) {
        match self.game.import_text(text) {
            Ok(()) => {
                self.mode = Mode::Local;
                self.new_mode = Mode::Local;
                self.last_move = None;
                self.clear_selection();
                self.fork_notice = None;
                self.import_error = None;
                self.refresh_last_move();
                self.record_text = self.export_text();
                self.clear_review();
                self.lan_backup = None;
                self.clear_recovery();
                self.message = Some("已导入棋谱，切换为本地复盘".to_string());
            }
            Err(err) => {
                self.import_error = Some(format!("导入失败：{err}"));
            }
        }
    }

    /// 将当前对局写入自动恢复点。
    pub(crate) fn autosave(&self) {
        if let Some(path) = &self.recovery_path {
            let point = RecoveryPoint::capture(self);
            let _ = write_recovery_point(path, &point);
        }
    }

    /// 启动时检查恢复点并刷新最近对局。
    pub(crate) fn check_recovery(&mut self) {
        self.recovery_pending = self
            .recovery_path
            .as_deref()
            .is_some_and(std::path::Path::exists);
        self.refresh_recent_games();
    }

    /// 恢复自动保存的对局。
    pub(crate) fn resume_recovery(&mut self) {
        self.resume_recovery_inner(None);
    }

    /// 测试入口：用人机假引擎恢复，避免访问真实 Pikafish。
    #[cfg(test)]
    pub(crate) fn resume_recovery_with_worker(&mut self, worker: xq_play::AiWorker) {
        self.resume_recovery_inner(Some(worker));
    }

    /// 读取恢复点并重建对局；`worker` 仅供测试注入人机引擎。
    fn resume_recovery_inner(&mut self, worker: Option<xq_play::AiWorker>) {
        let Some(path) = self.recovery_path.clone() else {
            return;
        };
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(err) => {
                self.fail_recovery(format!("恢复失败：{err}"));
                return;
            }
        };
        match serde_json::from_str::<RecoveryPoint>(&text) {
            Ok(point) => {
                if let Err(err) = self.restore_point(&point, worker) {
                    self.fail_recovery(format!("恢复失败：{err}"));
                }
            }
            Err(_) => self.resume_legacy(&path),
        }
    }

    /// 兼容旧版裸棋谱恢复点：按本地复盘恢复。
    fn resume_legacy(&mut self, path: &Path) {
        match self.game.load_record(path) {
            Ok(()) => {
                self.mode = Mode::Local;
                self.new_mode = Mode::Local;
                self.finish_recovery();
                self.message = Some("已恢复上一局（本地复盘）".to_string());
            }
            Err(err) => self.fail_recovery(format!("恢复失败：{err}")),
        }
    }

    /// 标记恢复失败，保留当前对局并把可读原因展示在棋谱窗口。
    fn fail_recovery(&mut self, message: String) {
        self.import_error = Some(message);
        self.recovery_pending = false;
    }

    /// 恢复成功后的公共界面状态清理。
    fn finish_recovery(&mut self) {
        self.last_move = None;
        self.clear_selection();
        self.fork_notice = None;
        self.import_error = None;
        self.low_time_warned = [false; 2];
        self.refresh_last_move();
        self.record_text = self.export_text();
        self.clear_review();
        self.lan_backup = None;
        self.recovery_pending = false;
    }

    /// 按恢复点的模式重建对局。
    fn restore_point(
        &mut self,
        point: &RecoveryPoint,
        worker: Option<xq_play::AiWorker>,
    ) -> Result<(), String> {
        if point.version > RECOVERY_VERSION {
            return Err(format!(
                "恢复点版本 {} 高于支持版本 {RECOVERY_VERSION}",
                point.version
            ));
        }
        match point.mode {
            RecoveryMode::Local => self.restore_local(point),
            RecoveryMode::Ai => self.restore_ai(point, worker),
            RecoveryMode::Puzzle => self.restore_puzzle(point),
        }
    }

    /// 恢复本地对局与计时。
    fn restore_local(&mut self, point: &RecoveryPoint) -> Result<(), String> {
        let mut play = local_play(Position::startpos());
        play.load_record_text(&point.record_text)
            .map_err(|err| err.to_string())?;
        play.restore_clock(point.control(), point.red_ms, point.black_ms);
        self.game = play;
        self.mode = Mode::Local;
        self.new_mode = Mode::Local;
        self.finish_recovery();
        self.message = Some("已恢复上一局".to_string());
        Ok(())
    }

    /// 恢复人机对局、引擎配置与计时。
    fn restore_ai(
        &mut self,
        point: &RecoveryPoint,
        worker: Option<xq_play::AiWorker>,
    ) -> Result<(), String> {
        let ai_color = point.ai_color();
        let strength = point.strength();
        let engine_prefs = point.engine_prefs();
        let bin = point.engine_bin();

        self.mode = Mode::Ai;
        self.new_mode = Mode::Ai;
        self.new_ai_color = ai_color;
        self.board_flipped = ai_color == Color::Red;
        self.new_strength = strength;
        self.engine_prefs = engine_prefs;
        self.engine_bin_text = bin
            .as_ref()
            .map(|path| path.display().to_string())
            .unwrap_or_default();
        self.refresh_engine_status();

        let mut play = match worker {
            Some(worker) => Play::new_with_worker(Position::startpos(), ai_color, None, worker)
                .map_err(|err| err.to_string())?,
            None => Play::new_configured(
                MatchConfig {
                    mode: PlayMode::Ai { ai_color, strength },
                    initial: Position::startpos(),
                },
                prefs::ladder_config(strength, engine_prefs, bin.as_deref()),
            )
            .map_err(|err| err.to_string())?,
        };
        if let Err(err) = play.load_record_text(&point.record_text) {
            return self.fallback_local(
                point,
                format!("人机对局恢复失败（{err}），已切换为本地复盘"),
            );
        }
        play.restore_clock(point.control(), point.red_ms, point.black_ms);
        play.start_ai_if_needed();
        let note = play.snapshot().engine_note;
        self.game = play;
        self.finish_recovery();
        self.message = Some(match note {
            Some(reason) => {
                format!("已恢复人机对局，但专业引擎不可用：{reason}。请配置后重连引擎")
            }
            None if self.engine_ready => "已恢复人机对局".to_string(),
            None => format!("已恢复人机对局；{}。请点击「重连引擎」", self.engine_status),
        });
        Ok(())
    }

    /// 恢复残局：无作答时按题 id 重建；有作答时无法安全还原，回退本地复盘。
    fn restore_puzzle(&mut self, point: &RecoveryPoint) -> Result<(), String> {
        let path = self
            .puzzle_progress_path
            .clone()
            .or_else(crate::app::default_progress_path);
        let play = Play::new_puzzle_with_path(point.puzzle_id.as_deref(), path.clone())
            .map_err(|err| err.to_string())?;
        if point.move_count > 0 {
            return self.fallback_local(
                point,
                format!(
                    "残局作答无法安全恢复（已有 {} 手），已切换为本地复盘",
                    point.move_count
                ),
            );
        }
        self.game = play;
        self.mode = Mode::Puzzle;
        self.puzzle_progress_path = path;
        self.finish_recovery();
        self.message = Some("已恢复残局挑战".to_string());
        Ok(())
    }

    /// 把恢复点的棋谱作为本地复盘载入。
    fn fallback_local(&mut self, point: &RecoveryPoint, message: String) -> Result<(), String> {
        let mut play = local_play(Position::startpos());
        play.load_record_text(&point.record_text)
            .map_err(|err| format!("棋谱载入失败：{err}"))?;
        play.restore_clock(point.control(), point.red_ms, point.black_ms);
        self.game = play;
        self.mode = Mode::Local;
        self.new_mode = Mode::Local;
        self.finish_recovery();
        self.message = Some(message);
        Ok(())
    }

    /// 放弃自动恢复点。
    pub(crate) fn discard_recovery(&mut self) {
        if let Some(path) = &self.recovery_path {
            let _ = std::fs::remove_file(path);
        }
        self.recovery_pending = false;
        self.message = Some("已放弃未完成对局".to_string());
    }

    /// 静默清除旧恢复点：不写提示，用于开始新对局或载入其他棋谱。
    pub(crate) fn clear_recovery(&mut self) {
        if let Some(path) = &self.recovery_path {
            let _ = fs::remove_file(path);
        }
        self.recovery_pending = false;
    }

    /// 刷新最近对局列表。
    pub(crate) fn refresh_recent_games(&mut self) {
        self.recent_games.clear();
        let Some(dir) = &self.recent_dir else {
            return;
        };
        // 先清理历史遗留的过量自动副本，避免只显示 10 条却无限占盘。
        prune_recent_copies(dir);
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        let mut items: Vec<(std::time::SystemTime, PathBuf)> = entries
            .flatten()
            .filter_map(|entry| {
                let path = entry.path();
                (path.extension().and_then(|ext| ext.to_str()) == Some("json"))
                    .then(|| {
                        entry
                            .metadata()
                            .ok()
                            .and_then(|meta| meta.modified().ok())
                            .map(|time| (time, path))
                    })
                    .flatten()
            })
            .collect();
        items.sort_by_key(|item| std::cmp::Reverse(item.0));
        self.recent_games = items
            .into_iter()
            .take(10)
            .map(|(_, path)| {
                let name = path
                    .file_stem()
                    .and_then(|stem| stem.to_str())
                    .unwrap_or("未命名")
                    .to_string();
                (name, path)
            })
            .collect();
    }

    /// 把当前棋谱额外保存到最近对局目录。
    fn save_recent_copy(&self) {
        let Some(dir) = &self.recent_dir else {
            return;
        };
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |duration| duration.as_millis());
        let path = dir.join(format!("game-{stamp}.json"));
        let _ = std::fs::create_dir_all(dir);
        let _ = self.game.save_record(&path);
        prune_recent_copies(dir);
    }

    /// 把当前棋谱保存到文件；失败时在棋谱窗口中显示错误。
    pub(crate) fn save_record_file(&mut self) {
        let path = self.record_file_path.trim().to_string();
        if path.is_empty() {
            self.import_error = Some("请填写棋谱文件路径".to_string());
            return;
        }
        match self.game.save_record(Path::new(&path)) {
            Ok(()) => {
                self.import_error = None;
                self.save_recent_copy();
                self.refresh_recent_games();
                self.message = Some(format!("棋谱已保存到 {path}"));
            }
            Err(err) => {
                self.import_error = Some(format!("保存失败：{err}"));
            }
        }
    }

    /// 从文件读取棋谱并切换为本地复盘。
    pub(crate) fn load_record_file(&mut self) {
        let path = self.record_file_path.trim().to_string();
        if path.is_empty() {
            self.import_error = Some("请填写棋谱文件路径".to_string());
            return;
        }
        match self.game.load_record(Path::new(&path)) {
            Ok(()) => {
                self.mode = Mode::Local;
                self.new_mode = Mode::Local;
                self.last_move = None;
                self.clear_selection();
                self.fork_notice = None;
                self.import_error = None;
                self.refresh_last_move();
                self.record_text = self.export_text();
                self.clear_review();
                self.lan_backup = None;
                self.clear_recovery();
                self.message = Some(format!("已从 {path} 读取棋谱，切换为本地复盘"));
            }
            Err(err) => {
                self.import_error = Some(format!("读取失败：{err}"));
            }
        }
    }

    /// 复盘跳转到第 `ply` 手。
    pub(crate) fn goto_ply(&mut self, ply: usize) {
        let events = self.game.dispatch(Command::Goto(ply));
        self.apply_control_events(events);
        self.clear_selection();
        self.fork_notice = None;
        self.refresh_last_move();
    }

    /// 复盘的 首/前/后/末 操作。
    pub(crate) fn navigate(&mut self, action: NavAction) {
        let before = self.ply();
        let command = match action {
            NavAction::First => Command::First,
            NavAction::Back => Command::StepBack,
            NavAction::Forward => Command::StepForward,
            NavAction::Last => Command::Last,
        };
        let events = self.game.dispatch(command);
        self.apply_control_events(events);
        let after = self.ply();
        self.clear_selection();
        self.fork_notice = None;
        self.refresh_last_move();
        if after != before {
            self.message = Some(format!("复盘：第 {after} 手"));
        }
    }

    /// 若当前不允许人类操作（AI 思考中或轮到 AI），返回中文原因。
    fn ai_block_reason(&self) -> Option<&'static str> {
        if !self.is_ai() {
            return None;
        }
        let snapshot = self.game.snapshot();
        let human = snapshot.my_color?;
        if snapshot.thinking {
            return Some("AI 正在思考…");
        }
        if snapshot.position.side_to_move() != human {
            return Some("当前是 AI 的回合");
        }
        None
    }

    /// 若当前不允许人类操作（AI 思考中、轮到 AI 或联机等待对手），返回中文原因。
    fn block_reason(&self) -> Option<String> {
        if let Some(reason) = self.ai_block_reason() {
            return Some(reason.to_string());
        }
        let snapshot = self.game.snapshot();
        if snapshot.role.is_some() {
            match snapshot.peer {
                PeerStatus::Connected => {}
                PeerStatus::Matching | PeerStatus::Waiting => {
                    return Some("等待对手连接…".to_string());
                }
                PeerStatus::Reconnecting => {
                    return Some("连接中断，正在重连…".to_string());
                }
                PeerStatus::Idle | PeerStatus::Disconnected(_) => {
                    return Some("连接已断开".to_string());
                }
            }
            if snapshot.pending {
                return Some("已发送走子，等待对手确认…".to_string());
            }
            if Some(snapshot.position.side_to_move()) != snapshot.my_color {
                return Some("还没轮到你走子".to_string());
            }
        }
        None
    }

    /// 光标移动，坐标限制在 0..=8 × 0..=9。
    fn move_cursor(&mut self, dx: i16, dy: i16) {
        self.cursor.file = (i16::from(self.cursor.file) + dx).clamp(0, 8) as u8;
        self.cursor.rank = (i16::from(self.cursor.rank) + dy).clamp(0, 9) as u8;
        self.cursor_visible = true;
    }

    /// `Enter` / 空格的语义：选子、落子、改选或提示。
    fn confirm(&mut self) {
        self.cursor_visible = true;
        if self.status().is_over() {
            self.message = Some(self.over_message());
            return;
        }
        if let Some(reason) = self.block_reason() {
            self.message = Some(reason);
            return;
        }

        let Some(from) = self.selected else {
            self.try_select(self.cursor);
            return;
        };

        if self.legal_targets.contains(&self.cursor) {
            self.play_move(from, self.cursor);
            return;
        }

        match self.position().board().get(self.cursor) {
            Some(piece) if piece.color == self.position().side_to_move() => {
                self.select(self.cursor);
            }
            Some(_) => self.message = Some("非法着法：该目标无法落子".to_string()),
            None => self.message = Some("非法着法".to_string()),
        }
    }

    /// 未选中棋子时尝试选中光标处的己方棋子。
    fn try_select(&mut self, square: Square) {
        match self.position().board().get(square) {
            Some(piece) if piece.color == self.position().side_to_move() => {
                self.select(square);
            }
            Some(_) => self.message = Some("请选择己方棋子".to_string()),
            None => {
                self.clear_selection();
                self.message = Some("已取消选择".to_string());
            }
        }
    }

    /// 鼠标点击一个交叉点。
    pub(crate) fn click_square(&mut self, square: Square) {
        if self.pending_action.is_some() {
            return;
        }
        self.cursor = square;
        // 鼠标点击由选中圈表达，不显示键盘光标方框，避免落子后起点残留。
        self.cursor_visible = false;

        if self.status().is_over() {
            self.message = Some(self.over_message());
            return;
        }
        if let Some(reason) = self.block_reason() {
            self.clear_selection();
            self.message = Some(reason);
            return;
        }

        let Some(from) = self.selected else {
            self.try_select(square);
            return;
        };

        if self.legal_targets.contains(&square) {
            self.play_move(from, square);
            return;
        }

        match self.position().board().get(square) {
            Some(piece) if piece.color == self.position().side_to_move() => {
                self.select(square);
            }
            Some(_) => self.message = Some("非法着法：该目标无法落子".to_string()),
            None => {
                self.clear_selection();
                self.message = Some("已取消选择".to_string());
            }
        }
    }

    /// 鼠标拖拽起点：只允许拖自己的棋子，且当前可以走子。
    ///
    /// 返回 `true` 表示可以进入拖拽；拖拽与点击共用同一选中与合法性逻辑。
    pub(crate) fn drag_start(&mut self, square: Square) -> bool {
        if self.pending_action.is_some() || self.status().is_over() || self.block_reason().is_some()
        {
            return false;
        }
        match self.position().board().get(square) {
            Some(piece) if piece.color == self.position().side_to_move() => {
                self.cursor = square;
                self.cursor_visible = false;
                self.select(square);
                true
            }
            _ => false,
        }
    }

    /// 拖拽落点：合法则落子；落到己方棋子则改选；其余非法目标保持原选中。
    pub(crate) fn drag_drop(&mut self, from: Square, to: Square) {
        if from == to {
            return;
        }
        self.cursor = to;
        if self.selected == Some(from) && self.legal_targets.contains(&to) {
            self.play_move(from, to);
            return;
        }
        match self.position().board().get(to) {
            Some(piece) if piece.color == self.position().side_to_move() => self.select(to),
            Some(_) => self.message = Some("非法着法：该目标无法落子".to_string()),
            // 空点非法落点：保持起点选中，不额外打扰。
            None => {}
        }
    }

    /// 选中棋子并计算其全部合法落点。
    fn select(&mut self, square: Square) {
        let targets: Vec<Square> = self
            .position()
            .legal_moves()
            .into_iter()
            .filter(|mv| mv.from == square)
            .map(|mv| mv.to)
            .collect();
        self.selected = Some(square);
        if targets.is_empty() {
            self.legal_targets.clear();
            self.message = Some("该棋子无合法着法".to_string());
        } else {
            self.legal_targets = targets;
            self.message = None;
        }
    }

    /// 执行落子并更新提示与上一步高亮。
    pub(crate) fn play_move(&mut self, from: Square, to: Square) {
        let mv = Move::new(from, to);
        if self.is_online()
            && let Some(reason) = self.block_reason()
        {
            self.message = Some(reason);
            return;
        }
        let captured = self.position().board().get(to).is_some();
        let mode = self.mode;
        let cursor = self.ply();
        let recorded = self.moves().len();
        let mut error = None;
        let mut rejected = None;
        let mut solved = false;
        let mut applied = false;
        let mut finished = false;
        for event in self.game.dispatch(Command::Move(mv)) {
            match event {
                PlayEvent::MoveApplied { .. } => applied = true,
                PlayEvent::MoveRejected { reason, .. } => rejected = Some(reason),
                PlayEvent::Solved => solved = true,
                PlayEvent::Finished { .. } => finished = true,
                PlayEvent::Error(text) => error = Some(text),
                PlayEvent::Message(text) => self.message = Some(text),
                _ => {}
            }
        }

        if applied {
            self.clear_review();
            self.last_move = Some(mv);
            self.start_move_animation(mv.from, mv.to);
            self.autosave();
            self.clear_selection();
            self.play_move_sound(captured);
            match mode {
                Mode::Puzzle => {
                    // 正确落子后旧提示已失效，避免面板继续显示上一手建议。
                    self.puzzle_hint = None;
                    self.message = Some(if solved {
                        "闯关成功".to_string()
                    } else {
                        "正确，继续".to_string()
                    });
                }
                _ => {
                    self.fork_notice = (cursor < recorded).then_some(cursor);
                    self.message = match self.status() {
                        Status::Ongoing => None,
                        Status::Check => Some("将军！".to_string()),
                        status => Some(format!("对局结束：{}", status_text(status))),
                    };
                }
            }
        } else if let Some(reason) = &rejected {
            self.message = Some(match mode {
                Mode::Puzzle => reason.clone(),
                Mode::Ai => format!("无法落子：{reason}"),
                _ => format!("非法着法：{reason}"),
            });
        }

        if let Some(text) = error {
            self.message = Some(match mode {
                Mode::Puzzle => text,
                Mode::Ai => format!("无法落子：{text}"),
                _ => format!("非法着法：{text}"),
            });
        }

        if !applied && rejected.is_none() && self.is_online() && self.game.snapshot().pending {
            self.clear_selection();
            self.message = Some("已发送走子，等待对手确认…".to_string());
        }

        if finished {
            self.review = self.game.review_marks();
            self.review_curve.clear();
        }
    }

    /// 悔棋；人机对局会取消在途思考，联机与残局对局不支持悔棋。
    pub(crate) fn undo(&mut self) {
        if self.is_online() {
            let events = self.game.dispatch(Command::Undo);
            self.apply_control_events(events);
            self.clear_selection();
            return;
        }
        let was_thinking = self.is_thinking();
        let before = self.ply();
        let events = self.game.dispatch(Command::Undo);
        let after = self.ply();
        let mut event_message = None;
        for event in events {
            match event {
                PlayEvent::Message(text) | PlayEvent::Error(text) => event_message = Some(text),
                _ => {}
            }
        }
        self.clear_selection();
        self.fork_notice = None;
        self.puzzle_hint = None;
        self.refresh_last_move();

        if self.mode == Mode::Puzzle {
            if let Some(text) = event_message {
                self.message = Some(text);
            }
            return;
        }
        if after < before {
            let mut text = format!("已悔棋，轮到{}", color_name(self.position().side_to_move()));
            if was_thinking {
                text.push_str("（已取消 AI 思考）");
            }
            self.message = Some(text);
        } else {
            self.message = Some(if was_thinking {
                "已取消 AI 思考".to_string()
            } else {
                "没有可悔的棋".to_string()
            });
        }
    }

    /// 回到初始局面并清空记录；人机对局会在需要时重新开始思考。
    pub(crate) fn restart(&mut self) {
        if self.is_online() {
            let events = self.game.dispatch(Command::Restart);
            self.apply_control_events(events);
            return;
        }
        let events = self.game.dispatch(Command::Restart);
        self.apply_control_events(events);
        self.last_move = None;
        self.clear_selection();
        self.fork_notice = None;
        self.clear_review();
        self.puzzle_hint = None;
    }

    /// 同意对手的悔棋或重开请求。
    pub(crate) fn accept_request(&mut self) {
        let events = self.game.dispatch(Command::AcceptRequest);
        self.apply_control_events(events);
        self.last_move = None;
        self.clear_selection();
    }

    /// 回绝对手的悔棋或重开请求。
    pub(crate) fn decline_request(&mut self) {
        let events = self.game.dispatch(Command::DeclineRequest);
        self.apply_control_events(events);
    }

    /// 对局/题目结束后的提示文本。
    fn over_message(&self) -> String {
        if self.mode == Mode::Puzzle {
            "题目已完成，可点「下一题」".to_string()
        } else {
            "对局已结束，按 U 悔棋或 R 重开".to_string()
        }
    }

    /// 依据已应用的着法恢复上一步高亮。
    fn refresh_last_move(&mut self) {
        let ply = self.ply();
        self.last_move = self
            .moves()
            .get(ply.wrapping_sub(1))
            .and_then(|text| text.parse::<Move>().ok());
    }

    /// 清空选中状态与合法落点。
    pub(crate) fn clear_selection(&mut self) {
        self.selected = None;
        self.legal_targets.clear();
    }

    /// 请求对危险操作进行二次确认；确认前不改变对局状态。
    pub(crate) fn request_confirm(&mut self, action: PendingAction) {
        self.pending_action = Some(action);
        self.confirm_focus_pending = true;
    }

    /// 取消待确认的危险操作。
    pub(crate) fn cancel_confirm(&mut self) {
        self.pending_action = None;
        self.pending_fen = None;
        self.confirm_focus_pending = false;
    }

    /// 执行已确认的危险操作。
    pub(crate) fn confirm_pending(&mut self) {
        self.confirm_focus_pending = false;
        let Some(action) = self.pending_action.take() else {
            return;
        };
        match action {
            PendingAction::Resign => self.resign(),
            PendingAction::LeaveAiGame => self.leave_ai_game(),
            PendingAction::Restart => self.restart(),
            PendingAction::NewGame => self.start_new_game(),
            PendingAction::ApplyFen => {
                if let Some(initial) = self.pending_fen.take() {
                    self.start_new_game_from(initial);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::mpsc::channel;
    use std::time::{Duration, Instant};

    use xq_core::{Color, Move, PieceKind, Position, START_FEN, Status, parse_xiangqi_fen};
    use xq_play::{
        Command, Message, OnlineEvent, OnlineRole, PeerStatus, Play, PlayEvent, StrengthLevel,
        TimeControl,
    };

    use super::*;
    use crate::app::{Mode, TimeControlChoice};
    use crate::test_support::{
        AiFixture, TempDir, ai_fixture, app, app_with_mode, fake_worker, first_legal, hinted_move,
        move_cursor_to, online_app, poll_once, poll_until, press, puzzle_app, release, render,
        render_panel_text, solve_current_puzzle, square, wait_started,
    };
    use crate::theme::ThemeKind;

    #[test]
    fn autosave_creates_recovery_point_and_resume_restores_moves() {
        let temp = TempDir::new();
        let recovery = temp.path().join("recovery.json");
        let mut app = app();
        app.recovery_path = Some(recovery.clone());
        app.recent_dir = Some(temp.path().join("recent"));

        let mv = first_legal(Position::startpos());
        app.play_move(mv.from, mv.to);
        assert!(recovery.exists(), "每步应写入恢复点");

        let mut restored = app_with_mode(Mode::Local);
        restored.recovery_path = Some(recovery);
        restored.recent_dir = app.recent_dir.clone();
        restored.check_recovery();
        assert!(restored.recovery_pending, "启动时应检测到恢复点");

        restored.resume_recovery();
        assert_eq!(restored.ply(), 1);
        assert!(!restored.recovery_pending);
    }

    #[test]
    fn ai_recovery_point_restores_mode_config_clock_and_thinking() {
        let temp = TempDir::new();
        let recovery = temp.path().join("recovery.json");

        let fake = fake_worker(StrengthLevel::L3);
        let mut source = XiangqiApp::from_play(
            Play::new_with_worker(Position::startpos(), Color::Black, None, fake.worker)
                .expect("创建人机对局"),
            Mode::Ai,
        );
        source.recovery_path = Some(recovery.clone());
        source.engine_bin_text = "C:/tools/pikafish.exe".to_string();
        source.engine_prefs = Some(prefs::EnginePrefs {
            depth: 12,
            time_ms: 5_000,
            threads: 2,
        });

        let mv = first_legal(Position::startpos());
        source.game.dispatch(Command::Move(mv));
        source
            .game
            .restore_clock(Some(TimeControl::new(60_000, 1_000)), 40_000, 50_000);
        source.autosave();

        let json = fs::read_to_string(&recovery).expect("应写入恢复点");
        assert!(json.contains("\"mode\": \"ai\""), "应记录人机模式：{json}");
        assert!(
            json.contains("C:/tools/pikafish.exe"),
            "应记录引擎路径：{json}"
        );
        let _source_permit = fake.permit;

        let restored_fake = fake_worker(StrengthLevel::L3);
        let mut restored = app_with_mode(Mode::Ai);
        restored.recovery_path = Some(recovery);
        restored.engine_probe_stub = Some(true);
        restored.check_recovery();
        assert!(restored.recovery_pending);
        restored.resume_recovery_with_worker(restored_fake.worker);

        assert_eq!(restored.mode, Mode::Ai);
        assert_eq!(restored.new_mode, Mode::Ai);
        assert_eq!(restored.new_ai_color, Color::Black);
        assert_eq!(restored.new_strength, StrengthLevel::L3);
        assert_eq!(restored.engine_bin_text, "C:/tools/pikafish.exe");
        assert_eq!(
            restored.engine_prefs,
            Some(prefs::EnginePrefs {
                depth: 12,
                time_ms: 5_000,
                threads: 2,
            })
        );
        assert_eq!(restored.ply(), 1);
        assert_eq!(restored.moves().len(), 1);

        let clock = restored.clock().expect("应恢复计时");
        assert_eq!(clock.initial_ms, 60_000);
        assert_eq!(clock.increment_ms, 1_000);
        assert_eq!(clock.red_ms, 40_000);
        assert!(clock.black_ms <= 50_000 && clock.black_ms > 48_000);
        assert_eq!(clock.active, Some(Color::Black));
        assert!(restored.is_thinking(), "轮到 AI 时应开始思考");
        wait_started(&restored_fake.started);
        let _restored_permit = restored_fake.permit;
    }

    #[test]
    fn local_recovery_restores_time_control_and_remaining() {
        let temp = TempDir::new();
        let recovery = temp.path().join("recovery.json");

        let mut source = app();
        source.recovery_path = Some(recovery.clone());
        let mv = first_legal(Position::startpos());
        source.game.dispatch(Command::Move(mv));
        source
            .game
            .restore_clock(Some(TimeControl::new(90_000, 2_000)), 33_000, 44_000);
        source.autosave();

        let mut restored = app();
        restored.recovery_path = Some(recovery);
        restored.check_recovery();
        assert!(restored.recovery_pending);
        restored.resume_recovery();

        assert_eq!(restored.mode, Mode::Local);
        assert_eq!(restored.ply(), 1);
        let clock = restored.clock().expect("应恢复计时");
        assert_eq!(clock.initial_ms, 90_000);
        assert_eq!(clock.increment_ms, 2_000);
        assert_eq!(clock.red_ms, 33_000);
        assert!(clock.black_ms <= 44_000 && clock.black_ms > 42_000);
        assert_eq!(clock.active, Some(Color::Black));
    }

    #[test]
    fn legacy_bare_record_recovery_restores_as_local_review() {
        let temp = TempDir::new();
        let recovery = temp.path().join("recovery.json");
        let mv = first_legal(Position::startpos());
        let text = format!(r#"{{"initial_fen":"{START_FEN}","metadata":{{}},"moves":["{mv}"]}}"#);
        fs::write(&recovery, text).expect("写入旧版裸棋谱");

        let mut app = app();
        app.recovery_path = Some(recovery);
        app.check_recovery();
        assert!(app.recovery_pending);
        app.resume_recovery();

        assert_eq!(app.mode, Mode::Local);
        assert_eq!(app.ply(), 1);
        assert!(!app.recovery_pending);
        assert!(
            app.message().is_some_and(|text| text.contains("本地复盘")),
            "旧格式应按本地复盘恢复：{:?}",
            app.message()
        );
    }

    #[test]
    fn corrupt_recovery_point_is_isolated() {
        let temp = TempDir::new();
        let recovery = temp.path().join("recovery.json");
        fs::write(&recovery, "{ 这不是合法 JSON").expect("写入损坏文件");

        let mut app = app();
        app.recovery_path = Some(recovery.clone());
        app.check_recovery();
        assert!(app.recovery_pending);

        app.resume_recovery();
        assert!(
            app.import_error
                .as_deref()
                .is_some_and(|text| text.contains("恢复失败")),
            "损坏恢复点应给出可读错误：{:?}",
            app.import_error
        );
        assert_eq!(app.ply(), 0, "损坏恢复点不得改变当前对局");
        assert!(!app.recovery_pending);
    }

    #[test]
    fn saving_record_adds_to_recent_games() {
        let temp = TempDir::new();
        let mut app = app();
        app.recent_dir = Some(temp.path().join("recent"));
        app.record_file_path = temp.path().join("game.json").display().to_string();

        let mv = first_legal(Position::startpos());
        app.play_move(mv.from, mv.to);
        app.save_record_file();

        assert!(!app.recent_games.is_empty(), "保存后最近对局应出现记录");
        let (_, path) = app.recent_games[0].clone();
        assert!(path.exists());
    }

    #[test]
    fn recent_copies_are_pruned_but_user_files_are_kept() {
        let temp = TempDir::new();
        let dir = temp.path().join("recent");
        fs::create_dir_all(&dir).expect("创建最近对局目录");
        // 模拟历史遗留的大量自动副本。
        for index in 0..(RECENT_COPY_LIMIT + 7) {
            fs::write(dir.join(format!("game-{index}.json")), "{}").expect("写入自动副本");
        }
        // 用户手动保存/其他命名不得被清理。
        for name in [
            "my-record.json",
            "game-abc.json",
            "game-1.txt",
            "game-.json",
        ] {
            fs::write(dir.join(name), "{}").expect("写入用户文件");
        }

        let mut app = app();
        app.recent_dir = Some(dir.clone());
        app.refresh_recent_games();

        let generated = fs::read_dir(&dir)
            .expect("读取目录")
            .flatten()
            .filter(|entry| is_generated_copy(&entry.path()))
            .count();
        assert_eq!(
            generated, RECENT_COPY_LIMIT,
            "自动副本应被裁剪到上限，实际 {generated}"
        );
        for name in [
            "my-record.json",
            "game-abc.json",
            "game-1.txt",
            "game-.json",
        ] {
            assert!(dir.join(name).exists(), "用户文件 {name} 不应被清理");
        }
        assert_eq!(
            app.recent_games.len(),
            RECENT_COPY_LIMIT.min(10),
            "列表仍按最近 10 条展示"
        );
    }

    #[test]
    fn starting_new_game_clears_previous_recovery_point() {
        let temp = TempDir::new();
        let recovery = temp.path().join("recovery.json");
        let mut app = app();
        app.recovery_path = Some(recovery.clone());

        let mv = first_legal(Position::startpos());
        app.play_move(mv.from, mv.to);
        assert!(recovery.exists(), "落子后应写入恢复点");
        app.check_recovery();
        assert!(app.recovery_pending);

        app.new_mode = Mode::Local;
        app.start_new_game();

        assert!(!recovery.exists(), "开始新对局应删除旧恢复点");
        assert!(!app.recovery_pending, "不再显示未完成对局提示");
    }

    #[test]
    fn finished_game_clears_recovery_point() {
        let temp = TempDir::new();
        let recovery = temp.path().join("recovery.json");
        let mut app = app();
        app.recovery_path = Some(recovery.clone());

        let mv = first_legal(Position::startpos());
        app.play_move(mv.from, mv.to);
        assert!(recovery.exists(), "局中应有恢复点");

        app.resign();
        assert!(app.status().is_over());
        assert!(
            !recovery.exists(),
            "终局后应清除恢复点，避免下次启动继续已结束对局"
        );
        assert!(!app.recovery_pending);
    }

    #[test]
    fn importing_record_clears_recovery_prompt() {
        let temp = TempDir::new();
        let recovery = temp.path().join("recovery.json");
        let mut app = app();
        app.recovery_path = Some(recovery.clone());

        let mv = first_legal(Position::startpos());
        app.play_move(mv.from, mv.to);
        let text = app.export_text();
        app.check_recovery();
        assert!(app.recovery_pending);

        app.import_record(&text);

        assert!(!recovery.exists(), "导入棋谱后旧恢复点应失效");
        assert!(!app.recovery_pending);
    }

    #[test]
    fn puzzle_hint_clears_after_correct_move() {
        let temp = TempDir::new();
        let mut app = puzzle_app(&temp);
        let _ = render(&mut app, 1200.0, 800.0);

        let mv = hinted_move(&mut app);
        assert!(app.puzzle_hint.is_some(), "提示应显示在面板中");
        assert!(app.click_at(app.square_center(mv.from)));
        assert!(app.click_at(app.square_center(mv.to)));

        assert!(
            app.puzzle_hint.is_none(),
            "正确落子后旧提示应清空：{:?}",
            app.puzzle_hint
        );
    }

    #[test]
    fn time_control_starts_clock_and_resign_ends_game() {
        let mut app = app_with_mode(Mode::Local);
        app.new_mode = Mode::Local;
        app.new_time_control = crate::app::TimeControlChoice::Rapid;
        app.start_new_game();

        let clock = app.clock().expect("新对局应启用计时");
        assert_eq!(clock.active, Some(Color::Red));
        assert_eq!(clock.initial_ms, 10 * 60_000);

        app.resign();
        assert!(
            app.status().is_over(),
            "认输后对局应结束：{:?}",
            app.status()
        );
        assert!(app.message().is_some_and(|text| text.contains("认输")));

        app.restart();
        assert_eq!(app.status(), Status::Ongoing);
        assert!(
            app.clock()
                .is_some_and(|clock| clock.active == Some(Color::Red))
        );
    }

    #[test]
    fn custom_time_control_starts_selected_clock() {
        let mut app = app_with_mode(Mode::Local);
        app.new_mode = Mode::Local;
        app.new_time_control = crate::app::TimeControlChoice::Custom {
            minutes: 15,
            increment: 10,
        };
        app.start_new_game();

        let clock = app.clock().expect("自定义对局应启用计时");
        assert_eq!(clock.initial_ms, 15 * 60_000);
        assert_eq!(clock.increment_ms, 10_000);
        assert_eq!(clock.red_ms, 15 * 60_000);
        assert_eq!(clock.black_ms, 15 * 60_000);
    }

    #[test]
    fn local_draw_offer_can_be_accepted_from_panel_actions() {
        let mut app = app_with_mode(Mode::Local);
        app.offer_draw();
        assert_eq!(app.draw_offer(), Some(Color::Red));

        app.accept_draw();
        assert_eq!(
            app.status(),
            Status::Draw {
                reason: xq_core::DrawReason::Agreement
            }
        );
        assert!(app.message().is_some_and(|text| text.contains("和棋")));
        assert_eq!(app.draw_offer(), None);
    }

    #[test]
    fn host_lan_room_creates_listening_room() {
        let mut app = app_with_mode(Mode::Lan);
        app.lan_port = "0".to_string();
        app.host_lan_room();

        assert_eq!(app.mode(), Mode::Lan);
        assert!(
            app.game.snapshot().local_addr.is_some(),
            "创建房间后应报告监听地址"
        );
        assert!(
            app.lan_status.contains("等待")
                || app.message().is_some_and(|text| text.contains("房间")),
            "应提示等待对手连接：{:?}",
            app.message()
        );
    }

    #[test]
    fn host_lan_room_rejects_invalid_port() {
        let mut app = app_with_mode(Mode::Lan);
        app.lan_port = "abc".to_string();
        app.host_lan_room();

        assert!(
            app.message().is_some_and(|text| text.contains("端口")),
            "非法端口应提示端口错误：{:?}",
            app.message()
        );
        assert_eq!(app.mode(), Mode::Lan);
        assert!(
            app.game.snapshot().local_addr.is_none(),
            "非法端口不得改变当前对局"
        );
    }

    #[test]
    fn join_lan_room_rejects_empty_address() {
        let mut app = app_with_mode(Mode::Lan);
        app.lan_peer_addr = "  ".to_string();
        app.join_lan_room();

        assert!(
            app.message().is_some_and(|text| text.contains("地址")),
            "空地址应提示填写地址：{:?}",
            app.message()
        );
    }

    #[test]
    fn quick_match_clears_stale_review_state() {
        let mut app = app();
        app.review_curve.push(42);
        app.hub_addr = "127.0.0.1:1".to_string();

        app.start_quick_match();

        assert_eq!(app.mode, Mode::Lan);
        assert!(app.review_curve.is_empty(), "新匹配不得沿用上一局复盘曲线");
        assert!(app.review.is_empty(), "新匹配不得沿用上一局复盘标记");
        assert!(app.review_job.is_none(), "新匹配不得保留后台复盘任务");
    }

    #[test]
    fn lan_failed_match_shows_error() {
        let mut app = app_with_mode(Mode::Lan);
        app.game = Play::start_quick_match("127.0.0.1:1".to_string(), None);
        let deadline = Instant::now() + Duration::from_secs(5);
        while !app.lan_status.contains("匹配失败") {
            app.poll_lan(&egui::Context::default());
            assert!(
                Instant::now() < deadline,
                "应收到匹配失败：{}",
                app.lan_status
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            app.message().is_some_and(|text| text.contains("匹配失败")),
            "应显示失败原因：{:?}",
            app.message()
        );
        assert_eq!(app.game.snapshot().peer, PeerStatus::Idle);
    }

    /// 用注入通道构造客户端联机对局，验证界面轮次与网络队列。
    #[test]
    fn online_client_turn_blocks_until_host_moves() {
        let (event_tx, event_rx) = channel();
        let (outbox_tx, outbox_rx) = channel();
        let play =
            Play::online_with_channels(OnlineRole::Client, Color::Black, event_rx, outbox_tx);
        let mut app = app_with_mode(Mode::Lan);
        app.game = play;
        let _ = render(&mut app, 1200.0, 800.0);

        // 黑方执子但轮到红方：点击黑卒应被轮次拦截。
        app.play_move(square("a9"), square("a8"));
        assert!(
            app.message().is_some_and(|text| text.contains("还没轮到")),
            "应提示未轮到：{:?}",
            app.message()
        );
        assert!(outbox_rx.try_recv().is_err(), "不得发送走子请求");

        // 房主确认红方 a3a4 后，轮到客户端。
        event_tx
            .send(OnlineEvent::MoveAccepted {
                mv: "a3a4".to_string(),
                fen: String::new(),
            })
            .expect("注入确认");
        app.poll_lan(&egui::Context::default());
        app.play_move(square("a9"), square("a8"));
        match outbox_rx.try_recv().expect("应发送走子请求") {
            Message::MoveRequest { mv } => assert_eq!(mv, "a9a8"),
            other => panic!("应发送 move_request，实际 {other:?}"),
        }
        assert_eq!(app.ply(), 1, "客户端本地不落子");
        assert!(
            app.message()
                .is_some_and(|text| text.contains("等待对手确认")),
            "应提示等待确认：{:?}",
            app.message()
        );
    }

    #[test]
    fn keyboard_selects_pawn_moves_and_undoes() {
        let mut app = app();
        move_cursor_to(&mut app, 0, 3);
        press(&mut app, Key::Enter);
        assert_eq!(app.selected(), Some(square("a3")));

        press(&mut app, Key::ArrowUp);
        press(&mut app, Key::Enter);
        assert_eq!(app.ply(), 1);
        assert_eq!(app.moves(), ["a3a4"]);
        assert_eq!(app.last_move, Some(Move::new(square("a3"), square("a4"))));

        press(&mut app, Key::U);
        assert_eq!(app.ply(), 0);
        assert_eq!(app.moves().len(), 0);
        assert_eq!(app.last_move, None);

        press(&mut app, Key::R);
        assert_eq!(app.ply(), 0);
        assert_eq!(app.position().to_fen(), START_FEN);
    }

    #[test]
    fn escape_cancels_selection_before_exiting() {
        let mut app = app();
        move_cursor_to(&mut app, 0, 3);
        press(&mut app, Key::Enter);
        assert!(app.selected().is_some());

        assert!(!app.handle_key(Key::Escape));
        assert_eq!(app.selected(), None);
        assert!(app.handle_key(Key::Escape), "无选择时 Esc 应退出");
    }

    #[test]
    fn escape_closes_record_window_before_exiting() {
        let mut app = app();
        app.show_record_window = true;
        assert!(!app.handle_key(Key::Escape));
        assert!(!app.show_record_window, "Esc 应先关闭棋谱窗口");
        assert!(app.handle_key(Key::Escape), "再次 Esc 才退出程序");
    }

    #[test]
    fn escape_cancels_pending_confirmation_without_changing_game() {
        let mut app = app();
        let mv = first_legal(Position::startpos());
        app.play_move(mv.from, mv.to);
        app.request_confirm(PendingAction::Restart);

        assert!(!app.handle_key(Key::Escape));
        assert_eq!(app.pending_action, None);
        assert_eq!(app.ply(), 1, "取消确认不得重开对局");
    }

    #[test]
    fn confirmation_modal_blocks_shortcuts_and_defaults_to_cancel() {
        let mut app = app();
        let mv = first_legal(Position::startpos());
        app.play_move(mv.from, mv.to);
        app.request_confirm(PendingAction::Restart);
        assert!(app.confirm_focus_pending, "确认框应把初始焦点放到取消");

        press(&mut app, Key::U);
        assert_eq!(app.ply(), 1, "确认框显示时 U 不得悔棋");
        press(&mut app, Key::T);
        assert_eq!(app.theme_kind(), crate::theme::ThemeKind::Wood);

        app.click_square(square("a3"));
        app.click_square(square("a4"));
        assert_eq!(app.ply(), 1, "确认框显示时点击棋盘不得落子");

        press(&mut app, Key::Enter);
        assert_eq!(
            app.pending_action,
            Some(PendingAction::Restart),
            "无焦点时回车不得误确认危险操作"
        );
        assert_eq!(app.ply(), 1);

        press(&mut app, Key::Escape);
        assert_eq!(app.pending_action, None);
        assert_eq!(app.ply(), 1, "取消后棋谱不变");

        app.request_confirm(PendingAction::Restart);
        app.confirm_pending();
        assert_eq!(app.ply(), 0, "显式确认后应重开");
    }

    #[test]
    fn hint_and_flip_shortcuts_work_in_puzzle() {
        let temp = TempDir::new();
        let mut app = puzzle_app(&temp);

        press(&mut app, Key::H);
        assert!(app.puzzle_hint.is_some(), "H 应显示当前题提示");

        let before = app.board_flipped;
        press(&mut app, Key::F);
        assert_ne!(app.board_flipped, before, "F 应翻转棋盘");
    }

    #[test]
    fn flipped_board_arrow_keys_follow_screen_direction() {
        let mut app = app();
        move_cursor_to(&mut app, 4, 4);
        app.board_flipped = true;

        press(&mut app, Key::ArrowUp);
        assert_eq!(app.cursor().rank, 3, "翻转后「上」应减小逻辑 rank");
        press(&mut app, Key::ArrowRight);
        assert_eq!(app.cursor().file, 3, "翻转后「右」应减小逻辑 file");
    }

    #[test]
    fn background_review_result_is_applied_and_cleared() {
        let mut app = app();
        let (tx, rx) = std::sync::mpsc::channel();
        app.review_job = Some(ReviewJob { rx });
        assert!(app.is_reviewing());

        tx.send(Ok(xq_play::ReviewReport {
            marks: Vec::new(),
            curve: vec![0, 0],
        }))
        .expect("发送复盘结果");
        app.poll_review(&egui::Context::default());

        assert!(!app.is_reviewing(), "收到结果后应结束分析状态");
        assert_eq!(app.review_curve, vec![0, 0]);
        assert!(
            app.message()
                .is_some_and(|text| text.contains("复盘分析完成")),
            "应提示分析完成：{:?}",
            app.message()
        );
    }

    #[test]
    fn new_move_cancels_in_flight_review() {
        let mut app = app();
        let (_tx, rx) = std::sync::mpsc::channel();
        app.review_job = Some(ReviewJob { rx });
        app.review_curve = vec![1, 2, 3];

        let mv = first_legal(Position::startpos());
        app.play_move(mv.from, mv.to);

        assert!(!app.is_reviewing(), "新落子应取消旧复盘任务");
        assert!(app.review_curve.is_empty());
    }

    #[test]
    fn making_a_move_clears_stale_review_curve() {
        let mut app = app();
        app.review_curve = vec![1, 2, 3];
        let mv = first_legal(Position::startpos());
        app.play_move(mv.from, mv.to);
        assert!(app.review_curve.is_empty(), "新落子后旧子力差曲线必须失效");
    }

    #[test]
    fn mouse_click_plays_pawn_move() {
        let mut app = app();
        // 先渲染一帧，获得真实棋盘矩形。
        let _ = render(&mut app, 1200.0, 800.0);

        let a3 = app.square_center(square("a3"));
        assert!(app.click_at(a3));
        assert_eq!(app.selected(), Some(square("a3")));

        let a4 = app.square_center(square("a4"));
        assert!(app.click_at(a4));
        assert_eq!(app.ply(), 1);
        assert_eq!(app.moves(), ["a3a4"]);
        assert_eq!(app.selected(), None);
    }

    #[test]
    fn clicking_outside_board_is_ignored() {
        let mut app = app();
        let _ = render(&mut app, 800.0, 600.0);
        let outside = egui::pos2(-10.0, -10.0);
        assert!(!app.click_at(outside));
        assert_eq!(app.ply(), 0);
    }

    #[test]
    fn clicking_empty_square_cancels_selection() {
        let mut app = app();
        let _ = render(&mut app, 1200.0, 800.0);
        assert!(app.click_at(app.square_center(square("a3"))));
        assert!(app.selected().is_some());
        assert!(app.click_at(app.square_center(square("e4"))));
        assert_eq!(app.selected(), None);
    }

    #[test]
    fn drag_selects_and_moves_piece() {
        let mut app = app();
        let from = square("b0");
        let to = square("a2");
        assert!(app.drag_start(from), "应能拖起己方马");
        assert_eq!(app.selected(), Some(from));
        assert!(app.legal_targets.contains(&to), "a2 应是合法落点");

        app.drag_drop(from, to);
        assert_eq!(app.ply(), 1);
        assert_eq!(app.moves(), ["b0a2"]);
        assert_eq!(app.selected(), None);
    }

    #[test]
    fn drag_cannot_start_on_opponent_piece() {
        let mut app = app();
        assert!(!app.drag_start(square("b9")), "红方回合不能拖黑方棋子");
        assert_eq!(app.selected(), None, "未开始拖拽不应改变选中");
    }

    #[test]
    fn drag_illegal_drop_keeps_selection() {
        let mut app = app();
        let from = square("b0");
        assert!(app.drag_start(from));
        app.drag_drop(from, square("e4"));
        assert_eq!(app.ply(), 0, "非法落点不得落子");
        assert_eq!(app.selected(), Some(from), "非法落点应保持起点选中");
        assert_eq!(app.cursor, square("e4"));
        assert!(app.message.is_none(), "空点非法落点不应打扰用户");
    }

    #[test]
    fn drag_onto_own_piece_switches_selection() {
        let mut app = app();
        assert!(app.drag_start(square("b0")));
        app.drag_drop(square("b0"), square("a0"));
        assert_eq!(app.selected(), Some(square("a0")));
        assert_eq!(app.ply(), 0);
    }

    #[test]
    fn illegal_target_keeps_selection_and_reports_error() {
        let mut app = app();
        let _ = render(&mut app, 1200.0, 800.0);
        assert!(app.click_at(app.square_center(square("a3"))));
        // a6 是黑卒，不是兵的合法落点。
        assert!(app.click_at(app.square_center(square("a6"))));
        assert_eq!(app.ply(), 0);
        assert_eq!(app.selected(), Some(square("a3")));
        assert!(
            app.message().is_some_and(|text| text.contains("非法着法")),
            "应提示非法着法"
        );
    }

    #[test]
    fn theme_key_cycles_through_all_kinds() {
        let mut app = app();
        assert_eq!(app.theme_kind(), ThemeKind::Wood);
        press(&mut app, Key::T);
        assert_eq!(app.theme_kind(), ThemeKind::Ink);
        press(&mut app, Key::T);
        assert_eq!(app.theme_kind(), ThemeKind::Contrast);
        press(&mut app, Key::T);
        assert_eq!(app.theme_kind(), ThemeKind::Wood);
    }

    #[test]
    fn custom_initial_fen_is_restored_by_restart() {
        let fen = "4k4/9/9/9/4P4/9/9/9/9/4K4 w - - 0 1";
        let initial = parse_xiangqi_fen(fen).expect("自定义 FEN 合法");
        let mut app = XiangqiApp::from_play(local_play(initial), Mode::Local);
        move_cursor_to(&mut app, 4, 5);
        press(&mut app, Key::Enter);
        press(&mut app, Key::ArrowUp);
        press(&mut app, Key::Enter);
        assert_ne!(app.position().to_fen(), fen);

        press(&mut app, Key::R);
        assert!(app.pending_action.is_some(), "有棋谱时键盘重开应先二次确认");
        app.confirm_pending();
        assert_eq!(app.position().to_fen(), fen);
        assert_eq!(app.ply(), 0);
    }

    #[test]
    fn ai_thinking_rejects_human_move_and_applies_released_move() {
        let AiFixture {
            mut app,
            permit,
            started,
        } = ai_fixture(Color::Black);

        let human = first_legal(app.position());
        app.play_move(human.from, human.to);
        assert!(app.is_thinking(), "人类走完后 AI 应进入思考");
        wait_started(&started);
        let text = render_panel_text(&mut app, 320.0, 800.0);
        assert!(text.contains("AI 思考中"), "思考态应显示在面板：{text}");

        // 思考中的人类落子被 UI 拦截，局面与棋谱不变。
        let cursor = app.ply();
        let _ = render(&mut app, 1200.0, 800.0);
        let any = first_legal(app.position());
        assert!(app.click_at(app.square_center(any.from)));
        assert!(app.click_at(app.square_center(any.to)));
        assert_eq!(app.ply(), cursor);
        assert_eq!(app.selected(), None, "思考中不得产生选中状态");
        assert!(
            app.message().is_some_and(|text| text.contains("思考")),
            "应提示 AI 思考中：{:?}",
            app.message()
        );

        let ai_move = first_legal(app.position());
        release(&permit, Ok(ai_move));
        assert!(
            poll_until(&mut app, |app| app.ply() == 2),
            "放行后 AI 着法应落地"
        );
        assert_eq!(app.last_move, Some(ai_move));
        assert!(!app.is_thinking(), "AI 落子后思考态应结束");
        let text = render_panel_text(&mut app, 320.0, 800.0);
        assert!(!text.contains("AI 思考中"), "落子后应解除思考态：{text}");
    }

    #[test]
    fn ai_black_replies_and_returns_turn_to_human() {
        let AiFixture {
            mut app,
            permit,
            started,
        } = ai_fixture(Color::Black);

        let human = first_legal(app.position());
        app.play_move(human.from, human.to);
        assert!(app.is_thinking(), "AI 执黑时人类先走后应自动思考");
        wait_started(&started);

        let ai_move = first_legal(app.position());
        release(&permit, Ok(ai_move));
        assert!(poll_until(&mut app, |app| app.ply() == 2), "AI 应答应落地");
        assert_eq!(
            app.position().side_to_move(),
            Color::Red,
            "AI 走完后应轮到人类（红方）"
        );

        // 轮次正确：人类可以继续落子并再次触发 AI 思考。
        let next = first_legal(app.position());
        app.play_move(next.from, next.to);
        assert_eq!(app.ply(), 3);
        assert!(app.is_thinking(), "人类再次走子后 AI 应继续思考");
        wait_started(&started);
    }

    #[test]
    fn undo_cancels_thinking_without_leaking_old_result() {
        let AiFixture {
            mut app,
            permit,
            started,
        } = ai_fixture(Color::Black);

        let human = first_legal(app.position());
        app.play_move(human.from, human.to);
        wait_started(&started);

        press(&mut app, Key::U);
        assert_eq!(app.ply(), 0);
        assert_eq!(app.position(), Position::startpos());
        assert!(!app.is_thinking(), "悔棋应取消在途思考");

        // 先解除旧任务，再走新手：旧任务与新任务按顺序经同一线程，
        // 因此新手开始思考时旧结果一定已经进入结果通道。
        release(&permit, Ok(human));
        let next = first_legal(app.position());
        app.play_move(next.from, next.to);
        wait_started(&started);
        poll_once(&mut app);
        assert_eq!(app.ply(), 1, "取消后的旧结果不得落地");
        assert_eq!(app.moves(), [next.to_string()]);

        let reply = first_legal(app.position());
        release(&permit, Ok(reply));
        assert!(
            poll_until(&mut app, |app| app.ply() == 2),
            "新一手的 AI 应答应落地"
        );
    }

    #[test]
    fn restart_while_thinking_discards_inflight_ai_result() {
        let AiFixture {
            mut app,
            permit,
            started,
        } = ai_fixture(Color::Black);

        let human = first_legal(app.position());
        app.play_move(human.from, human.to);
        wait_started(&started);

        press(&mut app, Key::R);
        assert!(app.pending_action.is_some(), "键盘重开应二次确认");
        app.confirm_pending();
        assert_eq!(app.ply(), 0);
        assert!(!app.is_thinking(), "重开应取消在途思考");

        release(&permit, Ok(first_legal(app.position())));
        poll_once(&mut app);
        assert_eq!(app.ply(), 0, "重开后的旧 AI 结果不得落地");
        assert!(app.moves().is_empty());
    }

    #[test]
    fn starting_new_game_while_thinking_discards_inflight_ai_result() {
        let AiFixture {
            mut app,
            permit,
            started,
        } = ai_fixture(Color::Black);

        let human = first_legal(app.position());
        app.play_move(human.from, human.to);
        wait_started(&started);

        app.new_mode = Mode::Local;
        app.start_new_game();
        assert_eq!(app.mode(), Mode::Local);
        assert!(!app.is_thinking(), "切换新对局不得保留旧思考态");

        release(&permit, Ok(first_legal(app.position())));
        poll_once(&mut app);
        assert_eq!(app.ply(), 0, "切换新对局后的旧 AI 结果不得落地");
        assert!(app.moves().is_empty());
    }

    #[test]
    fn leaving_ai_game_returns_to_local_and_stops_ai() {
        let AiFixture {
            mut app,
            permit,
            started,
        } = ai_fixture(Color::Black);
        let temp = TempDir::new();
        let recovery = temp.path().join("recovery.json");
        app.recovery_path = Some(recovery.clone());

        let human = first_legal(app.position());
        app.play_move(human.from, human.to);
        assert!(app.is_thinking(), "人类走完后 AI 应进入思考");
        assert!(recovery.exists(), "落子后应写入恢复点");
        wait_started(&started);

        app.leave_ai_game();
        assert_eq!(app.mode(), Mode::Local, "退出后应切换为本地对局");
        assert!(!app.is_thinking(), "退出后不得保留思考态");
        assert!(!recovery.exists(), "退出对局后旧恢复点应被清除");
        assert!(
            app.message()
                .is_some_and(|text| text.contains("已退出对局")),
            "应提示已退出对局：{:?}",
            app.message()
        );
        assert_eq!(app.ply(), 0, "退出后应重建本地新局");

        // 放行旧思考结果：退出后的轮询不得落地。
        release(&permit, Ok(human));
        let ply = app.ply();
        poll_once(&mut app);
        assert_eq!(app.ply(), ply, "退出后不得再落地 AI 着法");
    }

    #[test]
    fn replay_goto_and_fork_truncates_branch() {
        let mut app = app();
        let first = first_legal(app.position());
        app.play_move(first.from, first.to);
        let after_first = app.position();
        let second = first_legal(app.position());
        app.play_move(second.from, second.to);
        assert_eq!(app.moves().len(), 2);

        app.goto_ply(1);
        assert_eq!(app.ply(), 1);
        assert_eq!(app.position(), after_first, "复盘局面应与游标一致");

        let branch = app
            .position()
            .legal_moves()
            .into_iter()
            .find(|mv| mv.to_string() != second.to_string())
            .expect("应存在另一合法着法");
        app.play_move(branch.from, branch.to);

        assert_eq!(app.moves().len(), 2, "分叉后只保留新分支");
        assert_eq!(app.moves()[1], branch.to_string());
        let exported = app.export_text();
        assert!(exported.contains(&branch.to_string()));
        assert!(
            !exported.contains(&second.to_string()),
            "导出内容不得包含被截断的旧着法"
        );
        assert_eq!(app.move_lines().len(), 2);
        assert_eq!(app.fork_notice, Some(1), "应记录分叉起点");

        let text = render_panel_text(&mut app, 320.0, 800.0);
        assert!(text.contains("已从第 1 手分叉"), "应提示分叉：{text}");
        assert!(
            !text.contains(&second.to_string()),
            "界面着法列表不得残留旧着法：{text}"
        );
    }

    #[test]
    fn replay_navigation_keeps_cursor_and_position_in_sync() {
        let mut app = app();
        let first = first_legal(app.position());
        app.play_move(first.from, first.to);
        let after_first = app.position();
        let second = first_legal(app.position());
        app.play_move(second.from, second.to);
        let after_second = app.position();

        app.navigate(NavAction::First);
        assert_eq!(app.ply(), 0);
        assert_eq!(app.position(), Position::startpos());

        app.navigate(NavAction::Forward);
        assert_eq!(app.ply(), 1);
        assert_eq!(app.position(), after_first);

        app.navigate(NavAction::Back);
        assert_eq!(app.ply(), 0);
        assert_eq!(app.position(), Position::startpos());

        app.navigate(NavAction::Last);
        assert_eq!(app.ply(), 2);
        assert_eq!(app.position(), after_second);
    }

    #[test]
    fn import_invalid_text_keeps_current_game() {
        let mut app = app();
        let mv = first_legal(app.position());
        app.play_move(mv.from, mv.to);
        let moves_before = app.moves();
        let exported = app.export_text();

        app.import_record("1. zzzz\n");
        assert!(
            app.import_error
                .as_deref()
                .is_some_and(|err| err.contains("导入失败")),
            "应显示导入错误"
        );
        assert_eq!(app.moves(), moves_before, "失败导入不得破坏当前对局");
        assert_eq!(app.export_text(), exported);
        assert_eq!(app.ply(), 1);
    }

    #[test]
    fn import_valid_record_replaces_session_and_switches_to_local() {
        let mut source = local_play(Position::startpos());
        let first = first_legal(source.snapshot().position);
        source.dispatch(Command::Move(first));
        let second = first_legal(source.snapshot().position);
        source.dispatch(Command::Move(second));
        let expected = source.snapshot().moves;

        let AiFixture { mut app, .. } = ai_fixture(Color::Black);
        app.mode = Mode::Ai;
        app.import_record(&source.export_text());

        assert!(app.import_error.is_none());
        assert_eq!(app.mode(), Mode::Local, "导入后应切换为本地复盘");
        assert_eq!(app.moves(), expected);
        assert_eq!(app.ply(), 2);
    }

    #[test]
    fn solving_first_puzzle_marks_and_persists_progress() {
        let temp = TempDir::new();
        let path = temp.progress_path();
        let mut app = puzzle_app(&temp);
        let puzzle_id = app.puzzle_id().expect("当前残局题");

        solve_current_puzzle(&mut app);

        assert!(app.puzzle_solved(), "走完解法后应标记已解出");
        assert!(
            app.message().is_some_and(|text| text.contains("闯关成功")),
            "应提示闯关成功：{:?}",
            app.message()
        );
        assert!(
            app.puzzle_progress()
                .expect("残局进度")
                .is_solved(&puzzle_id)
        );

        let saved = fs::read_to_string(&path).expect("进度文件应可读回");
        assert!(saved.contains(&puzzle_id), "持久化进度应包含已解题目");
    }

    #[test]
    fn puzzle_wrong_move_keeps_position_and_reports() {
        let temp = TempDir::new();
        let mut app = puzzle_app(&temp);
        let _ = render(&mut app, 1200.0, 800.0);

        let expected = app
            .game
            .dispatch(Command::Hint)
            .into_iter()
            .find_map(|event| match event {
                PlayEvent::Hint { from, to, .. } => Some(format!("{from}{to}")),
                _ => None,
            })
            .expect("应给出提示");
        let before = app.position().to_fen();
        let wrong = app
            .position()
            .legal_moves()
            .into_iter()
            .find(|mv| mv.to_string() != expected)
            .expect("应存在非解法的合法着法");

        assert!(app.click_at(app.square_center(wrong.from)));
        assert!(app.click_at(app.square_center(wrong.to)));

        assert_eq!(app.position().to_fen(), before, "错误着法不得改变局面");
        assert!(
            app.message().is_some_and(|text| text.contains("不是解法")),
            "应提示这步不是解法：{:?}",
            app.message()
        );
    }

    #[test]
    fn puzzle_hint_counts_and_shows_from_to() {
        let temp = TempDir::new();
        let mut app = puzzle_app(&temp);

        app.show_hint();
        assert_eq!(app.puzzle_hints_used(), 1, "提示计数应递增");
        let text = app.message().expect("应显示提示").to_string();
        assert!(text.contains("提示"), "提示文本应包含「提示」：{text}");
        assert!(text.contains('→'), "提示文本应包含起终点：{text}");

        app.show_hint();
        assert_eq!(app.puzzle_hints_used(), 2);
    }

    #[test]
    fn next_puzzle_switches_to_unsolved() {
        let temp = TempDir::new();
        let mut app = puzzle_app(&temp);
        let first = app.puzzle_id().expect("当前残局题");
        solve_current_puzzle(&mut app);

        assert!(app.next_puzzle(), "应能切换到下一道未解题目");
        let current = app.puzzle_id().expect("应有当前题目");
        assert_ne!(current, first, "不应停留在已解题目");
        assert!(!app.puzzle_progress().expect("残局进度").is_solved(&current));
    }

    #[test]
    fn puzzle_select_hint_and_next_keep_state_consistent() {
        let temp = TempDir::new();
        let mut app = puzzle_app(&temp);
        let first = app.puzzle_id().expect("当前残局题");

        assert!(app.select_puzzle(1), "应能切换到第二道题");
        let second = app.puzzle_id().expect("切换后应仍有题目");
        assert_ne!(second, first, "题目应已切换");
        assert_eq!(app.puzzle_step(), 0);
        assert_eq!(app.puzzle_hints_used(), 0);
        assert!(!app.puzzle_solved());
        let puzzle = app.game.snapshot().puzzle.expect("残局快照");
        assert!(puzzle.total > 0, "题目应有参考解法步数");

        app.show_hint();
        assert_eq!(app.puzzle_hints_used(), 1, "提示次数应递增");
        assert!(app.puzzle_hint.is_some(), "应显示提示文本");
        app.reset_puzzle();
        assert_eq!(app.puzzle_step(), 0, "重试应清空已走步数");
        assert_eq!(app.puzzle_hints_used(), 0, "重试应清空本次提示次数");
        assert!(app.puzzle_hint.is_none(), "重试应清除提示文本");

        solve_current_puzzle(&mut app);
        assert!(app.puzzle_solved(), "按提示走完应解出");
        assert!(app.next_puzzle(), "解出后应能进入下一题");
        let third = app.puzzle_id().expect("应有下一题");
        assert_ne!(third, second, "下一题不得停留在刚解出的题目");
        assert!(!app.puzzle_progress().expect("残局进度").is_solved(&third));
        assert_eq!(app.puzzle_step(), 0);
        assert!(app.puzzle_hint.is_none());
    }

    #[test]
    fn online_pending_blocks_repeated_clicks() {
        let (mut app, events, outbox) = online_app(OnlineRole::Client, Color::Black);
        let _ = render(&mut app, 1200.0, 800.0);

        events
            .send(OnlineEvent::MoveAccepted {
                mv: "a3a4".to_string(),
                fen: String::new(),
            })
            .expect("注入红方走子");
        app.poll_lan(&egui::Context::default());

        assert!(app.click_at(app.square_center(square("a9"))));
        assert!(app.click_at(app.square_center(square("a8"))));
        match outbox.try_recv().expect("应发送一次请求") {
            Message::MoveRequest { mv } => assert_eq!(mv, "a9a8"),
            other => panic!("应发送 move_request，实际 {other:?}"),
        }

        // 等待确认期间再次尝试走子：不得重复发送。
        assert!(app.click_at(app.square_center(square("a9"))));
        assert!(app.click_at(app.square_center(square("a8"))));
        assert!(outbox.try_recv().is_err(), "等待确认期间不得重复发送");
        assert!(
            app.message()
                .is_some_and(|text| text.contains("等待对手确认")),
            "应提示等待确认：{:?}",
            app.message()
        );
    }

    #[test]
    fn online_rejected_request_does_not_set_last_move() {
        let (mut app, events, outbox) = online_app(OnlineRole::Host, Color::Red);
        let red = first_legal(app.position());
        app.play_move(red.from, red.to);
        assert_eq!(app.last_move, Some(red));
        let _ = outbox.try_recv().expect("房主走子应广播");

        events
            .send(OnlineEvent::MoveRequested("a0b0".to_string()))
            .expect("注入非法请求");
        app.poll_lan(&egui::Context::default());

        assert_eq!(app.last_move, Some(red), "被拒绝的请求不得改变上一步高亮");
        assert!(
            app.message().is_some_and(|text| text.contains("被拒绝")),
            "应提示请求被拒绝：{:?}",
            app.message()
        );
    }

    #[test]
    fn host_online_undo_and_restart_apply_locally_and_broadcast() {
        let (mut app, _events, outbox) = online_app(OnlineRole::Host, Color::Red);
        let red = first_legal(app.position());
        app.play_move(red.from, red.to);
        assert_eq!(app.ply(), 1);
        let _ = outbox.try_recv().expect("房主走子应广播");

        press(&mut app, Key::U);
        assert_eq!(app.ply(), 0, "房主悔棋应本地生效");
        assert!(matches!(
            outbox.try_recv().expect("应广播悔棋"),
            Message::UndoAccepted { .. }
        ));

        app.play_move(red.from, red.to);
        let _ = outbox.try_recv().expect("房主走子应广播");
        press(&mut app, Key::R);
        assert_eq!(app.ply(), 0, "房主重开应清空棋谱");
        assert!(matches!(
            outbox.try_recv().expect("应广播重开"),
            Message::RestartAccepted { .. }
        ));
        assert_eq!(app.mode(), Mode::Lan);
    }

    #[test]
    fn online_client_undo_is_a_request_until_host_accepts() {
        let (mut app, events, outbox) = online_app(OnlineRole::Client, Color::Black);
        events
            .send(OnlineEvent::MoveAccepted {
                mv: "a3a4".to_string(),
                fen: String::new(),
            })
            .expect("注入红方走子");
        app.poll_lan(&egui::Context::default());
        assert_eq!(app.ply(), 1);

        press(&mut app, Key::U);
        assert_eq!(app.ply(), 1, "客户端不得本地悔棋");
        assert!(app.game.snapshot().pending_request.is_some());
        match outbox.try_recv().expect("应发送悔棋请求") {
            Message::UndoRequest => {}
            other => panic!("应发送 undo_request，实际 {other:?}"),
        }
        press(&mut app, Key::U);
        assert!(
            app.message()
                .is_some_and(|text| text.contains("等待对手答复")),
            "重复请求应被拒绝：{:?}",
            app.message()
        );

        events
            .send(OnlineEvent::UndoAccepted {
                fen: Position::startpos().to_fen(),
            })
            .expect("注入同意悔棋");
        app.poll_lan(&egui::Context::default());
        assert_eq!(app.ply(), 0, "房主同意后客户端应回退");
        assert!(app.game.snapshot().pending_request.is_none());
    }

    #[test]
    fn host_accepts_peer_undo_request() {
        let (mut app, events, outbox) = online_app(OnlineRole::Host, Color::Red);
        let red = first_legal(app.position());
        app.play_move(red.from, red.to);
        let _ = outbox.try_recv().expect("房主走子应广播");

        events
            .send(OnlineEvent::UndoRequested)
            .expect("注入悔棋请求");
        app.poll_lan(&egui::Context::default());
        assert!(app.game.snapshot().request.is_some(), "应提示待确认请求");

        app.accept_request();
        assert_eq!(app.ply(), 0);
        assert!(app.game.snapshot().request.is_none());
        assert!(matches!(
            outbox.try_recv().expect("应广播同意"),
            Message::UndoAccepted { .. }
        ));

        events
            .send(OnlineEvent::UndoRequested)
            .expect("注入悔棋请求");
        app.poll_lan(&egui::Context::default());
        app.decline_request();
        assert!(matches!(
            outbox.try_recv().expect("应广播拒绝"),
            Message::UndoRejected { .. }
        ));
    }

    #[test]
    fn puzzle_ui_reports_undo_unsupported_and_resets_on_restart() {
        let temp = TempDir::new();
        let mut app = puzzle_app(&temp);
        let _ = render(&mut app, 1200.0, 800.0);
        let mv = hinted_move(&mut app);
        assert!(app.click_at(app.square_center(mv.from)));
        assert!(app.click_at(app.square_center(mv.to)));
        assert_eq!(app.puzzle_step(), 1);

        press(&mut app, Key::U);
        assert!(
            app.message()
                .is_some_and(|text| text.contains("残局模式") && text.contains("悔棋")),
            "残局悔棋提示应正确：{:?}",
            app.message()
        );
        assert_eq!(app.puzzle_step(), 1, "悔棋提示不得改变进度");

        press(&mut app, Key::R);
        assert!(
            app.message()
                .is_some_and(|text| text.contains("已重置本题")),
            "残局重开提示应正确：{:?}",
            app.message()
        );
        assert_eq!(app.puzzle_step(), 0);
    }

    #[test]
    fn start_puzzle_from_local_enters_puzzle_mode() {
        let temp = TempDir::new();
        let progress = temp.path().join("puzzles_progress.json");
        let mut app = app();
        app.puzzle_progress_path = Some(progress.clone());

        assert!(app.start_puzzle(), "本地对局应能进入残局挑战");
        assert_eq!(app.mode(), Mode::Puzzle);
        assert!(app.puzzle_id().is_some(), "应选中一道残局题");
        assert!(app.game.snapshot().puzzle.is_some(), "快照应包含残局信息");
        assert_eq!(
            app.puzzle_progress_path.as_deref(),
            Some(progress.as_path()),
            "进入残局后应保留进度路径，保证提示与完成度可落盘"
        );
    }

    #[test]
    fn speak_position_key_announces_coordinates() {
        let mut app = app();
        assert!(!app.handle_key(Key::V));
        let message = app.message().expect("按 V 应写入局面文本");
        assert!(message.contains("车 a0"), "{message}");
        assert!(message.contains("将 e9"), "{message}");
        assert!(message.starts_with("当前局面"), "{message}");
    }

    #[test]
    fn show_hint_in_local_mode_reports_without_moving() {
        let mut app = app();
        let before_position = app.position();
        let before_ply = app.ply();

        app.show_hint();
        assert!(app.hint_pending(), "提示应异步进行");
        assert!(
            poll_until(&mut app, |app| app.message().is_some()),
            "应等到提示结果"
        );

        assert!(
            app.message().is_some_and(|text| text.contains("提示")),
            "提示应给出可读文本：{:?}",
            app.message()
        );
        assert_eq!(app.position(), before_position, "提示不得改变局面");
        assert_eq!(app.ply(), before_ply, "提示不得改变手数");
    }

    #[test]
    fn export_then_import_roundtrips_record() {
        let mut source = app();
        for _ in 0..4 {
            let mv = first_legal(source.position());
            source.play_move(mv.from, mv.to);
        }
        let text = source.export_text();
        let expected_moves = source.moves();
        let expected_position = source.position();

        let mut target = app();
        target.import_record(&text);

        assert!(target.import_error.is_none());
        assert_eq!(target.moves(), expected_moves);
        assert_eq!(target.position(), expected_position);
        assert_eq!(target.ply(), expected_moves.len());
        assert_eq!(target.export_text(), text, "往返导入导出应保持文本一致");
    }

    #[test]
    fn terminal_checkmate_reports_result_and_restart_resets() {
        let fen = "4k4/R8/9/9/9/9/9/9/9/1R1K5 w - - 0 1";
        let initial = parse_xiangqi_fen(fen).expect("将死前局面合法");
        let mut app = XiangqiApp::from_play(local_play(initial), Mode::Local);

        app.play_move(square("b0"), square("b9"));
        assert_eq!(app.status(), Status::Checkmate { winner: Color::Red });
        assert!(
            app.message().is_some_and(|text| text.contains("将死")),
            "终局应提示将死：{:?}",
            app.message()
        );
        let text = render_panel_text(&mut app, 320.0, 800.0);
        assert!(text.contains("再来一局"), "终局应提供再来一局：{text}");

        press(&mut app, Key::R);
        assert!(app.pending_action.is_some(), "终局后键盘重开应二次确认");
        app.confirm_pending();
        assert_eq!(app.status(), Status::Ongoing);
        assert_eq!(app.position().to_fen(), fen);
        assert_eq!(app.ply(), 0);
    }

    #[test]
    fn copies_current_position_fen_to_clipboard() {
        let ctx = egui::Context::default();
        let mut app = app();
        let expected = app.position().to_fen();

        app.copy_position_fen(&ctx);

        let copied = ctx.output(|output| {
            output.commands.iter().find_map(|command| match command {
                egui::OutputCommand::CopyText(text) => Some(text.clone()),
                _ => None,
            })
        });
        assert_eq!(copied.as_deref(), Some(expected.as_str()));
        assert!(
            app.message
                .as_deref()
                .is_some_and(|text| text.contains("FEN")),
            "应提示已复制 FEN：{:?}",
            app.message
        );
    }

    #[test]
    fn view_preferences_are_persisted() {
        let temp = TempDir::new();
        let path = temp.path().join("view");
        let mut app = app();
        app.view_path = Some(path.clone());

        app.set_show_eval(false);
        app.set_reduce_motion(true);
        app.set_show_coords(false);
        app.set_board_flipped(true);

        assert_eq!(
            prefs::load_view(&path),
            Some(prefs::ViewPrefs {
                show_eval: false,
                reduce_motion: true,
                show_coords: false,
                flipped: true,
            }),
            "评估条、减少动效、坐标与翻转开关应写入视图偏好"
        );
    }

    #[test]
    fn starting_new_game_requests_confirmation_for_unfinished_game() {
        let mut app = app();
        let mv = first_legal(Position::startpos());
        app.play_move(mv.from, mv.to);
        app.new_mode = Mode::Local;

        app.request_start_new_game();
        assert_eq!(
            app.pending_action,
            Some(PendingAction::NewGame),
            "未结束棋谱应先确认"
        );
        assert_eq!(app.ply(), 1, "确认前不得清空棋谱");

        app.confirm_pending();
        assert_eq!(app.pending_action, None);
        assert_eq!(app.ply(), 0, "确认后开始新对局");
    }

    #[test]
    fn applies_custom_fen_without_moves_immediately() {
        let mut source = app();
        let mv = first_legal(Position::startpos());
        source.play_move(mv.from, mv.to);
        let fen = source.position().to_fen();

        let mut app = app();
        app.new_mode = Mode::Local;
        app.start_fen_text = format!("  {fen}  ");
        app.apply_start_fen();

        assert_eq!(app.pending_action, None);
        assert_eq!(app.ply(), 0);
        assert_eq!(app.position().to_fen(), fen, "应以自定义局面开始");
        assert_eq!(app.initial_position().to_fen(), fen, "重开应保留起始局面");
        assert_eq!(app.start_fen_text, fen, "应回写规范化 FEN");
    }

    #[test]
    fn applying_fen_with_unfinished_game_requires_confirmation() {
        let mut source = app();
        let mv = first_legal(Position::startpos());
        source.play_move(mv.from, mv.to);
        let fen = source.position().to_fen();

        let mut app = app();
        app.new_mode = Mode::Local;
        let mv = first_legal(Position::startpos());
        app.play_move(mv.from, mv.to);
        app.start_fen_text = fen.clone();
        app.apply_start_fen();

        assert_eq!(app.pending_action, Some(PendingAction::ApplyFen));
        assert_eq!(app.ply(), 1, "确认前不得清空棋谱");

        app.confirm_pending();
        assert_eq!(app.pending_action, None);
        assert_eq!(app.ply(), 0);
        assert_eq!(app.position().to_fen(), fen);
    }

    #[test]
    fn invalid_custom_fen_keeps_current_game() {
        let mut app = app();
        let before = app.position().to_fen();
        app.start_fen_text = "not a fen".to_string();
        app.apply_start_fen();
        assert_eq!(app.pending_action, None);
        assert_eq!(app.position().to_fen(), before, "非法 FEN 不应改变对局");
        assert!(
            app.message
                .as_deref()
                .is_some_and(|text| text.contains("无效")),
            "应提示 FEN 无效：{:?}",
            app.message
        );
    }

    #[test]
    fn standard_start_restores_initial_position() {
        let mut app = app();
        app.start_fen_text = "garbage".to_string();
        app.apply_standard_start();
        assert_eq!(
            app.initial_position().to_fen(),
            Position::startpos().to_fen()
        );
        assert_eq!(app.ply(), 0);
    }

    #[test]
    fn handicap_presets_are_valid_and_remove_black_pieces() {
        for (label, fen) in HANDICAP_PRESETS {
            let position =
                parse_xiangqi_fen(fen).unwrap_or_else(|err| panic!("{label} 应可解析：{err}"));
            assert_eq!(position.side_to_move(), Color::Red, "{label} 应由红方先行");
            let count = |kind| {
                position
                    .board()
                    .pieces()
                    .filter(|(_, piece)| piece.color == Color::Black && piece.kind == kind)
                    .count()
            };
            assert_eq!(count(PieceKind::King), 1, "{label} 黑方应有将");
            match label {
                "黑方少双马" => {
                    assert_eq!(count(PieceKind::Horse), 0, "{label} 不应有马");
                    assert_eq!(count(PieceKind::Chariot), 2, "{label} 应保留双车");
                }
                "黑方少双车" => {
                    assert_eq!(count(PieceKind::Chariot), 0, "{label} 不应有车");
                    assert_eq!(count(PieceKind::Horse), 2, "{label} 应保留双马");
                }
                "黑方少车马炮" => {
                    assert_eq!(count(PieceKind::Chariot), 0, "{label} 不应有车");
                    assert_eq!(count(PieceKind::Horse), 0, "{label} 不应有马");
                    assert_eq!(count(PieceKind::Cannon), 0, "{label} 不应有炮");
                }
                other => panic!("未知预设：{other}"),
            }
        }
    }

    #[test]
    fn applying_handicap_preset_starts_from_that_position() {
        let mut app = app();
        app.new_mode = Mode::Local;
        let (label, fen) = HANDICAP_PRESETS[0];
        app.apply_handicap_preset(fen);
        assert_eq!(
            app.initial_position().to_fen(),
            fen,
            "{label} 应成为起始局面"
        );
        assert_eq!(app.start_fen_text, fen);
        assert_eq!(app.ply(), 0);
    }

    #[test]
    fn board_editor_defaults_to_valid_standard_position() {
        let editor = BoardEditor::new();
        assert_eq!(
            editor.to_position().expect("标准开局应合法").to_fen(),
            xq_core::START_FEN
        );
    }

    #[test]
    fn board_editor_rejects_invalid_setups() {
        let mut editor = BoardEditor::new();
        editor.clear();
        assert!(
            editor
                .to_position()
                .unwrap_err()
                .contains("红方必须恰好有一个"),
            "空棋盘应因缺少帅被拒"
        );

        editor.place(square("e0"));
        editor.palette = Some(Piece::new(Color::Black, PieceKind::King));
        // 黑将错开一路，避免将帅照面。
        editor.place(square("d9"));
        assert!(editor.to_position().is_ok(), "双将应在九宫内成立");

        // 先把黑将从 d9 擦除，再放到九宫外的 a9，避免出现两个黑将。
        editor.palette = None;
        editor.place(square("d9"));
        editor.palette = Some(Piece::new(Color::Black, PieceKind::King));
        editor.place(square("a9"));
        assert!(
            editor.to_position().unwrap_err().contains("九宫"),
            "将移出九宫应被拒"
        );
    }

    #[test]
    fn board_editor_rejects_piece_over_limit_and_opponent_in_check() {
        let mut editor = BoardEditor::new();
        editor.clear();
        editor.place(square("e0"));
        editor.palette = Some(Piece::new(Color::Black, PieceKind::King));
        editor.place(square("e9"));

        editor.palette = Some(Piece::new(Color::Black, PieceKind::Chariot));
        for name in ["a9", "b9", "c9"] {
            editor.place(square(name));
        }
        assert!(
            editor.to_position().unwrap_err().contains("最多"),
            "超过子力上限应被拒"
        );

        // 一个红车直照黑将：轮红方走时黑方已被将军，属于非法局面。
        let mut editor = BoardEditor::new();
        editor.clear();
        editor.place(square("e0"));
        editor.palette = Some(Piece::new(Color::Black, PieceKind::King));
        editor.place(square("e9"));
        editor.palette = Some(Piece::new(Color::Red, PieceKind::Chariot));
        editor.place(square("e5"));
        assert!(
            editor.to_position().unwrap_err().contains("非法"),
            "非轮走方被将军应被拒"
        );
    }

    #[test]
    fn board_editor_can_load_current_position() {
        let mut app = app();
        app.play_move(square("b0"), square("a2"));
        let current = app.position();
        app.open_board_editor();
        let editor = app.editor.as_mut().expect("应已打开摆棋");
        editor.load_from(&current);
        assert_eq!(editor.board, *current.board());
        assert_eq!(editor.side_to_move, current.side_to_move());
        assert!(editor.to_position().is_ok());
    }

    #[test]
    fn starting_from_editor_uses_edited_position() {
        let mut app = app();
        app.new_mode = Mode::Local;
        app.open_board_editor();
        let editor = app.editor.as_mut().expect("应已打开摆棋");
        editor.clear();
        editor.place(square("e0"));
        editor.palette = Some(Piece::new(Color::Black, PieceKind::King));
        editor.place(square("d9"));

        app.start_from_editor();
        assert!(app.editor.is_none(), "开始后应关闭编辑器");
        assert_eq!(app.ply(), 0);
        assert_eq!(
            app.position().board().get(square("e0")).map(|p| p.kind),
            Some(PieceKind::King)
        );
        assert_eq!(
            app.position().board().get(square("d9")).map(|p| p.kind),
            Some(PieceKind::King)
        );
    }

    #[test]
    fn editor_error_keeps_editor_open() {
        let mut app = app();
        app.open_board_editor();
        if let Some(editor) = app.editor.as_mut() {
            editor.clear();
        }
        app.start_from_editor();
        assert!(app.editor.is_some(), "非法摆棋应保留编辑器");
        assert!(
            app.editor
                .as_ref()
                .and_then(|editor| editor.error.as_deref())
                .is_some(),
            "应显示校验错误"
        );
        assert_eq!(app.ply(), 0);
    }

    #[test]
    fn editor_blocks_shortcuts_and_escape_closes_it() {
        let mut app = app();
        let before = app.ply();
        app.open_board_editor();
        assert!(!app.handle_key(Key::Enter), "弹窗内回车不应落子");
        assert!(app.editor.is_some(), "回车不应关闭摆棋");
        assert_eq!(app.ply(), before, "弹窗内快捷键不得改变对局");

        assert!(!app.handle_key(Key::Escape));
        assert!(app.editor.is_none(), "Esc 应关闭摆棋");
    }

    #[test]
    fn low_time_warning_fires_once_and_resets_above_threshold() {
        let mut warned = [false; 2];
        let clock = ClockSnapshot {
            red_ms: 9_000,
            black_ms: 20_000,
            increment_ms: 0,
            initial_ms: 60_000,
            active: Some(Color::Red),
        };
        assert_eq!(low_time_warning(&clock, &mut warned), Some(Color::Red));
        assert_eq!(
            low_time_warning(&clock, &mut warned),
            None,
            "同一方只提醒一次"
        );

        let recovered = ClockSnapshot {
            red_ms: 11_000,
            ..clock
        };
        assert_eq!(low_time_warning(&recovered, &mut warned), None);
        assert!(!warned[0], "回到阈值以上应重置提醒");
        assert_eq!(
            low_time_warning(&clock, &mut warned),
            Some(Color::Red),
            "再次跌破阈值应重新提醒"
        );
    }

    #[test]
    fn low_time_warning_waits_for_active_clock() {
        let mut warned = [false; 2];
        let paused = ClockSnapshot {
            red_ms: 5_000,
            black_ms: 5_000,
            increment_ms: 0,
            initial_ms: 60_000,
            active: None,
        };
        assert_eq!(low_time_warning(&paused, &mut warned), None, "停表不提醒");

        let running = ClockSnapshot {
            active: Some(Color::Black),
            ..paused
        };
        assert_eq!(
            low_time_warning(&running, &mut warned),
            Some(Color::Black),
            "继续计时后提醒当前计时方"
        );
    }

    #[test]
    fn starting_new_game_remembers_settings() {
        let temp = TempDir::new();
        let path = temp.path().join("last_game");
        let mut app = app();
        app.last_game_path = Some(path.clone());
        app.new_mode = Mode::Local;
        app.new_ai_color = Color::Red;
        app.new_strength = StrengthLevel::L6;
        app.new_time_control = TimeControlChoice::Rapid;
        app.start_new_game();
        assert_eq!(app.mode(), Mode::Local);
        assert_eq!(
            prefs::load_last_game(&path),
            Some(prefs::LastGame {
                mode: Mode::Local,
                ai_color: Color::Red,
                strength: StrengthLevel::L6,
                time_control: TimeControlChoice::Rapid,
            }),
            "开始新对局应记住模式、AI 执方、棋力与时间制"
        );
    }

    #[test]
    fn restores_last_game_settings_into_new_game_panel() {
        let temp = TempDir::new();
        let path = temp.path().join("last_game");
        prefs::save_last_game(
            &path,
            prefs::LastGame {
                mode: Mode::Ai,
                ai_color: Color::Red,
                strength: StrengthLevel::L8,
                time_control: TimeControlChoice::Classical,
            },
        )
        .expect("写入上次设置");

        let mut app = app_with_mode(Mode::Ai);
        app.engine_ready = true;
        app.last_game_path = Some(path.clone());
        app.restore_last_game();
        assert_eq!(app.new_mode, Mode::Ai);
        assert_eq!(app.new_ai_color, Color::Red);
        assert_eq!(app.new_strength, StrengthLevel::L8);
        assert_eq!(app.new_time_control, TimeControlChoice::Classical);
        let clock = app.clock().expect("恢复时间制后当前对局应启用计时");
        assert_eq!(clock.initial_ms, 30 * 60_000, "应采用慢棋 30+10");
        assert_eq!(clock.active, Some(Color::Red));

        // 引擎不可用时构造阶段已回退本地：不把面板恢复成无法开始的人机。
        let mut fallback = app_with_mode(Mode::Local);
        fallback.engine_ready = false;
        fallback.last_game_path = Some(path);
        fallback.restore_last_game();
        assert_eq!(fallback.new_mode, Mode::Local, "引擎不可用时保持本地");
        assert_eq!(fallback.new_ai_color, Color::Red, "其它设置仍应恢复");
        assert!(fallback.clock().is_some(), "回退本地后时间制仍应与面板一致");
    }

    #[test]
    fn restores_custom_time_control_into_panel_and_clock() {
        let temp = TempDir::new();
        let path = temp.path().join("last_game");
        prefs::save_last_game(
            &path,
            prefs::LastGame {
                mode: Mode::Local,
                ai_color: Color::Black,
                strength: StrengthLevel::L5,
                time_control: TimeControlChoice::Custom {
                    minutes: 12,
                    increment: 8,
                },
            },
        )
        .expect("写入自定义时间制");

        let mut app = app();
        app.last_game_path = Some(path);
        app.restore_last_game();
        assert_eq!(
            app.new_time_control,
            TimeControlChoice::Custom {
                minutes: 12,
                increment: 8,
            }
        );
        let clock = app.clock().expect("恢复自定义时间制后应启用计时");
        assert_eq!(clock.initial_ms, 12 * 60_000);
        assert_eq!(clock.increment_ms, 8_000);
        assert_eq!(clock.active, Some(Color::Red));
    }

    #[test]
    fn starting_new_game_switches_modes_without_carrying_moves() {
        let temp = TempDir::new();
        let strength_path = temp.path().join("preferences");
        let mut app = app();
        app.strength_path = Some(strength_path.clone());
        app.engine_probe_stub = Some(true);
        let mv = first_legal(app.position());
        app.play_move(mv.from, mv.to);
        assert_eq!(app.ply(), 1);

        app.new_mode = Mode::Ai;
        app.new_ai_color = Color::Black;
        app.new_strength = xq_play::StrengthLevel::L7;
        app.start_new_game();
        assert_eq!(app.mode(), Mode::Ai);
        assert_eq!(app.ply(), 0, "新对局不得带着旧着法");
        assert_eq!(app.position(), Position::startpos());
        assert_eq!(
            app.game.snapshot().strength,
            Some(xq_play::StrengthLevel::L7),
            "新对局应采用所选棋力"
        );
        assert_eq!(
            prefs::load_strength(&strength_path),
            Some(xq_play::StrengthLevel::L7),
            "开始新人机对局应保存棋力偏好"
        );
        // 环境可能已配置真实引擎：要么记录回退原因，要么明确显示专业引擎。
        assert!(
            app.engine_note().is_some() || app.engine_label().contains("Pikafish"),
            "新人机对局必须显示真实引擎状态"
        );

        app.new_mode = Mode::Local;
        app.start_new_game();
        assert_eq!(app.mode(), Mode::Local);
        assert_eq!(app.ply(), 0);
        assert!(app.engine_note().is_none(), "本地对局不应残留引擎回退原因");
    }

    #[test]
    fn starting_ai_game_records_each_strength_level() {
        let temp = TempDir::new();
        let strength_path = temp.path().join("preferences");
        let mut app = app();
        app.strength_path = Some(strength_path.clone());
        app.engine_probe_stub = Some(true);

        for level in xq_play::StrengthLevel::ALL {
            app.new_mode = Mode::Ai;
            app.new_ai_color = Color::Black;
            app.new_strength = level;
            app.start_new_game();

            assert_eq!(app.mode(), Mode::Ai);
            assert_eq!(app.ply(), 0);
            assert_eq!(
                app.game.snapshot().strength,
                Some(level),
                "新对局快照应记录所选棋力 {level:?}"
            );
            assert_eq!(app.ai_color(), Some(Color::Black));
            assert_eq!(
                app.game.snapshot().my_color,
                Some(Color::Red),
                "人机执黑时玩家应执红"
            );
            assert_eq!(
                prefs::load_strength(&strength_path),
                Some(level),
                "每档开始后都应保存棋力偏好"
            );
        }
    }

    #[test]
    fn puzzle_progress_save_failure_is_reported_without_panicking() {
        let temp = TempDir::new();
        // 父路径是普通文件，创建进度目录必然失败。
        let blocker = temp.path().join("blocker");
        fs::write(&blocker, b"x").expect("写入占位文件");
        let path = blocker.join("progress.json");

        let mut app = XiangqiApp::new_puzzle(Some(path.clone()));
        app.set_progress_path(Some(path));
        assert!(app.select_puzzle(0));

        solve_current_puzzle(&mut app);

        assert!(app.puzzle_solved(), "解答正确仍应通关");
        assert!(
            app.message()
                .is_some_and(|text| text.contains("进度保存失败")),
            "保存失败应给出可读提示：{:?}",
            app.message()
        );
    }

    #[test]
    fn record_file_save_and_load_roundtrip() {
        let temp = TempDir::new();
        let path = temp.path().join("record.json");

        let mut app = app();
        let mv = first_legal(app.position());
        app.play_move(mv.from, mv.to);
        app.record_file_path = path.display().to_string();
        app.save_record_file();
        assert!(path.exists(), "应写入棋谱文件：{:?}", app.message());
        assert!(app.import_error.is_none(), "{:?}", app.import_error);
        let expected = app.export_text();

        let mut restored = app_with_mode(Mode::Local);
        restored.record_file_path = path.display().to_string();
        restored.load_record_file();
        assert!(
            restored.import_error.is_none(),
            "读取不应失败：{:?}",
            restored.import_error
        );
        assert_eq!(restored.export_text(), expected);
        assert_eq!(restored.mode, Mode::Local);
    }

    #[test]
    fn dangerous_restart_waits_for_confirmation() {
        let mut app = app();
        let mv = first_legal(app.position());
        app.play_move(mv.from, mv.to);
        assert_eq!(app.ply(), 1);

        app.request_confirm(PendingAction::Restart);
        assert_eq!(app.ply(), 1, "请求确认前不应重开");
        app.cancel_confirm();
        assert_eq!(app.ply(), 1, "取消后对局状态不变");
        assert!(app.pending_action.is_none());

        app.request_confirm(PendingAction::Restart);
        app.confirm_pending();
        assert_eq!(app.ply(), 0, "确认后应重开");
    }

    #[test]
    fn resign_requires_confirmation() {
        let mut app = app();
        app.request_confirm(PendingAction::Resign);
        assert!(!app.status().is_over(), "确认前不应判负");
        app.confirm_pending();
        assert!(app.status().is_over(), "确认后应结束对局");
    }

    #[test]
    fn leaving_ai_game_requires_confirmation() {
        let mut app = app_with_mode(Mode::Ai);
        app.request_confirm(PendingAction::LeaveAiGame);
        assert_eq!(app.mode, Mode::Ai, "确认前应保持人机模式");
        app.confirm_pending();
        assert_eq!(app.mode, Mode::Local, "确认后回到本地模式");
    }

    #[test]
    fn escape_cancels_pending_confirmation_instead_of_quitting() {
        let mut app = app();
        app.request_confirm(PendingAction::Resign);
        assert!(!app.handle_key(Key::Escape), "确认中按 Esc 不应退出程序");
        assert!(app.pending_action.is_none());
        assert!(!app.status().is_over(), "取消确认不应判负");
    }

    #[test]
    fn theme_selection_is_persisted() {
        let temp = TempDir::new();
        let path = temp.path().join("theme");
        let mut app = app();
        app.theme_path = Some(path.clone());

        app.set_theme(crate::theme::ThemeKind::Ink);
        assert_eq!(prefs::load_theme(&path), Some(crate::theme::ThemeKind::Ink));

        app.set_theme(crate::theme::ThemeKind::Contrast);
        assert_eq!(
            prefs::load_theme(&path),
            Some(crate::theme::ThemeKind::Contrast)
        );
    }

    #[test]
    fn sound_preferences_persist_enabled_and_volume_together() {
        let temp = TempDir::new();
        let path = temp.path().join("sound");
        let mut app = app();
        app.sound_path = Some(path.clone());

        app.set_sound_volume(35);
        assert_eq!(
            prefs::load_sound_prefs(&path),
            Some(prefs::SoundPrefs {
                enabled: true,
                volume: 35,
            })
        );

        app.set_sound_enabled(false);
        assert_eq!(
            prefs::load_sound_prefs(&path),
            Some(prefs::SoundPrefs {
                enabled: false,
                volume: 35,
            }),
            "切换开关不得重置音量"
        );

        app.set_sound_volume(255);
        assert_eq!(app.sound.volume(), 100, "音量应钳制到 100");
        assert_eq!(
            prefs::load_sound_prefs(&path),
            Some(prefs::SoundPrefs {
                enabled: false,
                volume: 100,
            })
        );
    }
}
