//! `xq-hub` 匹配服务二进制入口。
//!
//! 默认监听 `0.0.0.0:9000`，只负责撮合：配对成功后双方直连对局，
//! hub 不转发任何棋谱。
//!
//! 服务仅用于局域网 / 可达主机撮合，不含公网中继与身份认证。

use std::process::ExitCode;
use std::thread;

use xq_hub::HubServer;

/// 默认监听端口。
const DEFAULT_PORT: u16 = 9000;
/// 命令行用法。
const USAGE: &str = "用法：xq-hub [--port <端口>]\n\n\
选项：\n  \
--port <端口>  监听端口，默认 9000\n  \
--help         显示本帮助\n\n\
说明：仅用于局域网/可达主机撮合，不含公网中继与身份认证。";

/// 解析后的运行参数。
#[derive(Debug, PartialEq, Eq)]
pub struct Options {
    /// 监听端口。
    pub port: u16,
}

/// 命令行解析结果。
#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    /// 正常启动匹配服务。
    Run(Options),
    /// 打印帮助后退出。
    Help,
}

/// 解析命令行参数；`--help` 返回 [`Command::Help`]，非法参数返回中文错误。
pub fn parse_args<I>(args: I) -> Result<Command, String>
where
    I: IntoIterator<Item = String>,
{
    let mut port = DEFAULT_PORT;
    let mut port_set = false;
    let mut args = args.into_iter();

    while let Some(arg) = args.next() {
        if arg == "--help" {
            return Ok(Command::Help);
        } else if arg == "--port" {
            let value = args
                .next()
                .ok_or_else(|| format!("--port 缺少参数\n{USAGE}"))?;
            if port_set {
                return Err(format!("只能指定一个 --port\n{USAGE}"));
            }
            port = parse_port(&value)?;
            port_set = true;
        } else {
            return Err(format!("未知参数：{arg}\n{USAGE}"));
        }
    }

    Ok(Command::Run(Options { port }))
}

/// 解析端口；超出 `u16` 范围或非数字都返回中文错误。
fn parse_port(text: &str) -> Result<u16, String> {
    text.parse::<u16>()
        .map_err(|_| format!("非法端口：{text}（应为 0-65535 的整数）\n{USAGE}"))
}

fn main() -> ExitCode {
    let command = match parse_args(std::env::args().skip(1)) {
        Ok(command) => command,
        Err(message) => {
            eprintln!("{message}");
            return ExitCode::from(2);
        }
    };
    let options = match command {
        Command::Help => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Command::Run(options) => options,
    };

    let server = match HubServer::bind(("0.0.0.0", options.port)) {
        Ok(server) => server,
        Err(err) => {
            eprintln!("匹配服务启动失败：无法绑定 0.0.0.0:{}：{err}", options.port);
            return ExitCode::FAILURE;
        }
    };
    match server.local_addr() {
        Ok(addr) => {
            println!("匹配服务已启动：{addr}");
            println!("提示：仅用于局域网/可达主机撮合，不含公网中继与身份认证。");
        }
        Err(err) => {
            eprintln!("匹配服务启动失败：无法读取监听地址：{err}");
            return ExitCode::FAILURE;
        }
    }

    let _handle = server.spawn();
    // 进程由 Ctrl+C 结束；主线程保持阻塞，避免服务随主线程返回而退出。
    loop {
        thread::park();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(args: &[&str]) -> Result<Command, String> {
        parse_args(args.iter().map(|arg| (*arg).to_string()))
    }

    #[test]
    fn defaults_to_port_9000() {
        assert_eq!(DEFAULT_PORT, 9000);
        assert_eq!(run(&[]), Ok(Command::Run(Options { port: DEFAULT_PORT })));
    }

    #[test]
    fn parses_explicit_port() {
        assert_eq!(
            run(&["--port", "9100"]),
            Ok(Command::Run(Options { port: 9100 }))
        );
    }

    #[test]
    fn help_returns_help_command_and_marks_lan_only() {
        assert_eq!(run(&["--help"]), Ok(Command::Help));
        assert!(USAGE.contains("局域网"), "帮助应标注局域网：{USAGE}");
        assert!(
            USAGE.contains("不含公网中继与身份认证"),
            "帮助应说明不含公网中继与身份认证：{USAGE}"
        );
    }

    #[test]
    fn rejects_unknown_arguments() {
        let err = run(&["--nope"]).expect_err("未知参数应报错");
        assert!(err.contains("未知参数"), "{err}");
        assert!(err.contains("用法"), "{err}");
    }

    #[test]
    fn rejects_missing_port_value() {
        let err = run(&["--port"]).expect_err("缺值应报错");
        assert!(err.contains("缺少参数"), "{err}");
        assert!(err.contains("用法"), "{err}");
    }

    #[test]
    fn rejects_invalid_port() {
        for bad in ["70000", "abc", "-1"] {
            let err = run(&["--port", bad]).expect_err("非法端口应报错");
            assert!(err.contains("非法端口"), "{bad}: {err}");
        }
    }
}
