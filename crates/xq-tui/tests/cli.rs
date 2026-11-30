//! 命令行参数与退出码的集成测试：非法输入必须在初始化终端前以退出码 2 结束。

use std::process::Command;

fn run(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_xq-tui"))
        .args(args)
        .output()
        .expect("应能启动 xq-tui")
}

#[test]
fn invalid_fen_exits_with_code_2() {
    let output = run(&["--fen", "8/9/9/9/9/9/9/9/9/9"]);
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("FEN 解析失败"));
    assert!(stderr.contains("第 1 行"));
}

#[test]
fn unknown_flag_exits_with_code_2() {
    let output = run(&["--nope"]);
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("未知参数"));
}
