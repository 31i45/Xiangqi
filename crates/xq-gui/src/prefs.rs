//! 界面偏好：棋力档位的纯文本持久化。
//!
//! 偏好文件只保存 `lN` 一行；文件缺失或内容无效时由调用方回退默认档位。

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use xq_core::Color;
use xq_play::{EngineProfile, LadderConfig, SearchLimits, StrengthLevel};

use crate::app::{Mode, TimeControlChoice};
use crate::theme::ThemeKind;

/// 默认棋力档位：L5 中级。
pub(crate) const DEFAULT_STRENGTH: StrengthLevel = StrengthLevel::L5;

/// 配置目录覆盖环境变量；设置后所有界面偏好、进度与恢复点写入该目录。
pub(crate) const CONFIG_DIR_ENV: &str = "XQ_GUI_CONFIG_DIR";

/// 配置根目录覆盖值；未设置或为空时返回 `None`。
pub(crate) fn config_override() -> Option<PathBuf> {
    std::env::var_os(CONFIG_DIR_ENV)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

/// 把覆盖根目录与文件名组合成路径；无覆盖时返回 `None`。
fn override_file_from(root: Option<PathBuf>, name: &str) -> Option<PathBuf> {
    root.map(|root| root.join(name))
}

/// 覆盖目录下的文件路径；未设置环境变量时返回 `None`。
pub(crate) fn override_file(name: &str) -> Option<PathBuf> {
    override_file_from(config_override(), name)
}

/// 默认偏好文件：覆盖目录下的 `preferences`，否则系统配置目录下的
/// `xq-gui/preferences`。
pub(crate) fn default_strength_path() -> Option<PathBuf> {
    if let Some(path) = override_file("preferences") {
        return Some(path);
    }
    let dirs = directories::ProjectDirs::from("", "", "xq-gui")?;
    Some(dirs.config_dir().join("preferences"))
}

/// 读取棋力档位；文件缺失或内容无效时返回 `None`。
pub(crate) fn load_strength(path: &Path) -> Option<StrengthLevel> {
    let text = fs::read_to_string(path).ok()?;
    StrengthLevel::from_str(text.trim()).ok()
}

/// 保存棋力档位为 `lN` 纯文本，必要时创建父目录。
pub(crate) fn save_strength(path: &Path, level: StrengthLevel) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, format!("l{}\n", level.index()))
}

/// 外部强引擎的搜索上限偏好。
///
/// 三项齐全且范围合法才视为有效；否则调用方应回退档位默认上限。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct EnginePrefs {
    /// 最大搜索深度（层）。
    pub depth: u32,
    /// 最长搜索时间（毫秒）。
    pub time_ms: u64,
    /// 外部引擎搜索线程数。
    pub threads: u8,
}

impl EnginePrefs {
    /// 按档位默认上限构造，线程数为 1。
    pub(crate) fn for_level(level: StrengthLevel) -> Self {
        let limits = level.limits();
        Self {
            depth: limits.depth,
            time_ms: limits.time_ms,
            threads: 1,
        }
    }

    /// 转换为搜索限制。
    pub(crate) fn limits(self) -> SearchLimits {
        SearchLimits::new(self.depth, self.time_ms)
    }
}

/// 默认引擎上限偏好文件：与 `preferences` 同目录的 `engine`。
pub(crate) fn default_engine_path() -> Option<PathBuf> {
    default_strength_path().map(|path| path.with_file_name("engine"))
}

/// 默认主题偏好文件：与 `preferences` 同目录的 `theme`。
pub(crate) fn default_theme_path() -> Option<PathBuf> {
    default_strength_path().map(|path| path.with_file_name("theme"))
}

/// 读取主题偏好；文件缺失或内容无法识别时返回 `None`。
pub(crate) fn load_theme(path: &Path) -> Option<ThemeKind> {
    let text = fs::read_to_string(path).ok()?;
    ThemeKind::from_key(text.trim())
}

/// 保存主题偏好为稳定的小写键名，必要时创建父目录。
pub(crate) fn save_theme(path: &Path, kind: ThemeKind) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, format!("{}\n", kind.key()))
}

/// 默认音效偏好文件：与 `preferences` 同目录的 `sound`。
pub(crate) fn default_sound_path() -> Option<PathBuf> {
    default_strength_path().map(|path| path.with_file_name("sound"))
}

/// 可持久化的音效设置。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SoundPrefs {
    /// 是否开启音效。
    pub enabled: bool,
    /// 音量百分比（0–100）。
    pub volume: u8,
}

impl Default for SoundPrefs {
    fn default() -> Self {
        Self {
            enabled: true,
            volume: 100,
        }
    }
}

/// 读取音效设置；文件缺失或缺少可用开关时返回 `None`（调用方默认开启）。
///
/// 兼容旧版只有 `on`/`off` 一行的文件，此时音量按 100%。
pub(crate) fn load_sound_prefs(path: &Path) -> Option<SoundPrefs> {
    let text = fs::read_to_string(path).ok()?;
    let text = text.trim();
    match text {
        "on" => {
            return Some(SoundPrefs {
                enabled: true,
                volume: 100,
            });
        }
        "off" => {
            return Some(SoundPrefs {
                enabled: false,
                volume: 100,
            });
        }
        _ => {}
    }
    let mut enabled = None;
    let mut volume = 100;
    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim();
        match key.trim() {
            "enabled" => {
                enabled = match value {
                    "on" => Some(true),
                    "off" => Some(false),
                    _ => None,
                };
            }
            "volume" => {
                volume = value.parse::<u8>().map_or(100, |value| value.min(100));
            }
            _ => {}
        }
    }
    Some(SoundPrefs {
        enabled: enabled?,
        volume,
    })
}

/// 保存音效设置为两行 `key=value`，必要时创建父目录。
pub(crate) fn save_sound_prefs(path: &Path, prefs: SoundPrefs) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(
        path,
        format!(
            "enabled={}\nvolume={}\n",
            if prefs.enabled { "on" } else { "off" },
            prefs.volume.min(100)
        ),
    )
}

/// 默认上次对局设置文件：与 `preferences` 同目录的 `last_game`。
pub(crate) fn default_last_game_path() -> Option<PathBuf> {
    default_strength_path().map(|path| path.with_file_name("last_game"))
}

/// 上次开始新对局时使用的设置。
///
/// 只记住本地与人机两种模式；残局和联机不会在下次启动时自动进入。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LastGame {
    /// 上次启动模式。
    pub mode: Mode,
    /// AI 执方。
    pub ai_color: Color,
    /// 棋力档位。
    pub strength: StrengthLevel,
    /// 时间制。
    pub time_control: TimeControlChoice,
}

/// 模式文本键；残局与联机不写入偏好，按本地保存。
fn mode_key(mode: Mode) -> &'static str {
    match mode {
        Mode::Ai => "ai",
        Mode::Local | Mode::Puzzle | Mode::Lan => "local",
    }
}

/// 由文本键解析可恢复的模式；残局与联机返回 `None`。
fn mode_from_key(text: &str) -> Option<Mode> {
    match text {
        "local" => Some(Mode::Local),
        "ai" => Some(Mode::Ai),
        _ => None,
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

/// 读取上次对局设置；文件缺失或缺少可恢复模式时返回 `None`。
///
/// 其余字段按行宽松解析：某一行损坏或缺失只会回退该字段的默认值，
/// 不影响其它仍然有效的设置。
pub(crate) fn load_last_game(path: &Path) -> Option<LastGame> {
    let text = fs::read_to_string(path).ok()?;
    let mut mode = None;
    let mut ai_color = Color::Black;
    let mut strength = DEFAULT_STRENGTH;
    let mut time_control = TimeControlChoice::Off;
    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim();
        match key.trim() {
            "mode" => mode = mode_from_key(value),
            "ai_color" => {
                if let Some(color) = color_from_key(value) {
                    ai_color = color;
                }
            }
            "strength" => {
                if let Ok(level) = value.parse() {
                    strength = level;
                }
            }
            "time_control" => {
                if let Some(choice) = TimeControlChoice::parse(value) {
                    time_control = choice;
                }
            }
            _ => {}
        }
    }
    Some(LastGame {
        mode: mode?,
        ai_color,
        strength,
        time_control,
    })
}

/// 保存上次对局设置为四行 `key=value`，必要时创建父目录。
pub(crate) fn save_last_game(path: &Path, saved: LastGame) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(
        path,
        format!(
            "mode={}\nai_color={}\nstrength=l{}\ntime_control={}\n",
            mode_key(saved.mode),
            color_key(saved.ai_color),
            saved.strength.index(),
            saved.time_control.key()
        ),
    )
}

/// 默认窗口几何偏好文件：与 `preferences` 同目录的 `window`。
pub(crate) fn default_window_path() -> Option<PathBuf> {
    default_strength_path().map(|path| path.with_file_name("window"))
}

/// 可持久化的窗口几何（逻辑点）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct WindowPrefs {
    /// 内容区宽度。
    pub width: u32,
    /// 内容区高度。
    pub height: u32,
    /// 上次是否最大化。
    pub maximized: bool,
}

/// 读取窗口几何；缺失、缺字段或尺寸越界时返回 `None`。
///
/// `maximized` 缺失时按非最大化处理，避免旧文件把窗口强制最大化。
pub(crate) fn load_window(path: &Path) -> Option<WindowPrefs> {
    let text = fs::read_to_string(path).ok()?;
    let mut width = None;
    let mut height = None;
    let mut maximized = false;
    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim();
        match key.trim() {
            "width" => width = value.parse::<u32>().ok(),
            "height" => height = value.parse::<u32>().ok(),
            "maximized" => maximized = value == "on",
            _ => {}
        }
    }
    let width = width?;
    let height = height?;
    // 小于最小窗口会破坏布局；异常过大的尺寸同样视为无效。
    if !(640..=20_000).contains(&width) || !(480..=20_000).contains(&height) {
        return None;
    }
    Some(WindowPrefs {
        width,
        height,
        maximized,
    })
}

/// 保存窗口几何为三行 `key=value`，必要时创建父目录。
pub(crate) fn save_window(path: &Path, window: WindowPrefs) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(
        path,
        format!(
            "width={}\nheight={}\nmaximized={}\n",
            window.width,
            window.height,
            if window.maximized { "on" } else { "off" }
        ),
    )
}

/// 默认首启引导标记文件：与 `preferences` 同目录的 `welcome`。
pub(crate) fn default_welcome_path() -> Option<PathBuf> {
    default_strength_path().map(|path| path.with_file_name("welcome"))
}

/// 默认界面视图偏好文件：与 `preferences` 同目录的 `view`。
pub(crate) fn default_view_path() -> Option<PathBuf> {
    default_strength_path().map(|path| path.with_file_name("view"))
}

/// 可持久化的视图偏好。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ViewPrefs {
    /// 是否显示评估条与最佳着箭头。
    pub show_eval: bool,
    /// 是否减少动效（落子动画与将军脉冲）。
    pub reduce_motion: bool,
    /// 是否绘制棋盘坐标。
    pub show_coords: bool,
    /// 是否翻转棋盘（黑方在下）。
    pub flipped: bool,
}

impl Default for ViewPrefs {
    fn default() -> Self {
        Self {
            show_eval: true,
            reduce_motion: false,
            show_coords: true,
            flipped: false,
        }
    }
}

/// 读取视图偏好；必需字段都有效才返回，否则由调用方回退默认值。
pub(crate) fn load_view(path: &Path) -> Option<ViewPrefs> {
    let text = fs::read_to_string(path).ok()?;
    let mut show_eval = None;
    let mut reduce_motion = None;
    let mut show_coords = None;
    let mut flipped = None;
    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        match (key.trim(), value.trim()) {
            ("show_eval", "on") => show_eval = Some(true),
            ("show_eval", "off") => show_eval = Some(false),
            ("reduce_motion", "on") => reduce_motion = Some(true),
            ("reduce_motion", "off") => reduce_motion = Some(false),
            ("show_coords", "on") => show_coords = Some(true),
            ("show_coords", "off") => show_coords = Some(false),
            ("flipped", "on") => flipped = Some(true),
            ("flipped", "off") => flipped = Some(false),
            _ => {}
        }
    }
    Some(ViewPrefs {
        show_eval: show_eval?,
        reduce_motion: reduce_motion?,
        // 旧版偏好文件没有该键，保持显示坐标。
        show_coords: show_coords.unwrap_or(true),
        // 旧版偏好文件没有该键，保持红方在下。
        flipped: flipped.unwrap_or(false),
    })
}

/// 保存视图偏好为四行 `key=on/off`，必要时创建父目录。
pub(crate) fn save_view(path: &Path, prefs: ViewPrefs) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(
        path,
        format!(
            "show_eval={}\nreduce_motion={}\nshow_coords={}\nflipped={}\n",
            if prefs.show_eval { "on" } else { "off" },
            if prefs.reduce_motion { "on" } else { "off" },
            if prefs.show_coords { "on" } else { "off" },
            if prefs.flipped { "on" } else { "off" }
        ),
    )
}

/// 是否仍应显示首启引导：标记文件不存在即为首次启动。
pub(crate) fn welcome_pending() -> bool {
    default_welcome_path().is_none_or(|path| !path.exists())
}

/// 写入首启引导标记文件，表示用户已看完引导。
pub(crate) fn save_welcome(path: &Path) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, "seen\n")
}

/// 默认外部引擎路径偏好文件：与 `preferences` 同目录的 `engine_bin`。
pub(crate) fn default_engine_bin_path() -> Option<PathBuf> {
    default_strength_path().map(|path| path.with_file_name("engine_bin"))
}

/// 读取外部引擎可执行文件路径；空文件或读取失败返回 `None`。
pub(crate) fn load_engine_bin(path: &Path) -> Option<PathBuf> {
    let text = fs::read_to_string(path).ok()?;
    let text = text.trim();
    (!text.is_empty()).then(|| PathBuf::from(text))
}

/// 保存外部引擎路径；`None` 写入空文件表示清除配置。
pub(crate) fn save_engine_bin(path: &Path, bin: Option<&Path>) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    match bin {
        Some(bin) => fs::write(path, format!("{}\n", bin.display())),
        None => fs::write(path, "\n"),
    }
}

/// 读取引擎上限偏好；文件缺失、字段不全或越界时返回 `None`。
pub(crate) fn load_engine(path: &Path) -> Option<EnginePrefs> {
    let text = fs::read_to_string(path).ok()?;
    let mut depth = None;
    let mut time_ms = None;
    let mut threads = None;
    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim();
        match key.trim() {
            "depth" => depth = value.parse::<u32>().ok(),
            "time_ms" => time_ms = value.parse::<u64>().ok(),
            "threads" => threads = value.parse::<u8>().ok(),
            _ => {}
        }
    }
    let depth = depth?;
    let time_ms = time_ms?;
    let threads = threads?;
    if !(1..=128).contains(&depth)
        || !(50..=600_000).contains(&time_ms)
        || !(1..=64).contains(&threads)
    {
        return None;
    }
    Some(EnginePrefs {
        depth,
        time_ms,
        threads,
    })
}

/// 保存引擎上限偏好为三行 `key=value`，必要时创建父目录。
pub(crate) fn save_engine(path: &Path, prefs: EnginePrefs) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(
        path,
        format!(
            "depth={}\ntime_ms={}\nthreads={}\n",
            prefs.depth, prefs.time_ms, prefs.threads
        ),
    )
}

/// 按档位与可选自定义上限构造 [`LadderConfig`]。
///
/// 仅外部档位（L7/L8）且提供了自定义上限时才覆盖搜索限制与线程数。
pub(crate) fn ladder_config(
    level: StrengthLevel,
    engine: Option<EnginePrefs>,
    bin: Option<&Path>,
) -> LadderConfig {
    let mut ladder = LadderConfig::new(EngineProfile::for_level(level));
    ladder.pikafish.path = bin.map(Path::to_path_buf);
    if level.is_external()
        && let Some(engine) = engine
    {
        ladder.limits = Some(engine.limits());
        ladder.pikafish.threads = engine.threads;
    }
    ladder
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::TempDir;
    use crate::theme::ThemeKind;

    #[test]
    fn saves_and_loads_every_level() {
        let temp = TempDir::new();
        let path = temp.path().join("nested").join("preferences");
        for level in StrengthLevel::ALL {
            save_strength(&path, level).expect("应能写入偏好");
            assert_eq!(load_strength(&path), Some(level));
        }
    }

    #[test]
    fn missing_or_invalid_file_returns_none() {
        let temp = TempDir::new();
        let missing = temp.path().join("missing");
        assert_eq!(load_strength(&missing), None);

        let invalid = temp.path().join("invalid");
        fs::write(&invalid, "not-a-level").expect("写入非法内容");
        assert_eq!(load_strength(&invalid), None);
    }

    #[test]
    fn saves_and_loads_engine_prefs_roundtrip() {
        let temp = TempDir::new();
        let path = temp.path().join("nested").join("engine");
        let prefs = EnginePrefs {
            depth: 24,
            time_ms: 30_000,
            threads: 4,
        };
        save_engine(&path, prefs).expect("应能写入引擎偏好");
        assert_eq!(load_engine(&path), Some(prefs));
    }

    #[test]
    fn engine_prefs_missing_or_out_of_range_returns_none() {
        let temp = TempDir::new();
        assert_eq!(load_engine(&temp.path().join("missing")), None);

        let incomplete = temp.path().join("incomplete");
        fs::write(&incomplete, "depth=10\ntime_ms=3000\n").expect("写入缺字段");
        assert_eq!(load_engine(&incomplete), None);

        let out_of_range = temp.path().join("out_of_range");
        fs::write(&out_of_range, "depth=0\ntime_ms=3000\nthreads=2\n").expect("写入越界");
        assert_eq!(load_engine(&out_of_range), None);

        let corrupt = temp.path().join("corrupt");
        fs::write(&corrupt, "garbage").expect("写入损坏内容");
        assert_eq!(load_engine(&corrupt), None);
    }

    #[test]
    fn ladder_config_applies_custom_limits_only_to_external_levels() {
        let custom = EnginePrefs {
            depth: 10,
            time_ms: 3000,
            threads: 2,
        };

        let external = ladder_config(StrengthLevel::L8, Some(custom), None);
        assert_eq!(external.limits(), SearchLimits::new(10, 3000));
        assert_eq!(external.pikafish.threads, 2);

        let builtin = ladder_config(StrengthLevel::L5, Some(custom), None);
        assert_eq!(builtin.limits(), StrengthLevel::L5.limits());
        assert_eq!(builtin.pikafish.threads, 1);
    }

    #[test]
    fn all_levels_use_configured_engine_path() {
        let bin = Path::new("C:/tools/pikafish.exe");
        for level in StrengthLevel::ALL {
            let config = ladder_config(level, None, Some(bin));
            assert_eq!(config.pikafish.path.as_deref(), Some(bin), "{level:?}");
            assert_eq!(config.pikafish.skill, Some(level.skill()), "{level:?}");
        }
    }

    #[test]
    fn saves_and_loads_theme_roundtrip() {
        let temp = TempDir::new();
        let path = temp.path().join("nested").join("theme");
        for kind in ThemeKind::ALL {
            save_theme(&path, kind).expect("应能写入主题");
            assert_eq!(load_theme(&path), Some(kind));
        }
        fs::write(&path, "unknown").expect("写入未知主题");
        assert_eq!(load_theme(&path), None);
    }

    #[test]
    fn saves_and_loads_sound_roundtrip() {
        let temp = TempDir::new();
        let path = temp.path().join("nested").join("sound");
        for prefs in [
            SoundPrefs {
                enabled: true,
                volume: 100,
            },
            SoundPrefs {
                enabled: false,
                volume: 35,
            },
        ] {
            save_sound_prefs(&path, prefs).expect("应能写入音效设置");
            assert_eq!(load_sound_prefs(&path), Some(prefs));
        }

        // 旧版只有 on/off 一行：仍能读出开关，音量按默认 100%。
        fs::write(&path, "off\n").expect("写入旧版音效开关");
        assert_eq!(
            load_sound_prefs(&path),
            Some(SoundPrefs {
                enabled: false,
                volume: 100,
            })
        );

        // 非法音量回退默认，非法开关让调用方回退整体默认。
        fs::write(&path, "enabled=on\nvolume=200\n").expect("写入越界音量");
        assert_eq!(
            load_sound_prefs(&path),
            Some(SoundPrefs {
                enabled: true,
                volume: 100,
            }),
            "越界音量应钳制到 100"
        );
        fs::write(&path, "enabled=maybe\nvolume=50\n").expect("写入非法开关");
        assert_eq!(load_sound_prefs(&path), None);
        fs::write(&path, "garbage").expect("写入损坏内容");
        assert_eq!(load_sound_prefs(&path), None);
    }

    #[test]
    fn saves_and_loads_view_prefs_roundtrip() {
        let temp = TempDir::new();
        let path = temp.path().join("nested").join("view");
        let prefs = ViewPrefs {
            show_eval: false,
            reduce_motion: true,
            show_coords: false,
            flipped: true,
        };
        save_view(&path, prefs).expect("应能写入视图偏好");
        assert_eq!(load_view(&path), Some(prefs));

        // 旧版偏好没有 show_coords/flipped：读出旧设置，坐标默认显示、红方在下。
        fs::write(&path, "show_eval=on\nreduce_motion=off\n").expect("写入旧版偏好");
        assert_eq!(
            load_view(&path),
            Some(ViewPrefs {
                show_eval: true,
                reduce_motion: false,
                show_coords: true,
                flipped: false,
            }),
            "旧版偏好缺少新键时应采用默认值"
        );

        fs::write(&path, "show_eval=on\n").expect("写入缺字段");
        assert_eq!(load_view(&path), None, "字段不全时应回退默认值");
        fs::write(&path, "garbage").expect("写入损坏内容");
        assert_eq!(load_view(&path), None);
    }

    #[test]
    fn config_override_joins_names_under_root() {
        assert_eq!(override_file_from(None, "theme"), None);
        let root = PathBuf::from("C:/tmp/xq-config");
        assert_eq!(
            override_file_from(Some(root.clone()), "theme"),
            Some(root.join("theme"))
        );
        assert_eq!(
            override_file_from(Some(root.clone()), "games"),
            Some(root.join("games"))
        );
    }

    #[test]
    fn saves_and_clears_engine_bin() {
        let temp = TempDir::new();
        let path = temp.path().join("nested").join("engine_bin");
        let bin = Path::new("C:/tools/pikafish.exe");
        save_engine_bin(&path, Some(bin)).expect("应能写入引擎路径");
        assert_eq!(load_engine_bin(&path).as_deref(), Some(bin));

        save_engine_bin(&path, None).expect("应能清除引擎路径");
        assert_eq!(load_engine_bin(&path), None);
    }

    #[test]
    fn saves_and_loads_last_game_roundtrip() {
        let temp = TempDir::new();
        let path = temp.path().join("nested").join("last_game");
        for mode in [Mode::Local, Mode::Ai] {
            let saved = LastGame {
                mode,
                ai_color: Color::Red,
                strength: StrengthLevel::L7,
                time_control: TimeControlChoice::Rapid,
            };
            save_last_game(&path, saved).expect("应能写入上次对局设置");
            assert_eq!(load_last_game(&path), Some(saved));
        }
    }

    #[test]
    fn last_game_roundtrips_custom_time_control() {
        let temp = TempDir::new();
        let path = temp.path().join("last_game");
        let saved = LastGame {
            mode: Mode::Ai,
            ai_color: Color::Black,
            strength: DEFAULT_STRENGTH,
            time_control: TimeControlChoice::Custom {
                minutes: 25,
                increment: 10,
            },
        };
        save_last_game(&path, saved).expect("应能写入自定义时间制");
        assert_eq!(load_last_game(&path), Some(saved));
    }

    #[test]
    fn last_game_tolerates_missing_and_corrupt_lines() {
        let temp = TempDir::new();
        let missing = temp.path().join("missing");
        assert_eq!(load_last_game(&missing), None);

        let path = temp.path().join("last_game");
        fs::write(&path, "mode=ai\n").expect("写入仅模式");
        assert_eq!(
            load_last_game(&path),
            Some(LastGame {
                mode: Mode::Ai,
                ai_color: Color::Black,
                strength: DEFAULT_STRENGTH,
                time_control: TimeControlChoice::Off,
            }),
            "缺失字段应回退默认值"
        );

        fs::write(
            &path,
            "mode=local\nai_color=blue\nstrength=xx\ntime_control=bullet\n",
        )
        .expect("写入损坏字段");
        assert_eq!(
            load_last_game(&path),
            Some(LastGame {
                mode: Mode::Local,
                ai_color: Color::Black,
                strength: DEFAULT_STRENGTH,
                time_control: TimeControlChoice::Off,
            }),
            "损坏字段不应影响可恢复模式"
        );

        fs::write(&path, "mode=puzzle\n").expect("写入不可恢复模式");
        assert_eq!(load_last_game(&path), None, "残局不应自动恢复");
        fs::write(&path, "garbage").expect("写入损坏内容");
        assert_eq!(load_last_game(&path), None);
    }

    #[test]
    fn saves_and_loads_window_roundtrip() {
        let temp = TempDir::new();
        let path = temp.path().join("nested").join("window");
        let window = WindowPrefs {
            width: 1440,
            height: 900,
            maximized: false,
        };
        save_window(&path, window).expect("应能写入窗口几何");
        assert_eq!(load_window(&path), Some(window));

        let maximized = WindowPrefs {
            width: 1920,
            height: 1080,
            maximized: true,
        };
        save_window(&path, maximized).expect("应能写入最大化状态");
        assert_eq!(load_window(&path), Some(maximized));
    }

    #[test]
    fn window_prefs_tolerate_missing_and_invalid_values() {
        let temp = TempDir::new();
        let path = temp.path().join("window");

        // 缺 maximized 时按非最大化读取，避免旧文件强制最大化。
        fs::write(&path, "width=1200\nheight=800\n").expect("写入旧版窗口几何");
        assert_eq!(
            load_window(&path),
            Some(WindowPrefs {
                width: 1200,
                height: 800,
                maximized: false,
            })
        );

        fs::write(&path, "width=100\nheight=100\nmaximized=on\n").expect("写入过小尺寸");
        assert_eq!(load_window(&path), None, "小于最小窗口的尺寸应无效");
        fs::write(&path, "width=abc\nheight=900\n").expect("写入非法宽度");
        assert_eq!(load_window(&path), None);
        fs::write(&path, "height=900\n").expect("缺少宽度");
        assert_eq!(load_window(&path), None);
        fs::write(&path, "garbage").expect("写入损坏内容");
        assert_eq!(load_window(&path), None);
    }
}
