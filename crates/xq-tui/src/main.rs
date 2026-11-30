//! 中国象棋终端界面：本地双人、人机对战或局域网联机。

mod app;
mod ui;

use std::io;
use std::time::Duration;

use crossterm::event::{self, Event, KeyEvent, KeyEventKind};
use ratatui::DefaultTerminal;
use xq_core::{Color, Position, parse_xiangqi_fen};
use xq_play::{MatchConfig, Mode as PlayMode, Play, StrengthLevel};

use crate::app::AppState;

/// 房主默认监听端口。
const DEFAULT_PORT: u16 = 9527;

const USAGE: &str = "用法：xq-tui [--fen \"<完整FEN>\"]\n       xq-tui \"<完整FEN>\"\n       xq-tui --host [--port <端口>] [--fen \"<完整FEN>\"]\n       xq-tui --connect <IP:端口>\n       xq-tui --ai [--ai-color red|black] [--level l1..l8|beginner|amateur|expert]";

/// 启动模式。
#[derive(Debug, PartialEq, Eq)]
enum Mode {
    /// 本地双人。
    Local,
    /// 局域网房主，监听指定端口。
    Host {
        /// 监听端口。
        port: u16,
    },
    /// 局域网客户端，连接指定地址。
    Client {
        /// 房主地址（`IP:端口`）。
        addr: String,
    },
    /// 人机对战：AI 执指定颜色。
    Ai {
        /// AI 执方。
        ai_color: Color,
        /// AI 棋力档位。
        strength: StrengthLevel,
    },
}

/// 解析后的命令行选项。
#[derive(Debug, PartialEq, Eq)]
struct Options {
    /// 初始局面 FEN；仅本地与房主模式可用。
    fen: Option<String>,
    /// 启动模式。
    mode: Mode,
}

fn main() {
    let options = match parse_args(std::env::args().skip(1)) {
        Ok(options) => options,
        Err(message) => {
            eprintln!("{message}");
            std::process::exit(2);
        }
    };

    let state = match build_state(options) {
        Ok(state) => state,
        Err(message) => {
            eprintln!("{message}");
            std::process::exit(2);
        }
    };

    let mut terminal = match ratatui::try_init() {
        Ok(terminal) => terminal,
        Err(err) => {
            eprintln!("无法初始化终端：{err}");
            std::process::exit(1);
        }
    };
    let result = run_app(&mut terminal, state);
    ratatui::restore();

    if let Err(err) = result {
        eprintln!("运行错误：{err}");
        std::process::exit(1);
    }
}

fn parse_args<I>(args: I) -> Result<Options, String>
where
    I: IntoIterator<Item = String>,
{
    let mut args = args.into_iter().peekable();
    let mut fen: Option<String> = None;
    let mut host = false;
    let mut port: Option<u16> = None;
    let mut connect_addr: Option<String> = None;
    let mut ai_color: Option<Color> = None;
    let mut strength: Option<StrengthLevel> = None;

    while let Some(arg) = args.next() {
        if arg == "--fen" {
            let value = args.next().ok_or_else(|| "--fen 缺少参数".to_string())?;
            set_fen(&mut fen, value)?;
        } else if let Some(value) = arg.strip_prefix("--fen=") {
            set_fen(&mut fen, value.to_string())?;
        } else if arg == "--host" {
            host = true;
        } else if arg == "--port" {
            let value = args.next().ok_or_else(|| "--port 缺少参数".to_string())?;
            port = Some(parse_port(&value)?);
        } else if let Some(value) = arg.strip_prefix("--port=") {
            port = Some(parse_port(value)?);
        } else if arg == "--connect" {
            let value = args
                .next()
                .ok_or_else(|| "--connect 缺少参数".to_string())?;
            set_connect(&mut connect_addr, value)?;
        } else if let Some(value) = arg.strip_prefix("--connect=") {
            set_connect(&mut connect_addr, value.to_string())?;
        } else if arg == "--ai" {
            set_ai_color(&mut ai_color, Color::Black)?;
        } else if arg == "--ai-color" {
            let value = args
                .next()
                .ok_or_else(|| "--ai-color 缺少参数".to_string())?;
            set_ai_color(&mut ai_color, parse_color(&value)?)?;
        } else if let Some(value) = arg.strip_prefix("--ai-color=") {
            set_ai_color(&mut ai_color, parse_color(value)?)?;
        } else if arg == "--level" {
            let value = args.next().ok_or_else(|| "--level 缺少参数".to_string())?;
            set_strength(&mut strength, &value)?;
        } else if let Some(value) = arg.strip_prefix("--level=") {
            set_strength(&mut strength, value)?;
        } else if arg.starts_with('-') {
            return Err(format!("未知参数：{arg}\n{USAGE}"));
        } else {
            set_fen(&mut fen, arg)?;
        }
    }

    if host && connect_addr.is_some() {
        return Err("--host 与 --connect 不能同时使用".to_string());
    }
    if port.is_some() && !host {
        return Err("--port 只能与 --host 一起使用".to_string());
    }
    if connect_addr.is_some() && fen.is_some() {
        return Err("--connect 模式不能指定 FEN".to_string());
    }
    if strength.is_some() && ai_color.is_none() {
        return Err("--level 只能与 --ai 或 --ai-color 一起使用".to_string());
    }
    if ai_color.is_some() && (host || connect_addr.is_some()) {
        return Err("--ai 不能与 --host 或 --connect 同时使用".to_string());
    }
    if let Some(text) = &fen {
        parse_xiangqi_fen(text).map_err(|err| format!("FEN 解析失败：{err}"))?;
    }

    let mode = if let Some(addr) = connect_addr {
        Mode::Client { addr }
    } else if host {
        Mode::Host {
            port: port.unwrap_or(DEFAULT_PORT),
        }
    } else if let Some(ai_color) = ai_color {
        Mode::Ai {
            ai_color,
            strength: strength.unwrap_or(StrengthLevel::L5),
        }
    } else {
        Mode::Local
    };

    Ok(Options { fen, mode })
}

/// 记录 FEN，重复提供时报错。
fn set_fen(slot: &mut Option<String>, value: String) -> Result<(), String> {
    if slot.replace(value).is_some() {
        return Err("只能提供一个 FEN".to_string());
    }
    Ok(())
}

/// 记录连接地址，重复提供时报错。
fn set_connect(slot: &mut Option<String>, value: String) -> Result<(), String> {
    if slot.replace(value).is_some() {
        return Err("只能指定一个 --connect".to_string());
    }
    Ok(())
}

/// 记录 AI 执方，重复提供时报错。
fn set_ai_color(slot: &mut Option<Color>, color: Color) -> Result<(), String> {
    if slot.replace(color).is_some() {
        return Err("只能指定一次 AI 执方".to_string());
    }
    Ok(())
}

/// 记录 AI 棋力档位，重复提供时报错。
fn set_strength(slot: &mut Option<StrengthLevel>, text: &str) -> Result<(), String> {
    let level = text.parse::<StrengthLevel>()?;
    if slot.replace(level).is_some() {
        return Err("只能指定一次棋力".to_string());
    }
    Ok(())
}

/// 解析 `red` / `black`（也接受 `红` / `黑`）。
fn parse_color(text: &str) -> Result<Color, String> {
    match text {
        "red" | "红" => Ok(Color::Red),
        "black" | "黑" => Ok(Color::Black),
        other => Err(format!("未知执方 `{other}`，应为 red 或 black")),
    }
}

/// 解析端口号。
fn parse_port(text: &str) -> Result<u16, String> {
    text.parse::<u16>().map_err(|_| format!("端口无效：{text}"))
}

/// 按选项构造界面状态，房主在此绑定端口。
fn build_state(options: Options) -> Result<AppState, String> {
    match options.mode {
        Mode::Local => {
            let initial = match options.fen {
                Some(text) => {
                    parse_xiangqi_fen(&text).map_err(|err| format!("FEN 解析失败：{err}"))?
                }
                None => Position::startpos(),
            };
            let play = Play::new(MatchConfig {
                mode: PlayMode::Local,
                initial,
            })
            .map_err(|err| err.to_string())?;
            Ok(AppState::new(play))
        }
        Mode::Host { port } => {
            let fen = match options.fen {
                Some(text) => parse_xiangqi_fen(&text)
                    .map_err(|err| format!("FEN 解析失败：{err}"))?
                    .to_fen(),
                None => Position::startpos().to_fen(),
            };
            let play = Play::lan_host(port, fen, None).map_err(|err| err.to_string())?;
            Ok(AppState::new(play))
        }
        Mode::Client { addr } => Ok(AppState::new(Play::lan_join(addr, None))),
        Mode::Ai { ai_color, strength } => {
            let initial = match options.fen {
                Some(text) => {
                    parse_xiangqi_fen(&text).map_err(|err| format!("FEN 解析失败：{err}"))?
                }
                None => Position::startpos(),
            };
            let play = Play::new(MatchConfig {
                mode: PlayMode::Ai { ai_color, strength },
                initial,
            })
            .map_err(|err| err.to_string())?;
            Ok(AppState::new(play))
        }
    }
}

fn run_app(terminal: &mut DefaultTerminal, mut state: AppState) -> io::Result<()> {
    loop {
        state.poll();
        terminal.draw(|frame| ui::draw(frame, &state))?;

        if event::poll(Duration::from_millis(50))?
            && let Event::Key(key) = event::read()?
        {
            if !is_actionable(&key) {
                continue;
            }
            if state.handle_key(key) {
                break;
            }
        }
    }
    Ok(())
}

fn is_actionable(key: &KeyEvent) -> bool {
    matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat)
}

#[cfg(test)]
mod tests {
    use super::*;
    use xq_core::START_FEN;

    #[test]
    fn invalid_fen_is_reported_without_panicking() {
        let err = parse_args(["--fen".to_string(), "8/9/9/9/9/9/9/9/9/9".to_string()])
            .expect_err("非法 FEN 应返回错误");
        assert!(err.contains("FEN 解析失败"));
        assert!(err.contains("第 1 行"));
    }

    #[test]
    fn unknown_argument_is_reported() {
        let err = parse_args(["--nope".to_string()]).expect_err("未知参数应返回错误");
        assert!(err.contains("未知参数"));
    }

    #[test]
    fn missing_fen_value_is_reported() {
        let err = parse_args(["--fen".to_string()]).expect_err("缺失 FEN 应返回错误");
        assert!(err.contains("缺少参数"));
    }

    #[test]
    fn host_mode_uses_default_port_and_custom_fen() {
        let options = parse_args([
            "--host".to_string(),
            "--fen".to_string(),
            START_FEN.to_string(),
        ])
        .expect("房主参数应可解析");
        assert_eq!(options.mode, Mode::Host { port: DEFAULT_PORT });
        assert_eq!(options.fen.as_deref(), Some(START_FEN));
    }

    #[test]
    fn host_mode_reads_port() {
        let options = parse_args([
            "--host".to_string(),
            "--port".to_string(),
            "9000".to_string(),
        ])
        .expect("房主参数应可解析");
        assert_eq!(options.mode, Mode::Host { port: 9000 });
    }

    #[test]
    fn client_mode_reads_address() {
        let options = parse_args(["--connect".to_string(), "127.0.0.1:9527".to_string()])
            .expect("客户端参数应可解析");
        assert_eq!(
            options.mode,
            Mode::Client {
                addr: "127.0.0.1:9527".to_string()
            }
        );
        assert_eq!(options.fen, None);
    }

    #[test]
    fn client_mode_rejects_fen() {
        let err = parse_args([
            "--connect".to_string(),
            "127.0.0.1:9527".to_string(),
            "--fen".to_string(),
            START_FEN.to_string(),
        ])
        .expect_err("客户端模式不接受 FEN");
        assert!(err.contains("FEN"));
    }

    #[test]
    fn port_without_host_is_rejected() {
        let err =
            parse_args(["--port".to_string(), "9000".to_string()]).expect_err("缺少 --host 应报错");
        assert!(err.contains("--host"));
    }

    #[test]
    fn host_and_connect_are_mutually_exclusive() {
        let err = parse_args([
            "--host".to_string(),
            "--connect".to_string(),
            "127.0.0.1:9527".to_string(),
        ])
        .expect_err("两种模式互斥");
        assert!(err.contains("不能同时使用"));
    }

    #[test]
    fn positional_argument_is_treated_as_fen() {
        let options = parse_args([START_FEN.to_string()]).expect("位置参数应视为 FEN");
        assert_eq!(options.mode, Mode::Local);
        assert_eq!(options.fen.as_deref(), Some(START_FEN));
    }

    #[test]
    fn ai_mode_defaults_to_black_and_l5() {
        let options = parse_args(["--ai".to_string()]).expect("人机参数应可解析");
        assert_eq!(
            options.mode,
            Mode::Ai {
                ai_color: Color::Black,
                strength: StrengthLevel::L5,
            }
        );
    }

    #[test]
    fn ai_mode_reads_color_and_level() {
        let options = parse_args([
            "--ai-color".to_string(),
            "red".to_string(),
            "--level".to_string(),
            "l7".to_string(),
        ])
        .expect("人机参数应可解析");
        assert_eq!(
            options.mode,
            Mode::Ai {
                ai_color: Color::Red,
                strength: StrengthLevel::L7,
            }
        );
    }

    #[test]
    fn legacy_level_names_map_to_strength() {
        for (name, expected) in [
            ("beginner", StrengthLevel::L3),
            ("amateur", StrengthLevel::L5),
            ("expert", StrengthLevel::L6),
        ] {
            let options = parse_args(["--ai".to_string(), "--level".to_string(), name.to_string()])
                .expect("旧档位名应仍可解析");
            assert_eq!(
                options.mode,
                Mode::Ai {
                    ai_color: Color::Black,
                    strength: expected,
                }
            );
        }
    }

    #[test]
    fn ai_mode_rejects_network_and_bad_values() {
        assert!(
            parse_args([
                "--ai".to_string(),
                "--host".to_string(),
                "--port".to_string(),
                "9000".to_string()
            ])
            .is_err()
        );
        assert!(parse_args(["--level".to_string(), "expert".to_string()]).is_err());
        assert!(parse_args(["--ai-color".to_string(), "green".to_string()]).is_err());
    }
}
