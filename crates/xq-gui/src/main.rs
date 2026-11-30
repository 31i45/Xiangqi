//! 中国象棋桌面版入口。

// 发行版不附带控制台窗口；调试构建保留控制台以便查看日志。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::sync::Arc;

use eframe::egui;
use xq_core::{Position, parse_xiangqi_fen};
use xq_gui::ThemeKind;
use xq_gui::app::{Mode, XiangqiApp};

const USAGE: &str = "用法：xq-gui [--fen \"<完整FEN>\"] [--mode local|ai|puzzle|lan] [--theme wood|ink|contrast] [-h|--help] [--version]\n未指定 --mode 时自动恢复上次的本地/人机设置\n环境变量：XQ_GUI_CONFIG_DIR 指定配置目录（偏好、进度、恢复点与棋谱）";

/// 处理无需启动窗口的信息类参数：帮助与版本。
///
/// 返回要打印的文本；`None` 表示继续按正常流程启动。
fn informational_output(args: &[String]) -> Option<String> {
    if args.iter().any(|arg| arg == "-h" || arg == "--help") {
        return Some(USAGE.to_string());
    }
    if args.iter().any(|arg| arg == "--version") {
        return Some(format!("xq-gui {}", env!("CARGO_PKG_VERSION")));
    }
    None
}

/// 命令行选项。
#[derive(Debug, PartialEq, Eq)]
struct Options {
    /// 初始局面 FEN。
    fen: Option<String>,
    /// 运行模式。
    mode: Mode,
    /// 是否显式指定了 `--mode`；否则启动时恢复上次的本地/人机模式。
    mode_explicit: bool,
    /// 本次启动的主题覆盖；不写入用户偏好。
    theme: Option<ThemeKind>,
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(text) = informational_output(&args) {
        println!("{text}");
        return;
    }
    let options = match parse_args(args) {
        Ok(options) => options,
        Err(message) => {
            eprintln!("{message}");
            std::process::exit(2);
        }
    };

    let initial = match &options.fen {
        Some(text) => match parse_xiangqi_fen(text) {
            Ok(position) => position,
            Err(err) => {
                eprintln!("FEN 解析失败：{err}\n{USAGE}");
                std::process::exit(2);
            }
        },
        None => Position::startpos(),
    };

    let mode = resolve_mode(&options, xq_gui::app::last_game_mode());
    let restore_last = !options.mode_explicit;
    let theme = options.theme;
    let mut viewport = egui::ViewportBuilder::default()
        .with_inner_size([1180.0, 760.0])
        .with_min_inner_size([640.0, 480.0])
        .with_icon(Arc::new(window_icon()));
    match xq_gui::app::startup_window() {
        // 恢复上次的尺寸与最大化状态；位置交给系统决定，避免多显示器下跑出屏幕。
        Some((width, height, maximized)) => {
            viewport = viewport.with_inner_size([width, height]);
            if maximized {
                viewport = viewport.with_maximized(true);
            }
        }
        // 首次启动：小屏或高缩放时固定尺寸可能超出工作区，启动即最大化。
        None => {
            viewport = viewport.with_maximized(true);
        }
    }
    let native_options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    let result = eframe::run_native(
        "中国象棋",
        native_options,
        Box::new(move |cc| {
            let mut app = XiangqiApp::new(cc, initial, mode);
            if restore_last {
                app.restore_last_game();
            }
            if let Some(kind) = theme {
                app.preset_theme(kind);
            }
            Ok(Box::new(app))
        }),
    );
    if let Err(err) = result {
        eprintln!("无法启动窗口：{err}");
        std::process::exit(1);
    }
}

/// 窗口图标：与可执行文件图标同源的 64×64 原始 RGBA。
fn window_icon() -> egui::IconData {
    const SIZE: u32 = 64;
    egui::IconData {
        rgba: include_bytes!("../../../assets/icon_64.rgba").to_vec(),
        width: SIZE,
        height: SIZE,
    }
}

/// 解析命令行参数；非法参数返回中文错误信息。
fn parse_args<I>(args: I) -> Result<Options, String>
where
    I: IntoIterator<Item = String>,
{
    let mut args = args.into_iter();
    let mut fen: Option<String> = None;
    let mut mode: Option<Mode> = None;
    let mut mode_explicit = false;
    let mut theme: Option<ThemeKind> = None;

    while let Some(arg) = args.next() {
        if arg == "--fen" {
            let value = args
                .next()
                .ok_or_else(|| format!("--fen 缺少参数\n{USAGE}"))?;
            set_once(&mut fen, value, "只能提供一个 FEN")?;
        } else if let Some(value) = arg.strip_prefix("--fen=") {
            set_once(&mut fen, value.to_string(), "只能提供一个 FEN")?;
        } else if arg == "--mode" {
            let value = args
                .next()
                .ok_or_else(|| format!("--mode 缺少参数\n{USAGE}"))?;
            set_once(&mut mode, parse_mode(&value)?, "只能指定一个 --mode")?;
            mode_explicit = true;
        } else if let Some(value) = arg.strip_prefix("--mode=") {
            set_once(&mut mode, parse_mode(value)?, "只能指定一个 --mode")?;
            mode_explicit = true;
        } else if arg == "--theme" {
            let value = args
                .next()
                .ok_or_else(|| format!("--theme 缺少参数\n{USAGE}"))?;
            set_once(&mut theme, parse_theme(&value)?, "只能指定一个 --theme")?;
        } else if let Some(value) = arg.strip_prefix("--theme=") {
            set_once(&mut theme, parse_theme(value)?, "只能指定一个 --theme")?;
        } else {
            return Err(format!("未知参数：{arg}\n{USAGE}"));
        }
    }

    Ok(Options {
        fen,
        mode: mode.unwrap_or(Mode::Local),
        mode_explicit,
        theme,
    })
}

/// 决定启动模式：显式 `--mode` 优先，否则恢复上次的本地/人机模式。
fn resolve_mode(options: &Options, saved: Option<Mode>) -> Mode {
    if options.mode_explicit {
        options.mode
    } else {
        saved.unwrap_or(options.mode)
    }
}

/// 写入只允许出现一次的选项。
fn set_once<T>(slot: &mut Option<T>, value: T, message: &str) -> Result<(), String> {
    if slot.replace(value).is_some() {
        return Err(format!("{message}\n{USAGE}"));
    }
    Ok(())
}

/// 解析模式名称。
fn parse_mode(text: &str) -> Result<Mode, String> {
    match text {
        "local" => Ok(Mode::Local),
        "ai" => Ok(Mode::Ai),
        "puzzle" => Ok(Mode::Puzzle),
        "lan" => Ok(Mode::Lan),
        other => Err(format!("非法模式：{other}\n{USAGE}")),
    }
}

/// 解析主题名称；未知名称返回中文错误信息。
fn parse_theme(text: &str) -> Result<ThemeKind, String> {
    ThemeKind::from_key(text).ok_or_else(|| format!("非法主题：{text}\n{USAGE}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn help_and_version_are_informational() {
        let help = informational_output(&["--help".to_string()]).expect("应识别帮助参数");
        assert!(help.contains("用法"), "帮助应包含用法：{help}");
        assert!(help.contains("--theme"), "帮助应列出主题参数：{help}");
        let short = informational_output(&["-h".to_string()]).expect("应识别 -h");
        assert_eq!(short, help);

        let version = informational_output(&["--version".to_string()]).expect("应识别版本参数");
        assert!(
            version.contains(env!("CARGO_PKG_VERSION")),
            "版本应包含包版本：{version}"
        );

        assert_eq!(
            informational_output(&["--theme".to_string(), "wood".to_string()]),
            None,
            "普通参数不应被当作信息类参数"
        );
    }

    #[test]
    fn defaults_to_local_without_arguments() {
        let options = parse_args(Vec::new()).expect("空参数合法");
        assert_eq!(options.mode, Mode::Local);
        assert!(!options.mode_explicit, "未指定 --mode 时不应视为显式模式");
        assert_eq!(options.fen, None);
        assert_eq!(options.theme, None);
    }

    #[test]
    fn explicit_mode_is_tracked() {
        let options = parse_args(["--mode".to_string(), "ai".to_string()]).expect("参数合法");
        assert!(options.mode_explicit);
        assert_eq!(options.mode, Mode::Ai);

        let options = parse_args(["--mode=puzzle".to_string()]).expect("参数合法");
        assert!(options.mode_explicit);
        assert_eq!(options.mode, Mode::Puzzle);

        let options = parse_args(["--theme=wood".to_string()]).expect("参数合法");
        assert!(!options.mode_explicit, "只有 --mode 才算显式指定模式");
    }

    #[test]
    fn resolve_mode_prefers_explicit_then_saved() {
        let explicit = parse_args(["--mode".to_string(), "local".to_string()]).expect("参数合法");
        assert_eq!(
            resolve_mode(&explicit, Some(Mode::Ai)),
            Mode::Local,
            "显式 --mode 应优先于上次设置"
        );

        let implicit = parse_args(Vec::new()).expect("空参数合法");
        assert_eq!(resolve_mode(&implicit, Some(Mode::Ai)), Mode::Ai);
        assert_eq!(
            resolve_mode(&implicit, None),
            Mode::Local,
            "没有上次设置时回退本地"
        );
    }

    #[test]
    fn parses_theme_override() {
        let options = parse_args(["--theme=contrast".to_string()]).expect("主题参数合法");
        assert_eq!(options.theme, Some(ThemeKind::Contrast));

        let options =
            parse_args(["--theme".to_string(), "wood".to_string()]).expect("主题参数合法");
        assert_eq!(options.theme, Some(ThemeKind::Wood));

        let err =
            parse_args(["--theme".to_string(), "rainbow".to_string()]).expect_err("非法主题应报错");
        assert!(err.contains("非法主题"));
    }

    #[test]
    fn parses_fen_and_mode() {
        let options = parse_args([
            "--fen".to_string(),
            xq_core::START_FEN.to_string(),
            "--mode".to_string(),
            "ai".to_string(),
        ])
        .expect("参数合法");
        assert_eq!(options.mode, Mode::Ai);
        assert_eq!(options.fen.as_deref(), Some(xq_core::START_FEN));
    }

    #[test]
    fn supports_equals_syntax() {
        let options = parse_args([
            format!("--fen={}", xq_core::START_FEN),
            "--mode=puzzle".to_string(),
        ])
        .expect("参数合法");
        assert_eq!(options.mode, Mode::Puzzle);
        assert_eq!(options.fen.as_deref(), Some(xq_core::START_FEN));
    }

    #[test]
    fn rejects_unknown_mode_and_arguments() {
        let err =
            parse_args(["--mode".to_string(), "network".to_string()]).expect_err("非法模式应报错");
        assert!(err.contains("非法模式"));
        assert!(err.contains("用法"));

        let err = parse_args(["--nope".to_string()]).expect_err("未知参数应报错");
        assert!(err.contains("未知参数"));
    }

    #[test]
    fn rejects_missing_values_and_duplicates() {
        assert!(parse_args(["--fen".to_string()]).is_err());
        assert!(parse_args(["--mode".to_string()]).is_err());
        assert!(
            parse_args([
                "--mode".to_string(),
                "local".to_string(),
                "--mode".to_string(),
                "ai".to_string(),
            ])
            .is_err()
        );
    }
}
