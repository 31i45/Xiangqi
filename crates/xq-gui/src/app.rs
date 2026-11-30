//! 主界面状态与 egui 应用实现。
//!
//! 绘制、输入映射与对局交互分别拆分到 [`crate::views`]、[`crate::input`] 与
//! [`crate::actions`]；本模块保留状态字段、构造入口、每帧轮询与模式编排。

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use egui::{Pos2, Rect};
use xq_core::{Color, Move, PieceKind, Position, Square, Status};
use xq_identity::Identity;
use xq_play::{
    ClockSnapshot, MatchConfig, Mode as PlayMode, OnlineRole, PeerStatus, Play, PlayEvent,
    ReviewMark, ReviewReport, StrengthLevel, TimeControl,
};

use crate::actions::BoardEditor;
use crate::fonts;
use crate::labels::{color_name, online_status_message, status_text};
use crate::prefs;
use crate::sound::{Cue, Sound};
use crate::theme::ThemeKind;

/// 对局运行模式。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// 本地双人同屏。
    Local,
    /// 人机对战。
    Ai,
    /// 残局挑战。
    Puzzle,
    /// 联机快速匹配。
    Lan,
}

impl Mode {
    /// 模式的中文名称。
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Local => "本地双人",
            Self::Ai => "人机对战",
            Self::Puzzle => "残局挑战",
            Self::Lan => "联机对战",
        }
    }
}

/// 「新对局」面板的时间制选项。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TimeControlChoice {
    /// 不限时。
    Off,
    /// 超快棋：3 分钟 + 2 秒。
    Blitz,
    /// 快棋：10 分钟 + 5 秒。
    Rapid,
    /// 慢棋：30 分钟 + 10 秒。
    Classical,
    /// 自定义：分钟数与每步加秒。
    Custom {
        /// 每方初始分钟。
        minutes: u16,
        /// 每步加秒。
        increment: u16,
    },
}

impl TimeControlChoice {
    /// 预设选项，按由短到长排列；自定义单独处理。
    pub(crate) const ALL: [Self; 4] = [Self::Off, Self::Blitz, Self::Rapid, Self::Classical];

    /// 中文名称。
    pub(crate) fn name(self) -> String {
        match self {
            Self::Off => "不限时".to_string(),
            Self::Blitz => "超快棋 3+2".to_string(),
            Self::Rapid => "快棋 10+5".to_string(),
            Self::Classical => "慢棋 30+10".to_string(),
            Self::Custom { minutes, increment } => {
                format!("自定义 {minutes}+{increment}")
            }
        }
    }

    /// 对应的时间制；不限时返回 `None`。
    pub(crate) const fn control(self) -> Option<TimeControl> {
        match self {
            Self::Off => None,
            Self::Blitz => Some(TimeControl::new(3 * 60_000, 2_000)),
            Self::Rapid => Some(TimeControl::rapid()),
            Self::Classical => Some(TimeControl::classical()),
            Self::Custom { minutes, increment } => Some(TimeControl::new(
                minutes as u64 * 60_000,
                increment as u64 * 1_000,
            )),
        }
    }

    /// 持久化使用的稳定文本键。
    pub(crate) fn key(self) -> String {
        match self {
            Self::Off => "off".to_string(),
            Self::Blitz => "blitz".to_string(),
            Self::Rapid => "rapid".to_string(),
            Self::Classical => "classical".to_string(),
            Self::Custom { minutes, increment } => format!("custom:{minutes}:{increment}"),
        }
    }

    /// 由文本键解析时间制；未知或越界键返回 `None`。
    pub(crate) fn parse(text: &str) -> Option<Self> {
        match text {
            "off" => Some(Self::Off),
            "blitz" => Some(Self::Blitz),
            "rapid" => Some(Self::Rapid),
            "classical" => Some(Self::Classical),
            _ => {
                let rest = text.strip_prefix("custom:")?;
                let (minutes, increment) = rest.split_once(':')?;
                let minutes = minutes.parse::<u16>().ok()?;
                let increment = increment.parse::<u16>().ok()?;
                if !(1..=180).contains(&minutes) || increment > 60 {
                    return None;
                }
                Some(Self::Custom { minutes, increment })
            }
        }
    }
}

/// 创建本地对局门面；本地模式不会失败。
///
/// # Panics
///
/// 本地模式不涉及网络或引擎，构造失败属于不可达不变量；测试覆盖该路径。
#[allow(clippy::expect_used)]
pub(crate) fn local_play(initial: Position) -> Play {
    Play::new(MatchConfig {
        mode: PlayMode::Local,
        initial,
    })
    .expect("本地对局构造不会失败")
}

/// 由对局快照推断其运行模式，用于联机连接失败后恢复旧对局。
fn mode_of_play(play: &Play) -> Mode {
    let snapshot = play.snapshot();
    if snapshot.role.is_some() {
        Mode::Lan
    } else if snapshot.puzzle.is_some() {
        Mode::Puzzle
    } else if snapshot.strength.is_some() {
        Mode::Ai
    } else {
        Mode::Local
    }
}

/// 上次对局模式，供启动时决定初始模式。
///
/// 只有记录为本地或人机时才返回；残局与联机不会在下次启动时自动进入。
#[must_use]
pub fn last_game_mode() -> Option<Mode> {
    prefs::default_last_game_path()
        .as_deref()
        .and_then(prefs::load_last_game)
        .map(|saved| saved.mode)
}

/// 上次窗口几何：内容区宽高（逻辑点）与是否最大化。
///
/// 首次启动或偏好损坏时返回 `None`，由调用方采用默认的最大化策略。
#[must_use]
pub fn startup_window() -> Option<(f32, f32, bool)> {
    prefs::default_window_path()
        .as_deref()
        .and_then(prefs::load_window)
        .map(|window| (window.width as f32, window.height as f32, window.maximized))
}

/// 从视口信息提取可持久化几何；最小化、尺寸未知或越界时返回 `None`。
pub(crate) fn window_prefs_from_info(info: &egui::ViewportInfo) -> Option<prefs::WindowPrefs> {
    if info.minimized == Some(true) {
        return None;
    }
    let rect = info.inner_rect?;
    let width = rect.width().round();
    let height = rect.height().round();
    if !(640.0..=20_000.0).contains(&width) || !(480.0..=20_000.0).contains(&height) {
        return None;
    }
    Some(prefs::WindowPrefs {
        width: width as u32,
        height: height as u32,
        maximized: info.maximized.unwrap_or(false),
    })
}

/// 中国象棋桌面应用。
pub struct XiangqiApp {
    pub(crate) game: Play,
    pub(crate) theme_kind: ThemeKind,
    pub(crate) cursor: Square,
    /// 键盘光标是否可见：仅键盘操作后显示，鼠标点击后隐藏，避免残留方框。
    pub(crate) cursor_visible: bool,
    pub(crate) selected: Option<Square>,
    pub(crate) legal_targets: Vec<Square>,
    /// 鼠标拖拽中的起点；`None` 表示没有拖拽。
    pub(crate) drag_source: Option<Square>,
    /// 拖拽中的指针位置（屏幕坐标），用于绘制跟随棋子。
    pub(crate) drag_pointer: Option<egui::Pos2>,
    pub(crate) last_move: Option<Move>,
    /// 最近一手中文记谱缓存：`(复盘游标, 当前局面 FEN, 记谱)`。
    ///
    /// 用于读屏播报；只在游标或局面变化时重放棋谱，避免每帧开销。
    pub(crate) last_move_note_cache: Option<(usize, String, Option<String>)>,
    pub(crate) message: Option<String>,
    /// 「试听」按钮旁的就地反馈，避免面板滚动时看不到底部提示。
    pub(crate) sound_test_note: Option<&'static str>,
    pub(crate) mode: Mode,
    /// 「新对局」面板中选择的模式，仅本地与人机。
    pub(crate) new_mode: Mode,
    /// 「新对局」面板中选择的 AI 执方。
    pub(crate) new_ai_color: Color,
    /// 「新对局」面板中选择的棋力档位。
    pub(crate) new_strength: StrengthLevel,
    /// 「新对局」面板中选择的时间制。
    pub(crate) new_time_control: TimeControlChoice,
    /// 「起始局面」输入框中的 FEN 文本。
    pub(crate) start_fen_text: String,
    /// 已通过校验、等待确认应用的自定义起始局面。
    pub(crate) pending_fen: Option<Position>,
    /// 可视化摆棋编辑器；`None` 表示未打开。
    pub(crate) editor: Option<BoardEditor>,
    /// 低时提醒是否已发出：红、黑各一位。
    pub(crate) low_time_warned: [bool; 2],
    /// 棋力偏好的保存路径；`None` 表示不持久化。
    pub(crate) strength_path: Option<PathBuf>,
    /// 外部引擎上限偏好；`None` 表示使用档位默认上限。
    pub(crate) engine_prefs: Option<prefs::EnginePrefs>,
    /// 引擎上限偏好的保存路径；`None` 表示不持久化。
    pub(crate) engine_prefs_path: Option<PathBuf>,
    /// 棋谱窗口是否打开。
    pub(crate) show_record_window: bool,
    /// 棋谱窗口中的文本框内容。
    pub(crate) record_text: String,
    /// 棋谱导入失败的错误信息；成功后清空。
    pub(crate) import_error: Option<String>,
    /// 从历史位置落子后记录的「分叉起点」手数。
    pub(crate) fork_notice: Option<usize>,
    /// 最近一帧棋盘网格的屏幕矩形，供鼠标命中测试使用。
    pub(crate) board_rect: Rect,
    /// 进度文件路径；`None` 表示本次运行不读写进度。
    pub(crate) puzzle_progress_path: Option<PathBuf>,
    /// 最近一次显示的提示文本（残局、本地与人机通用）。
    pub(crate) puzzle_hint: Option<String>,
    /// 复盘分析缓存的明显失误；按需点击「分析复盘」刷新。
    pub(crate) review: Vec<ReviewMark>,
    /// 复盘子力差曲线（红方视角，兵=10）。
    pub(crate) review_curve: Vec<i32>,
    /// 后台复盘任务；完成后由每帧轮询取回结果。
    pub(crate) review_job: Option<ReviewJob>,
    /// 快速匹配服务地址。
    pub(crate) hub_addr: String,
    /// 局域网直连的监听端口文本。
    pub(crate) lan_port: String,
    /// 局域网直连的对手地址文本。
    pub(crate) lan_peer_addr: String,
    /// 本机身份展示名；`None` 表示未能加载身份。
    pub(crate) identity_display_name: Option<String>,
    /// 联机面板的状态文本。
    pub(crate) lan_status: String,
    /// 加入房间前被替换的旧对局；连接失败时用于回滚。
    pub(crate) lan_backup: Option<Play>,
    /// 棋谱存档/读档使用的文件路径文本。
    pub(crate) record_file_path: String,
    /// 主题偏好的保存路径；`None` 表示不持久化。
    pub(crate) theme_path: Option<PathBuf>,
    /// 视图偏好的保存路径；`None` 表示不持久化。
    pub(crate) view_path: Option<PathBuf>,
    /// 音效播放器；只有真实启动时才会打开设备。
    pub(crate) sound: Sound,
    /// 音效偏好的保存路径；`None` 表示不持久化。
    pub(crate) sound_path: Option<PathBuf>,
    /// 上次对局设置的保存路径；`None` 表示不持久化。
    pub(crate) last_game_path: Option<PathBuf>,
    /// 窗口几何的保存路径；`None` 表示不持久化。
    pub(crate) window_path: Option<PathBuf>,
    /// 上次已写入的窗口几何，用于避免每帧重复写盘。
    pub(crate) last_window: Option<prefs::WindowPrefs>,
    /// 上次写盘时间，用于限制拖动窗口时的写入频率。
    pub(crate) last_window_save: Option<Instant>,
    /// 是否显示首启引导卡。
    pub(crate) welcome_pending: bool,
    /// 外部引擎可执行文件路径文本；留空表示按环境变量与 PATH 查找。
    pub(crate) engine_bin_text: String,
    /// 外部引擎路径偏好的保存路径；`None` 表示不持久化。
    pub(crate) engine_bin_path: Option<PathBuf>,
    /// 专业引擎是否已通过握手校验。
    pub(crate) engine_ready: bool,
    /// 最近一次引擎检测结果，供界面展示。
    pub(crate) engine_status: String,
    /// 测试用：绕开真实进程探测，直接指定探测结果。
    #[cfg(test)]
    pub(crate) engine_probe_stub: Option<bool>,
    /// 是否翻转棋盘视角（黑方在下）。
    pub(crate) board_flipped: bool,
    /// 是否显示评估条与最佳着箭头。
    pub(crate) show_eval: bool,
    /// 是否减少动效。
    pub(crate) reduce_motion: bool,
    /// 是否在棋盘四边绘制坐标标签。
    pub(crate) show_coords: bool,
    /// 最近一步落子动画。
    pub(crate) move_anim: Option<MoveAnim>,
    /// 自动恢复点文件。
    pub(crate) recovery_path: Option<PathBuf>,
    /// 是否存在待恢复的对局。
    pub(crate) recovery_pending: bool,
    /// 最近对局目录。
    pub(crate) recent_dir: Option<PathBuf>,
    /// 最近对局列表（显示名、路径）。
    pub(crate) recent_games: Vec<(String, PathBuf)>,
    /// 等待用户确认的危险操作。
    pub(crate) pending_action: Option<crate::actions::PendingAction>,
    /// 确认框首次显示时是否把焦点放到「取消」，避免回车误确认危险操作。
    pub(crate) confirm_focus_pending: bool,
    /// 上一帧是否有控件持有键盘焦点；用于区分「Esc 释放焦点」与「Esc 退出」。
    pub(crate) widget_focus_last_frame: bool,
}

/// 一步棋的落子动画。
#[derive(Clone, Copy, Debug)]
pub(crate) struct MoveAnim {
    /// 起点。
    pub from: xq_core::Square,
    /// 终点。
    pub to: xq_core::Square,
    /// 动画开始时间。
    pub started: std::time::Instant,
}

/// 后台复盘任务：接收线程返回的报告或错误。
pub(crate) struct ReviewJob {
    /// 后台分析线程的结果通道。
    pub(crate) rx: std::sync::mpsc::Receiver<Result<ReviewReport, String>>,
}

impl XiangqiApp {
    /// 由 eframe 创建上下文构造应用：安装中文字体并设置初始主题。
    ///
    /// 启动时 best-effort 加载本机身份，仅用于展示与匹配名。
    #[must_use]
    pub fn new(cc: &eframe::CreationContext<'_>, initial: Position, mode: Mode) -> Self {
        let mut app = if mode == Mode::Puzzle {
            let fonts_ok = fonts::install_cjk_fonts(&cc.egui_ctx);
            let mut app = Self::new_puzzle(None);
            if !fonts_ok {
                app.message = Some("未找到系统中文字体，中文可能显示为方框".to_string());
            }
            app
        } else if mode == Mode::Ai {
            let saved = prefs::default_last_game_path()
                .as_deref()
                .and_then(prefs::load_last_game);
            let strength = saved
                .map(|saved| saved.strength)
                .or_else(|| {
                    prefs::default_strength_path().and_then(|path| prefs::load_strength(&path))
                })
                .unwrap_or(prefs::DEFAULT_STRENGTH);
            let bin_path = prefs::default_engine_bin_path();
            let engine_bin = bin_path.as_deref().and_then(prefs::load_engine_bin);
            let ai_color = saved.map_or(Color::Black, |saved| saved.ai_color);
            Self::new_ai(initial, ai_color, strength, engine_bin, Some(cc))
        } else {
            let fonts_ok = fonts::install_cjk_fonts(&cc.egui_ctx);
            let mut app = Self::from_play(local_play(initial), mode);
            if !fonts_ok {
                app.message = Some("未找到系统中文字体，中文可能显示为方框".to_string());
            }
            app
        };
        app.load_identity_best_effort();
        app.engine_prefs = app
            .engine_prefs_path
            .as_deref()
            .and_then(prefs::load_engine);
        app.load_theme_best_effort();
        app.load_view_best_effort();
        app.load_engine_bin_best_effort();
        app.sound = Sound::try_new();
        let sound = app
            .sound_path
            .as_deref()
            .and_then(prefs::load_sound_prefs)
            .unwrap_or_default();
        app.sound.set_enabled(sound.enabled);
        app.sound.set_volume(sound.volume);
        app.welcome_pending = prefs::welcome_pending();
        app.check_recovery();
        app.refresh_engine_status();
        if app.mode == Mode::Ai && !app.engine_ready {
            let initial = app.initial_position();
            app.game = local_play(initial);
            app.mode = Mode::Local;
            app.new_mode = Mode::Local;
            app.message = Some(format!(
                "未连接专业引擎，已停留在本地模式（{}）",
                app.engine_status
            ));
        }
        app
    }

    /// 仅设置本次启动的主题，不写入用户偏好。
    ///
    /// 供 `--theme` 命令行预览与验收使用；用户仍可在面板中正常切换并持久化。
    pub fn preset_theme(&mut self, kind: ThemeKind) {
        self.theme_kind = kind;
    }

    /// 把上次对局设置恢复到「新对局」面板。
    ///
    /// 仅在命令行未显式指定 `--mode` 时调用。若上次是人机但专业引擎不可用，
    /// 构造阶段已回退本地并改写面板模式；这里保持本地，避免误导用户以为
    /// 可以立即开始人机对局。
    pub fn restore_last_game(&mut self) {
        let Some(saved) = self
            .last_game_path
            .as_deref()
            .and_then(prefs::load_last_game)
        else {
            return;
        };
        self.new_ai_color = saved.ai_color;
        self.new_strength = saved.strength;
        self.new_time_control = saved.time_control;
        // 启动即开始的对局与面板保持一致：面板记住的时间制同时应用到当前对局，
        // 避免出现「面板显示快棋、棋盘却没有计时」的矛盾状态。
        self.game.set_time_control(saved.time_control.control());
        if !(self.mode == Mode::Local && saved.mode == Mode::Ai && !self.engine_ready) {
            self.new_mode = saved.mode;
        }
    }

    /// 尽力记住窗口尺寸与最大化状态；拖动或缩放窗口时节流写盘。
    ///
    /// 最小化、尺寸未知或过小都不写入，避免把异常状态持久化。
    fn persist_window_best_effort(&mut self, ctx: &egui::Context) {
        let info = ctx.input(|input| input.viewport().clone());
        let Some(current) = window_prefs_from_info(&info) else {
            return;
        };
        if self.last_window == Some(current) {
            return;
        }
        let now = Instant::now();
        if let Some(last) = self.last_window_save
            && now.duration_since(last) < Duration::from_millis(500)
        {
            // 缩放结束后可能不再有新帧：预约一次重绘，确保最终尺寸仍能落盘。
            ctx.request_repaint_after(Duration::from_millis(500) - now.duration_since(last));
            return;
        }
        let Some(path) = self.window_path.clone() else {
            return;
        };
        if prefs::save_window(&path, current).is_ok() {
            self.last_window = Some(current);
        }
        self.last_window_save = Some(now);
    }

    /// 尽力加载上次使用的主题；失败时保持默认主题。
    fn load_theme_best_effort(&mut self) {
        if let Some(kind) = self.theme_path.as_deref().and_then(prefs::load_theme) {
            self.theme_kind = kind;
        }
    }

    /// 尽力加载视图偏好（评估条、减少动效、坐标与棋盘视角）；失败时保持默认。
    fn load_view_best_effort(&mut self) {
        if let Some(view) = self.view_path.as_deref().and_then(prefs::load_view) {
            self.show_eval = view.show_eval;
            self.reduce_motion = view.reduce_motion;
            self.show_coords = view.show_coords;
            // 人机模式始终按人类执方定向，避免恢复出反直觉的视角；
            // 本地/残局则恢复上次手动翻转的结果。
            if self.mode != Mode::Ai {
                self.board_flipped = view.flipped;
            }
        }
    }

    /// 尽力加载外部引擎路径；失败或未配置时保持为空。
    fn load_engine_bin_best_effort(&mut self) {
        if let Some(bin) = self
            .engine_bin_path
            .as_deref()
            .and_then(prefs::load_engine_bin)
        {
            self.engine_bin_text = bin.display().to_string();
        }
    }

    /// 尽力加载设备身份，只保留展示名；失败时保持「未识别设备」。
    fn load_identity_best_effort(&mut self) {
        if let Ok(identity) = Identity::load_or_create() {
            self.identity_display_name = Some(identity.display_name());
        }
    }

    /// 注入身份展示名，便于测试；`None` 表示未识别设备。
    pub fn set_identity_display_name(&mut self, name: Option<String>) {
        self.identity_display_name = name;
    }

    /// 测试构建时关闭所有真实用户目录的持久化，避免测试写入或覆盖用户偏好。
    #[cfg(test)]
    fn isolate_persistence(&mut self) {
        self.drag_source = None;
        self.drag_pointer = None;
        self.editor = None;
        self.recovery_path = None;
        self.recent_dir = None;
        self.theme_path = None;
        self.view_path = None;
        self.sound_path = None;
        self.last_game_path = None;
        self.window_path = None;
        self.last_window = None;
        self.last_window_save = None;
        self.strength_path = None;
        self.engine_prefs_path = None;
        self.engine_bin_path = None;
    }

    /// 由 [`Play`] 门面构造应用，便于测试注入假引擎或自定义进度路径。
    #[must_use]
    pub fn from_play(play: Play, mode: Mode) -> Self {
        let snapshot = play.snapshot();
        let mut app = Self::from_game(play, mode);
        #[cfg(test)]
        app.isolate_persistence();
        if let Some(human) = snapshot.my_color {
            app.board_flipped = human == Color::Black;
        }
        if let Some(ai_color) = snapshot.my_color.map(Color::opposite) {
            app.new_mode = Mode::Ai;
            app.new_ai_color = ai_color;
        }
        if let Some(strength) = snapshot.strength {
            app.new_strength = strength;
        }
        app
    }

    /// 创建人机对局应用。
    ///
    /// 传入 `cc` 时安装中文字体；测试可传 `None`。
    ///
    /// # Panics
    ///
    /// `Position` 与棋力档位均已在调用前校验，构造失败属于不可达不变量。
    #[must_use]
    #[allow(clippy::expect_used)]
    pub fn new_ai(
        initial: Position,
        ai_color: Color,
        strength: StrengthLevel,
        engine_bin: Option<PathBuf>,
        cc: Option<&eframe::CreationContext<'_>>,
    ) -> Self {
        let fonts_ok = cc.is_none_or(|cc| fonts::install_cjk_fonts(&cc.egui_ctx));
        let engine_path = prefs::default_engine_path();
        let engine = engine_path.as_deref().and_then(prefs::load_engine);
        let play = Play::new_configured(
            MatchConfig {
                mode: PlayMode::Ai { ai_color, strength },
                initial,
            },
            prefs::ladder_config(strength, engine, engine_bin.as_deref()),
        )
        .expect("人机对局构造不会失败");
        let mut app = Self::from_play(play, Mode::Ai);
        app.new_mode = Mode::Ai;
        app.new_ai_color = ai_color;
        app.new_strength = strength;
        app.engine_prefs = engine;
        app.engine_prefs_path = engine_path;
        app.engine_bin_text = engine_bin
            .map(|path| path.display().to_string())
            .unwrap_or_default();
        if !fonts_ok {
            app.message = Some("未找到系统中文字体，中文可能显示为方框".to_string());
        }
        #[cfg(test)]
        app.isolate_persistence();
        app
    }

    /// 创建残局挑战应用。
    ///
    /// `progress_path` 为 `None` 时使用系统配置目录下的默认文件；
    /// 启动时 best-effort 加载进度，缺失或损坏都按空进度处理。
    #[must_use]
    pub fn new_puzzle(progress_path: Option<PathBuf>) -> Self {
        let path = progress_path.or_else(default_progress_path);
        Self::build_puzzle(None, path)
    }

    /// 按题目 id 与进度路径构建残局应用；加载失败时退回空盘并提示。
    fn build_puzzle(puzzle_id: Option<String>, path: Option<PathBuf>) -> Self {
        match Play::new_puzzle_with_path(puzzle_id.as_deref(), path.clone()) {
            Ok(play) => {
                let mut app = Self::from_play(play, Mode::Puzzle);
                app.puzzle_progress_path = path;
                app
            }
            Err(err) => {
                let mut app = Self::from_play(local_play(Position::startpos()), Mode::Puzzle);
                app.puzzle_progress_path = path;
                app.message = Some(format!("题目加载失败：{err}"));
                app
            }
        }
    }

    /// 注入进度文件路径并按新路径重建残局门面；`None` 表示关闭持久化。
    ///
    /// 读取失败（文件缺失或内容损坏）按空进度处理，不会 panic。
    pub fn set_progress_path(&mut self, path: Option<PathBuf>) {
        self.puzzle_progress_path = path;
        if self.mode != Mode::Puzzle {
            return;
        }
        let puzzle_id = self.puzzle_id();
        match Play::new_puzzle_with_path(puzzle_id.as_deref(), self.puzzle_progress_path.clone()) {
            Ok(play) => {
                self.game = play;
                self.last_move = None;
                self.clear_selection();
                self.puzzle_hint = None;
            }
            Err(err) => self.message = Some(format!("题目加载失败：{err}")),
        }
    }

    /// 内部构造函数，统一初始化界面状态。
    fn from_game(game: Play, mode: Mode) -> Self {
        let new_mode = if mode == Mode::Ai {
            Mode::Ai
        } else {
            Mode::Local
        };
        Self {
            game,
            theme_kind: ThemeKind::Wood,
            cursor: Square { file: 4, rank: 4 },
            cursor_visible: false,
            selected: None,
            legal_targets: Vec::new(),
            drag_source: None,
            drag_pointer: None,
            last_move: None,
            last_move_note_cache: None,
            message: None,
            sound_test_note: None,
            mode,
            new_mode,
            new_ai_color: Color::Black,
            new_strength: prefs::DEFAULT_STRENGTH,
            new_time_control: TimeControlChoice::Off,
            start_fen_text: String::new(),
            pending_fen: None,
            editor: None,
            low_time_warned: [false; 2],
            strength_path: prefs::default_strength_path(),
            engine_prefs: None,
            engine_prefs_path: prefs::default_engine_path(),
            show_record_window: false,
            record_text: String::new(),
            import_error: None,
            fork_notice: None,
            board_rect: crate::views::board::default_board_rect(),
            puzzle_progress_path: None,
            puzzle_hint: None,
            review: Vec::new(),
            review_curve: Vec::new(),
            review_job: None,
            hub_addr: "127.0.0.1:9000".to_string(),
            lan_port: "9527".to_string(),
            lan_peer_addr: "127.0.0.1:9527".to_string(),
            identity_display_name: None,
            lan_status: "未连接".to_string(),
            lan_backup: None,
            record_file_path: default_record_path()
                .map(|path| path.display().to_string())
                .unwrap_or_else(|| "xiangqi-record.json".to_string()),
            theme_path: prefs::default_theme_path(),
            view_path: prefs::default_view_path(),
            sound: Sound::silent(),
            sound_path: prefs::default_sound_path(),
            last_game_path: prefs::default_last_game_path(),
            window_path: prefs::default_window_path(),
            last_window: None,
            last_window_save: None,
            welcome_pending: false,
            engine_bin_text: String::new(),
            engine_bin_path: prefs::default_engine_bin_path(),
            engine_ready: false,
            engine_status: "未检测专业引擎".to_string(),
            #[cfg(test)]
            engine_probe_stub: None,
            board_flipped: false,
            show_eval: true,
            reduce_motion: false,
            show_coords: true,
            move_anim: None,
            recovery_path: default_recovery_path(),
            recovery_pending: false,
            recent_dir: default_recent_dir(),
            recent_games: Vec::new(),
            pending_action: None,
            confirm_focus_pending: false,
            widget_focus_last_frame: false,
        }
    }

    /// 当前局面。
    #[must_use]
    pub fn position(&self) -> Position {
        self.game.snapshot().position
    }

    /// 已应用的着法数（复盘游标）。
    #[must_use]
    pub fn ply(&self) -> usize {
        self.game.snapshot().cursor
    }

    /// 完整棋谱文本。
    #[must_use]
    pub fn moves(&self) -> Vec<String> {
        self.game.snapshot().moves
    }

    /// 当前对局状态。
    #[must_use]
    pub fn status(&self) -> Status {
        self.game.snapshot().status
    }

    /// 当前子力差（红方视角，兵=1.0）。
    #[must_use]
    pub fn material_balance(&self) -> f32 {
        let mut balance = 0.0;
        for (_, piece) in self.position().board().pieces() {
            let value = match piece.kind {
                PieceKind::Chariot => 9.0,
                PieceKind::Cannon => 4.5,
                PieceKind::Horse => 4.0,
                PieceKind::Advisor | PieceKind::Elephant => 2.0,
                PieceKind::Pawn => 1.0,
                PieceKind::King => 0.0,
            };
            balance += if piece.color == Color::Red {
                value
            } else {
                -value
            };
        }
        balance
    }

    /// 当前计时快照；未启用时间制时为 `None`。
    #[must_use]
    pub fn clock(&self) -> Option<ClockSnapshot> {
        self.game.clock_snapshot()
    }

    /// 当前人机对局的引擎回退原因；`None` 表示未发生回退。
    #[must_use]
    pub fn engine_note(&self) -> Option<String> {
        self.game.snapshot().engine_note
    }

    /// 当前模式。
    #[must_use]
    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// 当前主题。
    #[must_use]
    pub fn theme_kind(&self) -> ThemeKind {
        self.theme_kind
    }

    /// 光标坐标。
    #[must_use]
    pub fn cursor(&self) -> Square {
        self.cursor
    }

    /// 已选中的棋子。
    #[must_use]
    pub fn selected(&self) -> Option<Square> {
        self.selected
    }

    /// 当前提示文本。
    #[must_use]
    pub fn message(&self) -> Option<&str> {
        self.message.as_deref()
    }

    /// AI 是否正在思考。
    #[must_use]
    pub fn is_thinking(&self) -> bool {
        self.game.snapshot().thinking
    }

    /// 是否正在后台分析提示。
    #[must_use]
    pub fn hint_pending(&self) -> bool {
        self.game.snapshot().hint_pending
    }

    /// 当前静默评估结果。
    #[must_use]
    pub(crate) fn eval(&self) -> Option<xq_play::EvalSnapshot> {
        self.game.snapshot().eval
    }

    /// 是否有静默评估在途。
    #[must_use]
    pub(crate) fn eval_pending(&self) -> bool {
        self.game.snapshot().eval_pending
    }

    /// 在局面变化时自动请求静默评估；关闭开关、思考中或对局结束时取消。
    ///
    /// 同一局面由 Play 内部按 FEN 去重，因此可以每帧调用。
    fn sync_eval(&mut self) {
        let supported = matches!(self.mode, Mode::Local | Mode::Ai) && !self.is_online();
        if !supported || !self.show_eval || self.is_thinking() || self.status().is_over() {
            self.game.cancel_eval();
            return;
        }
        self.game.request_eval();
    }

    /// 最近一帧棋盘网格矩形。
    #[must_use]
    pub fn board_rect(&self) -> Rect {
        self.board_rect
    }

    /// 交叉点对应的屏幕坐标（基于最近一帧的棋盘矩形）。
    #[must_use]
    pub fn square_center(&self, square: Square) -> Pos2 {
        crate::board::BoardGeometry::new_flipped(self.board_rect, self.board_flipped)
            .square_center(square)
    }

    /// 开始一步落子动画；减少动效时直接结束。
    pub(crate) fn start_move_animation(&mut self, from: Square, to: Square) {
        self.move_anim = (!self.reduce_motion).then(|| MoveAnim {
            from,
            to,
            started: Instant::now(),
        });
    }

    /// 当前落子动画进度（0.0–1.0）；无动画或已结束时返回 `None`。
    pub(crate) fn animation_progress(&self) -> Option<f32> {
        let anim = self.move_anim?;
        let progress = (anim.started.elapsed().as_millis() as f32 / 160.0).clamp(0.0, 1.0);
        (progress < 1.0).then_some(progress)
    }

    /// 当前被将军一方将/帅的坐标。
    pub(crate) fn check_square(&self) -> Option<Square> {
        let status = self.game.snapshot().status;
        if !matches!(status, Status::Check | Status::Checkmate { .. }) {
            return None;
        }
        let side = self.position().side_to_move();
        self.position()
            .board()
            .pieces()
            .find(|(_, piece)| piece.color == side && piece.kind == PieceKind::King)
            .map(|(square, _)| square)
    }

    /// 落子后按状态播放音效：终局 > 将军 > 吃子 > 普通落子。
    pub(crate) fn play_move_sound(&self, captured: bool) {
        let status = self.status();
        let cue = if status.is_over() {
            Cue::End
        } else if status == Status::Check {
            Cue::Check
        } else if captured {
            Cue::Capture
        } else {
            Cue::Move
        };
        self.sound.play(cue);
    }

    /// 试听音效，并按音频设备状态给出提示。
    pub(crate) fn play_sound_test(&mut self) {
        if !self.sound.enabled() {
            self.sound_test_note = Some("音效已关闭");
            self.message = Some("音效已关闭，先勾选「音效」再试听".to_string());
            return;
        }
        self.sound.play(Cue::End);
        let (note, message) = match self.sound.available() {
            Some(true) => ("已播放", "已播放测试音效"),
            Some(false) => ("无音频设备", "未检测到可用音频设备，已静音运行"),
            None => ("设备初始化中", "已发送测试音效；若无声请检查系统输出设备"),
        };
        self.sound_test_note = Some(note);
        self.message = Some(message.to_string());
    }

    /// 统计双方已被吃掉的棋子字符。
    pub(crate) fn captured_pieces(&self) -> (Vec<char>, Vec<char>) {
        let mut counts: HashMap<(Color, char), i32> = HashMap::new();
        for (_, piece) in self.initial_position().board().pieces() {
            *counts.entry((piece.color, piece.symbol())).or_default() += 1;
        }
        for (_, piece) in self.position().board().pieces() {
            *counts.entry((piece.color, piece.symbol())).or_default() -= 1;
        }
        let mut red = Vec::new();
        let mut black = Vec::new();
        for ((color, symbol), count) in counts {
            for _ in 0..count.max(0) {
                match color {
                    Color::Red => red.push(symbol),
                    Color::Black => black.push(symbol),
                }
            }
        }
        red.sort_unstable();
        black.sort_unstable();
        (red, black)
    }

    /// 在当前棋盘几何下完成一次点击；命中棋盘时返回 `true`。
    pub fn click_at(&mut self, pos: Pos2) -> bool {
        let geometry =
            crate::board::BoardGeometry::new_flipped(self.board_rect, self.board_flipped);
        let Some(square) = geometry.hit_test(pos) else {
            return false;
        };
        self.click_square(square);
        true
    }

    /// 无头渲染入口：在给定上下文中绘制一帧。
    pub fn ui(&mut self, ctx: &egui::Context) {
        self.poll_ai(ctx);
        self.poll_lan(ctx);
        self.poll_review(ctx);
        self.poll_low_time();
        crate::shell::process_keys(self, ctx);
        ctx.root_ui(|ui| crate::shell::draw(self, ui));
        if self.animation_progress().is_some() {
            ctx.request_repaint_after(Duration::from_millis(16));
        }
    }

    /// 轮询 AI 结果并续帧；思考中每 50ms 请求一次重绘。
    pub(crate) fn poll_ai(&mut self, ctx: &egui::Context) {
        if self.mode == Mode::Lan {
            return;
        }
        let thinking = self.is_thinking();
        // 事件轮询前记录局面，用于判断 AI 这步是否吃子。
        let mut before = self.position();
        for event in self.game.poll() {
            match event {
                PlayEvent::MoveApplied { mv, .. } => {
                    let captured = before.board().get(mv.to).is_some();
                    self.last_move = Some(mv);
                    self.start_move_animation(mv.from, mv.to);
                    self.autosave();
                    self.clear_selection();
                    self.message = match self.status() {
                        Status::Ongoing => None,
                        Status::Check => Some("将军！".to_string()),
                        status => Some(format!("对局结束：{}", status_text(status))),
                    };
                    self.play_move_sound(captured);
                    before = self.position();
                }
                PlayEvent::Error(reason) => {
                    self.message = Some(reason);
                }
                PlayEvent::Message(text) => {
                    self.message = Some(text);
                }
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
                PlayEvent::Thinking(_) => {}
                PlayEvent::Finished { .. } => {
                    // 终局后按需分析一次，供棋谱列表展示失误标记。
                    self.review = self.game.review_marks();
                    self.review_curve.clear();
                    self.clear_recovery();
                }
                _ => {}
            }
        }
        // 引擎进程可能在空闲时被外部结束；每帧读取工作线程的健康状态，
        // 让「已连接」标签与真实进程一致，并提示用户重连。
        if self.mode == Mode::Ai && self.engine_ready && self.game.engine_alive() == Some(false) {
            self.engine_ready = false;
            self.engine_status = "未连接：引擎进程已退出（可点击「重连引擎」）".to_string();
            self.message = Some("专业引擎已退出；请点击「重连引擎」继续对局".to_string());
        }
        // 空闲时也定期续帧，保证外部结束引擎后约一秒内更新连接状态。
        if self.mode == Mode::Ai && self.engine_ready {
            ctx.request_repaint_after(Duration::from_millis(1_000));
        }
        if thinking || self.is_thinking() || self.hint_pending() {
            ctx.request_repaint_after(Duration::from_millis(50));
        }
        self.sync_eval();
        if self.eval_pending() {
            ctx.request_repaint_after(Duration::from_millis(50));
        }
        if self.clock().is_some_and(|clock| clock.active.is_some()) && !self.status().is_over() {
            ctx.request_repaint_after(Duration::from_millis(200));
        }
    }

    /// 轮询联机事件，并在连接相关状态下请求续帧。
    pub(crate) fn poll_lan(&mut self, ctx: &egui::Context) {
        if self.mode != Mode::Lan {
            return;
        }
        // 与本地/人机一致：联机走子也要有动画、音效与自动保存。
        let mut before = self.position();
        for event in self.game.poll() {
            if let PlayEvent::MoveApplied { mv, .. } = &event {
                let mv = *mv;
                let captured = before.board().get(mv.to).is_some();
                self.apply_play_event(event);
                self.start_move_animation(mv.from, mv.to);
                self.play_move_sound(captured);
                self.autosave();
                before = self.position();
            } else {
                self.apply_play_event(event);
            }
        }
        if matches!(
            self.game.snapshot().peer,
            PeerStatus::Matching
                | PeerStatus::Waiting
                | PeerStatus::Reconnecting
                | PeerStatus::Connected
        ) {
            ctx.request_repaint_after(Duration::from_millis(50));
        }
    }

    /// 把统一事件映射为界面状态与提示。
    fn apply_play_event(&mut self, event: PlayEvent) {
        match event {
            PlayEvent::PeerState {
                status,
                role,
                my_color,
            } => match status {
                PeerStatus::Matching => {
                    self.lan_status = "正在匹配…".to_string();
                }
                PeerStatus::Waiting => {
                    self.lan_status = match role {
                        Some(OnlineRole::Host) => "等待对手连接…".to_string(),
                        Some(OnlineRole::Client) => "正在与房主握手…".to_string(),
                        None => "等待匹配…".to_string(),
                    };
                    self.message = Some(match role {
                        Some(OnlineRole::Host) => "已匹配为房主（红方），等待对手连接…".to_string(),
                        Some(OnlineRole::Client) => {
                            "已匹配为客户端（黑方），正在连接房主…".to_string()
                        }
                        None => "匹配成功，正在建立连接…".to_string(),
                    });
                    self.last_move = None;
                    self.clear_selection();
                }
                PeerStatus::Connected => {
                    self.lan_backup = None;
                    self.clear_recovery();
                    let color = my_color.map(color_name).unwrap_or("未知");
                    self.lan_status = format!("对局开始，你执{color}");
                    self.message = Some(format!(
                        "对局开始：{}，你执{}",
                        role.map(|role| role.name()).unwrap_or("玩家"),
                        color
                    ));
                    self.last_move = None;
                    self.clear_selection();
                }
                PeerStatus::Reconnecting => {
                    self.lan_status = "正在重连…".to_string();
                    self.message = Some("连接中断，正在尝试重连…".to_string());
                    self.clear_selection();
                }
                PeerStatus::Disconnected(reason) => {
                    if let Some(backup) = self.lan_backup.take() {
                        let restored = mode_of_play(&backup);
                        self.game = backup;
                        self.mode = restored;
                        self.new_mode = if restored == Mode::Ai {
                            Mode::Ai
                        } else {
                            Mode::Local
                        };
                        self.lan_status = "加入房间失败".to_string();
                        self.message = Some(format!("加入房间失败：{reason}"));
                        self.last_move = None;
                        self.clear_selection();
                        return;
                    }
                    self.lan_status = "已断开".to_string();
                    self.message = Some(format!("连接已断开：{reason}"));
                    self.clear_selection();
                }
                PeerStatus::Idle => {}
            },
            PlayEvent::MatchFailed(reason) => {
                if self.lan_backup.is_some() {
                    self.lan_status = "加入房间失败".to_string();
                    self.message = Some(format!("加入房间失败：{reason}"));
                } else {
                    self.lan_status = format!("匹配失败（{reason}）");
                    self.message = Some(format!("快速匹配失败：{reason}"));
                }
            }
            PlayEvent::MoveApplied { mv, .. } => {
                self.last_move = Some(mv);
                self.clear_selection();
                self.message = online_status_message(self.status());
            }
            PlayEvent::MoveRejected { mv, reason } => {
                let text = mv.map_or_else(|| "走子".to_string(), |mv| format!("走子 {mv}"));
                self.message = Some(format!("{text} 被拒绝：{reason}"));
            }
            PlayEvent::Error(message) => {
                self.lan_status = format!("网络错误（{message}）");
                self.message = Some(format!("网络错误：{message}"));
            }
            PlayEvent::RequestReceived { kind } => {
                self.message = Some(format!("对手请求{}，请在联机面板确认", kind.name()));
                self.clear_selection();
            }
            PlayEvent::UndoApplied { .. } => {
                self.last_move = None;
                self.clear_selection();
                self.message = Some("已悔棋".to_string());
            }
            PlayEvent::Restarted { .. } => {
                self.last_move = None;
                self.clear_selection();
                self.message = Some("已重新开始".to_string());
            }
            PlayEvent::Message(text) => self.message = Some(text),
            PlayEvent::DrawOffered { by } => {
                self.message = Some(format!("{}提议和棋，等待对方决定", color_name(by)));
            }
            PlayEvent::Thinking(_)
            | PlayEvent::Finished { .. }
            | PlayEvent::Hint { .. }
            | PlayEvent::Solved => {}
        }
    }
}

impl eframe::App for XiangqiApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.poll_ai(&ctx);
        self.poll_lan(&ctx);
        self.poll_review(&ctx);
        self.poll_low_time();
        crate::shell::process_keys(self, &ctx);
        crate::shell::draw(self, ui);
        // 真实窗口路径也要为落子动画续帧，否则只有测试入口会驱动动画。
        if self.animation_progress().is_some() {
            ctx.request_repaint_after(Duration::from_millis(16));
        }
        self.persist_window_best_effort(&ctx);
    }
}

/// 默认进度文件：覆盖目录下的 `puzzles_progress.json`，否则系统配置目录下的
/// `xq-gui/puzzles_progress.json`。
pub(crate) fn default_progress_path() -> Option<PathBuf> {
    if let Some(path) = prefs::override_file("puzzles_progress.json") {
        return Some(path);
    }
    let base = directories::BaseDirs::new()?;
    Some(
        base.config_dir()
            .join("xq-gui")
            .join("puzzles_progress.json"),
    )
}

/// 默认自动恢复点：覆盖目录下的 `recovery.json`，否则系统配置目录下的
/// `xq-gui/recovery.json`。
pub(crate) fn default_recovery_path() -> Option<PathBuf> {
    if let Some(path) = prefs::override_file("recovery.json") {
        return Some(path);
    }
    let base = directories::BaseDirs::new()?;
    Some(base.config_dir().join("xq-gui").join("recovery.json"))
}

/// 默认最近对局目录：覆盖目录下的 `games`，否则系统配置目录下的 `xq-gui/games`。
pub(crate) fn default_recent_dir() -> Option<PathBuf> {
    if let Some(path) = prefs::override_file("games") {
        return Some(path);
    }
    let base = directories::BaseDirs::new()?;
    Some(base.config_dir().join("xq-gui").join("games"))
}

/// 默认棋谱存档文件：覆盖目录下的 `record.json`，否则系统配置目录下的
/// `xq-gui/record.json`。
pub(crate) fn default_record_path() -> Option<PathBuf> {
    if let Some(path) = prefs::override_file("record.json") {
        return Some(path);
    }
    let base = directories::BaseDirs::new()?;
    Some(base.config_dir().join("xq-gui").join("record.json"))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use xq_core::{Color, Position};
    use xq_play::{OnlineRole, StrengthLevel};

    use super::*;
    use crate::test_support::{
        AiFixture, TempDir, ai_fixture, app, app_with_mode, dead_engine_app, first_legal,
        online_app, poll_once, puzzle_app, render, render_panel_text,
    };

    #[test]
    fn custom_time_control_roundtrips_and_converts() {
        let choice = TimeControlChoice::Custom {
            minutes: 15,
            increment: 10,
        };
        let control = choice.control().expect("自定义应有时间制");
        assert_eq!(control.initial_ms, 15 * 60_000);
        assert_eq!(control.increment_ms, 10_000);
        assert_eq!(choice.key(), "custom:15:10");
        assert_eq!(TimeControlChoice::parse("custom:15:10"), Some(choice));
        for invalid in ["custom:0:10", "custom:15:61", "custom:x:10", "custom:15"] {
            assert_eq!(
                TimeControlChoice::parse(invalid),
                None,
                "{invalid} 应被拒绝"
            );
        }
    }

    #[test]
    fn headless_render_produces_shapes_at_all_sizes() {
        let mut app = app();
        for (width, height) in [(1200.0, 800.0), (640.0, 480.0), (320.0, 240.0)] {
            let output = render(&mut app, width, height);
            assert!(!output.shapes.is_empty(), "{width}×{height} 应产生绘制图元");
        }
    }

    #[test]
    fn view_prefs_restore_flip_for_local_but_not_ai() {
        let temp = TempDir::new();
        let path = temp.path().join("view");
        prefs::save_view(
            &path,
            prefs::ViewPrefs {
                show_eval: true,
                reduce_motion: false,
                show_coords: true,
                flipped: true,
            },
        )
        .expect("写入视图偏好");

        let mut local = app();
        local.view_path = Some(path.clone());
        local.load_view_best_effort();
        assert!(local.board_flipped, "本地模式应恢复上次翻转视角");

        let mut ai = app_with_mode(Mode::Ai);
        ai.view_path = Some(path);
        ai.load_view_best_effort();
        assert!(!ai.board_flipped, "人机模式应保持人类执方定向");
    }

    #[test]
    fn window_geometry_is_extracted_from_viewport_info() {
        let info = egui::ViewportInfo {
            inner_rect: Some(Rect::from_min_size(
                egui::pos2(10.0, 20.0),
                egui::vec2(1280.0, 800.0),
            )),
            maximized: Some(false),
            ..Default::default()
        };
        assert_eq!(
            window_prefs_from_info(&info),
            Some(prefs::WindowPrefs {
                width: 1280,
                height: 800,
                maximized: false,
            })
        );

        let minimized = egui::ViewportInfo {
            minimized: Some(true),
            ..info.clone()
        };
        assert_eq!(
            window_prefs_from_info(&minimized),
            None,
            "最小化时不得记录异常尺寸"
        );
        assert_eq!(
            window_prefs_from_info(&egui::ViewportInfo::default()),
            None,
            "尺寸未知时不写入"
        );
    }

    #[test]
    fn window_geometry_is_saved_from_viewport_info() {
        let temp = TempDir::new();
        let path = temp.path().join("window");
        let mut app = app();
        app.window_path = Some(path.clone());

        let info = egui::ViewportInfo {
            inner_rect: Some(Rect::from_min_size(
                egui::pos2(10.0, 20.0),
                egui::vec2(1280.0, 800.0),
            )),
            maximized: Some(false),
            ..Default::default()
        };
        let mut input = egui::RawInput::default();
        input.viewports.insert(egui::ViewportId::ROOT, info);
        let ctx = egui::Context::default();
        let mut output = ctx.run_pass(input, |ctx| app.persist_window_best_effort(ctx));
        output.textures_delta.clear();

        assert_eq!(
            prefs::load_window(&path),
            Some(prefs::WindowPrefs {
                width: 1280,
                height: 800,
                maximized: false,
            })
        );

        // 节流窗口内的再次变化不立即写盘，等待预约的重绘帧统一落盘。
        let mut input = egui::RawInput::default();
        input.viewports.insert(
            egui::ViewportId::ROOT,
            egui::ViewportInfo {
                inner_rect: Some(Rect::from_min_size(
                    egui::pos2(10.0, 20.0),
                    egui::vec2(1400.0, 900.0),
                )),
                maximized: Some(false),
                ..Default::default()
            },
        );
        let mut output = ctx.run_pass(input, |ctx| app.persist_window_best_effort(ctx));
        output.textures_delta.clear();
        assert_eq!(
            prefs::load_window(&path),
            Some(prefs::WindowPrefs {
                width: 1280,
                height: 800,
                maximized: false,
            }),
            "节流窗口内不得反复写盘"
        );
    }

    #[test]
    fn sound_test_reports_unavailable_device() {
        let mut app = app();
        app.sound.set_enabled(true);
        app.play_sound_test();
        let message = app.message.as_deref().unwrap_or("");
        assert!(
            message.contains("未检测到可用音频设备"),
            "实际提示：{message}"
        );
        assert_eq!(app.sound_test_note, Some("无音频设备"));
    }

    #[test]
    fn sound_test_requires_enabled_sound() {
        let mut app = app();
        app.sound.set_enabled(false);
        app.play_sound_test();
        let message = app.message.as_deref().unwrap_or("");
        assert!(message.contains("音效已关闭"), "实际提示：{message}");
        assert_eq!(app.sound_test_note, Some("音效已关闭"));
    }

    #[test]
    fn preset_theme_does_not_write_preferences() {
        let temp = TempDir::new();
        let path = temp.path().join("theme");
        fs::write(&path, "ink").expect("写入初始主题");
        let mut app = app();
        app.theme_path = Some(path.clone());

        app.preset_theme(ThemeKind::Contrast);

        assert_eq!(app.theme_kind, ThemeKind::Contrast);
        assert_eq!(
            fs::read_to_string(&path).expect("读取主题"),
            "ink",
            "命令行主题预览不得改写用户偏好"
        );
    }

    #[test]
    fn puzzle_and_lan_modes_render_placeholder_without_panicking() {
        for mode in [Mode::Puzzle, Mode::Lan, Mode::Ai] {
            let mut app = app_with_mode(mode);
            let output = render(&mut app, 800.0, 600.0);
            assert!(
                !output.shapes.is_empty(),
                "{} 模式应产生占位图元",
                mode.name()
            );
        }
    }

    #[test]
    fn headless_render_ai_and_record_panels_at_sizes() {
        let AiFixture { mut app, .. } = ai_fixture(Color::Black);
        app.show_record_window = true;
        app.record_text = app.export_text();

        for (width, height) in [(640.0, 480.0), (1200.0, 800.0)] {
            let output = render(&mut app, width, height);
            assert!(
                !output.shapes.is_empty(),
                "{width}×{height} 的 AI 与棋谱面板应产生图元"
            );
        }
    }

    #[test]
    fn headless_render_puzzle_panel_at_sizes() {
        let temp = TempDir::new();
        let mut app = puzzle_app(&temp);
        for (width, height) in [(640.0, 480.0), (1200.0, 800.0)] {
            let output = render(&mut app, width, height);
            assert!(
                !output.shapes.is_empty(),
                "{width}×{height} 的残局面板应产生图元"
            );
        }
    }

    #[test]
    fn default_strength_is_l5_and_injected_strength_is_mirrored() {
        let app = app();
        assert_eq!(app.new_strength, StrengthLevel::L5);

        let AiFixture { app, .. } = ai_fixture(Color::Black);
        assert_eq!(app.new_strength, StrengthLevel::L3);
    }

    #[test]
    fn corrupt_progress_file_loads_empty_instead_of_panicking() {
        let temp = TempDir::new();
        let path = temp.path().join("corrupt.json");
        fs::write(&path, "{not json").expect("写入损坏文件");

        let mut app = XiangqiApp::new_puzzle(Some(temp.progress_path()));
        app.set_progress_path(Some(path));

        let id = app.puzzle_id().expect("应按空进度选中题目");
        let progress = app.puzzle_progress().expect("残局进度");
        assert!(!progress.is_solved(&id), "损坏的进度文件应按空进度处理");
    }

    #[test]
    fn four_modes_render_at_min_and_normal_sizes() {
        let temp = TempDir::new();
        let mut local = app();
        let mut ai = XiangqiApp::new_ai(
            Position::startpos(),
            Color::Black,
            StrengthLevel::L3,
            None,
            None,
        );
        let mut puzzle = puzzle_app(&temp);
        let (mut lan, _events, _outbox) = online_app(OnlineRole::Host, Color::Red);

        for (width, height) in [(640.0, 480.0), (1200.0, 800.0)] {
            for app in [&mut local, &mut ai, &mut puzzle, &mut lan] {
                let output = render(app, width, height);
                assert!(
                    !output.shapes.is_empty(),
                    "{} 模式在 {width}×{height} 应产生图元",
                    app.mode().name()
                );
            }
        }
    }

    #[test]
    fn join_failure_restores_previous_game() {
        let mut app = app_with_mode(Mode::Lan);
        let mv = first_legal(app.position());
        app.play_move(mv.from, mv.to);
        assert_eq!(app.game.snapshot().cursor, 1);

        app.lan_peer_addr = "127.0.0.1:1".to_string();
        app.join_lan_room();
        assert!(app.lan_backup.is_some(), "加入房间前应保存旧对局");

        app.apply_play_event(PlayEvent::MatchFailed("连接被拒绝".to_string()));
        app.apply_play_event(PlayEvent::PeerState {
            status: PeerStatus::Disconnected("连接被拒绝".to_string()),
            role: Some(OnlineRole::Client),
            my_color: Some(Color::Black),
        });

        assert_eq!(app.game.snapshot().cursor, 1, "应恢复加入前的对局");
        assert_eq!(app.mode, Mode::Local, "应恢复旧对局的原模式");
        assert!(
            app.message()
                .is_some_and(|text| text.contains("加入房间失败")),
            "应提示加入房间失败：{:?}",
            app.message()
        );
        assert!(app.lan_backup.is_none(), "回滚后应清空备份");
    }

    #[test]
    fn join_failure_restores_ai_mode_and_game() {
        let AiFixture {
            mut app,
            permit: _permit,
            ..
        } = ai_fixture(Color::Black);
        let before = app.position().to_fen();

        app.lan_peer_addr = "127.0.0.1:1".to_string();
        app.join_lan_room();
        assert_eq!(app.mode(), Mode::Lan);

        let deadline = Instant::now() + Duration::from_secs(20);
        while app.mode() == Mode::Lan {
            app.poll_lan(&egui::Context::default());
            assert!(
                Instant::now() < deadline,
                "加入失败后应恢复旧人机对局：{}",
                app.lan_status
            );
            std::thread::sleep(Duration::from_millis(5));
        }

        assert_eq!(app.mode(), Mode::Ai, "旧人机对局应恢复到人机模式");
        assert_eq!(app.position().to_fen(), before);
        assert!(
            app.message()
                .is_some_and(|text| text.contains("加入房间失败")),
            "应提示加入房间失败：{:?}",
            app.message()
        );
    }

    #[test]
    fn online_move_plays_animation_and_autosaves() {
        let temp = TempDir::new();
        let (mut app, events, _outbox) = online_app(OnlineRole::Client, Color::Black);
        let recovery = temp.path().join("recovery.json");
        app.recovery_path = Some(recovery.clone());

        events
            .send(xq_play::OnlineEvent::MoveAccepted {
                mv: "a3a4".to_string(),
                fen: String::new(),
            })
            .expect("注入对手着法");
        app.poll_lan(&egui::Context::default());

        assert_eq!(
            app.last_move.map(|mv| mv.to_string()),
            Some("a3a4".to_string())
        );
        assert!(app.animation_progress().is_some(), "联机走子应触发落子动画");
        assert!(recovery.exists(), "联机走子应写入自动恢复点");
    }

    #[test]
    fn ai_game_puts_human_side_at_bottom() {
        let AiFixture { app, .. } = ai_fixture(Color::Black);
        assert!(!app.board_flipped, "人类执红时红方在下");

        let fake = crate::test_support::fake_worker(StrengthLevel::L3);
        let play = Play::new_with_worker(Position::startpos(), Color::Red, None, fake.worker)
            .expect("创建人机对局");
        let app = XiangqiApp::from_play(play, Mode::Ai);
        assert!(app.board_flipped, "人类执黑时应翻转棋盘，让黑方在下");
        let _permit = fake.permit;
    }

    #[test]
    fn repeated_disconnect_after_rollback_does_not_restore_again() {
        let mut app = app_with_mode(Mode::Lan);
        let mv = first_legal(app.position());
        app.play_move(mv.from, mv.to);
        let restored_moves = app.game.snapshot().moves.clone();

        app.lan_peer_addr = "127.0.0.1:1".to_string();
        app.join_lan_room();
        app.apply_play_event(PlayEvent::PeerState {
            status: PeerStatus::Disconnected("连接被拒绝".to_string()),
            role: Some(OnlineRole::Client),
            my_color: Some(Color::Black),
        });
        assert_eq!(app.game.snapshot().cursor, 1, "首次断开应回滚旧对局");
        assert!(app.lan_backup.is_none(), "回滚后备份应已清空");

        app.apply_play_event(PlayEvent::PeerState {
            status: PeerStatus::Disconnected("再次断开".to_string()),
            role: Some(OnlineRole::Client),
            my_color: Some(Color::Black),
        });

        assert_eq!(
            app.game.snapshot().cursor,
            1,
            "备份已空，不得再次恢复或清空棋谱"
        );
        assert_eq!(app.game.snapshot().moves, restored_moves);
        assert!(
            app.message()
                .is_some_and(|text| text.contains("连接已断开")),
            "应显示普通断线提示：{:?}",
            app.message()
        );
    }

    #[test]
    fn join_success_clears_backup() {
        let mut app = app_with_mode(Mode::Lan);
        app.lan_peer_addr = "127.0.0.1:1".to_string();
        app.join_lan_room();
        assert!(app.lan_backup.is_some(), "加入房间前应保存旧对局");

        app.apply_play_event(PlayEvent::PeerState {
            status: PeerStatus::Connected,
            role: Some(OnlineRole::Client),
            my_color: Some(Color::Black),
        });

        assert!(app.lan_backup.is_none(), "加入成功后应丢弃旧对局备份");
    }

    #[test]
    fn externally_killed_engine_updates_connection_label() {
        let mut app = dead_engine_app();
        poll_once(&mut app);
        assert!(!app.engine_ready, "引擎进程已退出后应显示未连接");
        assert!(
            app.engine_status.contains("引擎进程已退出"),
            "连接说明应指出进程已退出：{}",
            app.engine_status
        );
        assert!(
            app.message().is_some_and(|text| text.contains("重连引擎")),
            "应提示用户重连：{:?}",
            app.message()
        );
        let text = render_panel_text(&mut app, 320.0, 700.0);
        assert!(text.contains("未连接"), "面板应显示未连接：{text}");
        assert!(text.contains("重连引擎"), "面板应保留重连入口：{text}");
    }
}
