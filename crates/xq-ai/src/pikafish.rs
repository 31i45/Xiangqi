//! Pikafish UCI 子进程后端（仅在启用 `pikafish` feature 时编译）。
//!
//! 与内核的交互全部通过标准输入/输出进行：写入 `uci`、`position`、`go` 等命令，
//! 在后台线程中读取 `uciok`、`readyok`、`bestmove` 等响应。所有等待都带超时，
//! 避免界面线程被外部进程无限阻塞。

use std::env;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use xq_core::{Move, Position};

use crate::{
    Engine, EngineError, EngineProbe, PikafishConfig, Score, SearchLimits, parse_bestmove,
    parse_info_score,
};

/// UCI 握手（`uci`/`isready`）的超时时间。
const HANDSHAKE_TIMEOUT: Duration = Duration::from_millis(3_000);
/// 退出时等待子进程自行结束的宽限时间。
const SHUTDOWN_GRACE: Duration = Duration::from_millis(300);

/// 基于 Pikafish 的 UCI 引擎。
pub struct PikafishEngine {
    /// 子进程句柄，用于退出与清理。
    child: Child,
    /// 标准输入。
    stdin: ChildStdin,
    /// 后台线程转发的标准输出行。
    lines: Receiver<String>,
    /// 标准输出读取线程。
    reader: Option<JoinHandle<()>>,
    /// 超时后会话可能与引擎失步，此后再搜索直接报错。
    poisoned: bool,
    /// 实际可执行文件路径。
    executable: PathBuf,
    /// 引擎上报的名称与版本。
    display_name: String,
    /// 最近一次搜索最后报告的评估分（走子方视角）。
    last_score: Option<Score>,
}

impl PikafishEngine {
    /// 定位可执行文件、启动子进程并完成 UCI 握手。
    pub fn connect(config: PikafishConfig) -> Result<Self, EngineError> {
        let executable = resolve_executable(&config)?;
        let mut command = Command::new(&executable);
        // GUI 应用启动控制台子进程时默认会弹出黑框；显式隐藏控制台窗口。
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        // 以可执行文件所在目录为工作目录，使引擎默认的 `pikafish.nnue` 能被找到。
        if let Some(dir) = executable
            .parent()
            .filter(|dir| !dir.as_os_str().is_empty())
        {
            command.current_dir(dir);
        }
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|err| {
                EngineError::Backend(format!(
                    "无法启动 Pikafish `{}`：{err}",
                    executable.display()
                ))
            })?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| EngineError::Backend("无法获取 Pikafish 标准输入".to_string()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| EngineError::Backend("无法获取 Pikafish 标准输出".to_string()))?;

        let (sender, lines) = mpsc::channel();
        let reader = thread::Builder::new()
            .name("pikafish-stdout".to_string())
            .spawn(move || {
                let mut reader = BufReader::new(stdout);
                loop {
                    let mut line = String::new();
                    match reader.read_line(&mut line) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {
                            let text = line.trim_end_matches(['\r', '\n']).to_string();
                            if sender.send(text).is_err() {
                                break;
                            }
                        }
                    }
                }
            })
            .map_err(|err| {
                let _ = child.kill();
                let _ = child.wait();
                EngineError::Backend(format!("无法创建 Pikafish 读取线程：{err}"))
            })?;

        let mut engine = Self {
            child,
            stdin,
            lines,
            reader: Some(reader),
            poisoned: false,
            executable: executable.clone(),
            display_name: String::new(),
            last_score: None,
        };
        // 握手失败时 `engine` 被丢弃，`Drop` 负责发送 `quit` 并在必要时 kill。
        engine.display_name = engine.handshake(&config)?;
        Ok(engine)
    }

    /// 引擎上报的名称与版本。
    #[must_use]
    pub fn display_name(&self) -> &str {
        if self.display_name.is_empty() {
            "Pikafish"
        } else {
            &self.display_name
        }
    }

    /// 实际可执行文件路径。
    #[must_use]
    pub fn executable(&self) -> &std::path::Path {
        &self.executable
    }

    /// 发送 `uci` 等待 `uciok`，再设置线程/换位表/Skill 并等待 `readyok`。
    fn handshake(&mut self, config: &PikafishConfig) -> Result<String, EngineError> {
        self.send("uci")?;
        let lines = read_until_capture(&self.lines, HANDSHAKE_TIMEOUT, "uciok")?;
        let display_name = lines
            .iter()
            .find_map(|line| line.strip_prefix("id name "))
            .unwrap_or("Pikafish")
            .trim()
            .to_string();

        let threads = config.threads.max(1);
        let hash_mb = config.hash_mb.max(1);
        self.send(&format!("setoption name Threads value {threads}"))?;
        self.send(&format!("setoption name Hash value {hash_mb}"))?;
        if let Some(skill) = config.skill {
            self.send(&format!(
                "setoption name Skill Level value {}",
                skill.min(20)
            ))?;
        }
        // 显式指定 NNUE 权重：避免引擎因工作目录不同而找不到默认权重文件。
        if let Some(nnue) = resolve_nnue(&self.executable) {
            self.send(&format!("setoption name EvalFile value {}", nnue.display()))?;
        }
        self.send("isready")?;
        read_until(&self.lines, HANDSHAKE_TIMEOUT, "readyok")?;
        Ok(display_name)
    }

    /// 写入一行命令并刷新。
    fn send(&mut self, command: &str) -> Result<(), EngineError> {
        writeln!(self.stdin, "{command}")
            .and_then(|()| self.stdin.flush())
            .map_err(|err| {
                EngineError::Backend(format!("向 Pikafish 写入 `{command}` 失败：{err}"))
            })
    }
}

impl Engine for PikafishEngine {
    fn name(&self) -> &'static str {
        "pikafish"
    }

    fn last_score(&self) -> Option<Score> {
        self.last_score
    }

    fn is_alive(&mut self) -> bool {
        // 超时失步后会话已不可用，即使进程仍在也视作「未连接」。
        if self.poisoned {
            return false;
        }
        match self.child.try_wait() {
            Ok(None) => true,
            Ok(Some(_)) => {
                self.poisoned = true;
                false
            }
            Err(_) => false,
        }
    }

    fn best_move(
        &mut self,
        position: &Position,
        limits: SearchLimits,
    ) -> Result<Move, EngineError> {
        if self.poisoned {
            return Err(EngineError::Backend(
                "Pikafish 会话在超时后已失步，请重新连接".to_string(),
            ));
        }
        let legal = position.legal_moves();
        if legal.is_empty() {
            return Err(EngineError::NoLegalMove);
        }

        // 丢弃可能残留的旧输出，避免读到上一次搜索的 bestmove。
        while self.lines.try_recv().is_ok() {}
        self.last_score = None;

        self.send("ucinewgame")?;
        let fen = position.to_fen();
        self.send(&format!("position fen {fen}"))?;
        let depth = limits.depth.clamp(1, 128);
        let mut go = format!("go depth {depth}");
        if limits.time_ms > 0 {
            go.push_str(&format!(" movetime {}", limits.time_ms));
        }
        self.send(&go)?;

        let budget = Duration::from_millis(limits.time_ms.saturating_add(2_000).max(2_000));
        let deadline = Instant::now() + budget;
        loop {
            let now = Instant::now();
            if now >= deadline {
                // 尽力让引擎停止搜索，并标记会话失步。
                let _ = self.send("stop");
                self.poisoned = true;
                return Err(EngineError::Backend(format!(
                    "等待 Pikafish bestmove 超时（{}ms）",
                    budget.as_millis()
                )));
            }
            match self.lines.recv_timeout(deadline.duration_since(now)) {
                Ok(line) => {
                    let line = line.trim();
                    if !line.starts_with("bestmove") {
                        if let Some(score) = parse_info_score(line) {
                            self.last_score = Some(score);
                        }
                        continue;
                    }
                    if line.split_whitespace().nth(1) == Some("(none)") {
                        return Err(EngineError::NoLegalMove);
                    }
                    let mv = parse_bestmove(line).ok_or_else(|| {
                        EngineError::Backend(format!("无法解析 Pikafish 输出 `{line}`"))
                    })?;
                    if !legal.contains(&mv) {
                        return Err(EngineError::Backend(format!(
                            "Pikafish 返回的着法 {mv} 不在合法着法集合中"
                        )));
                    }
                    return Ok(mv);
                }
                Err(RecvTimeoutError::Timeout) => {
                    let _ = self.send("stop");
                    self.poisoned = true;
                    return Err(EngineError::Backend(format!(
                        "等待 Pikafish bestmove 超时（{}ms）",
                        budget.as_millis()
                    )));
                }
                Err(RecvTimeoutError::Disconnected) => {
                    self.poisoned = true;
                    return Err(EngineError::Backend("Pikafish 进程已退出".to_string()));
                }
            }
        }
    }
}

impl Drop for PikafishEngine {
    fn drop(&mut self) {
        let _ = self.send("quit");
        let deadline = Instant::now() + SHUTDOWN_GRACE;
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) if Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(10));
                }
                _ => {
                    let _ = self.child.kill();
                    let _ = self.child.wait();
                    break;
                }
            }
        }
        if let Some(handle) = self.reader.take() {
            let _ = handle.join();
        }
    }
}

/// 在超时预算内读取标准输出，直到出现目标行。
fn read_until(
    lines: &Receiver<String>,
    timeout: Duration,
    expected: &str,
) -> Result<(), EngineError> {
    let deadline = Instant::now() + timeout;
    loop {
        let now = Instant::now();
        if now >= deadline {
            return Err(EngineError::Backend(format!(
                "等待 Pikafish `{expected}` 超时（{}ms）",
                timeout.as_millis()
            )));
        }
        match lines.recv_timeout(deadline.duration_since(now)) {
            Ok(line) => {
                if line.trim() == expected {
                    return Ok(());
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                return Err(EngineError::Backend(format!(
                    "等待 Pikafish `{expected}` 超时（{}ms）",
                    timeout.as_millis()
                )));
            }
            Err(RecvTimeoutError::Disconnected) => {
                return Err(EngineError::Backend(
                    "Pikafish 进程在握手完成前退出".to_string(),
                ));
            }
        }
    }
}

/// 在超时预算内读取标准输出直到目标行，并返回途中收到的所有行。
fn read_until_capture(
    lines: &Receiver<String>,
    timeout: Duration,
    expected: &str,
) -> Result<Vec<String>, EngineError> {
    let deadline = Instant::now() + timeout;
    let mut captured = Vec::new();
    loop {
        let now = Instant::now();
        if now >= deadline {
            return Err(EngineError::Backend(format!(
                "等待 Pikafish `{expected}` 超时（{}ms）",
                timeout.as_millis()
            )));
        }
        match lines.recv_timeout(deadline.duration_since(now)) {
            Ok(line) => {
                let text = line.trim().to_string();
                if text == expected {
                    return Ok(captured);
                }
                captured.push(text);
            }
            Err(RecvTimeoutError::Timeout) => {
                return Err(EngineError::Backend(format!(
                    "等待 Pikafish `{expected}` 超时（{}ms）",
                    timeout.as_millis()
                )));
            }
            Err(RecvTimeoutError::Disconnected) => {
                return Err(EngineError::Backend(
                    "Pikafish 进程在握手完成前退出".to_string(),
                ));
            }
        }
    }
}

/// 探测并握手一次引擎，返回名称与路径。
pub fn probe(config: &PikafishConfig) -> Result<EngineProbe, EngineError> {
    let engine = PikafishEngine::connect(config.clone())?;
    Ok(EngineProbe {
        name: engine.display_name().to_string(),
        path: engine.executable().to_path_buf(),
    })
}

/// 按「配置路径 → `XQ_PIKAFISH_BIN` → 程序同目录 `engine/pikafish` → `PATH`」定位。
fn resolve_executable(config: &PikafishConfig) -> Result<PathBuf, EngineError> {
    if let Some(path) = &config.path {
        return ensure_file(path.clone());
    }
    if let Some(path) = env::var_os("XQ_PIKAFISH_BIN") {
        return ensure_file(PathBuf::from(path));
    }
    if let Some(path) = find_bundled() {
        return Ok(path);
    }
    if let Some(path) = find_on_path() {
        return Ok(path);
    }
    Err(EngineError::Backend(
        "未找到 Pikafish 可执行文件：请配置 PikafishConfig::path、设置环境变量 \
         XQ_PIKAFISH_BIN，或将引擎放到程序同目录的 engine/pikafish/ 下，\
         或把 pikafish 加入 PATH"
            .to_string(),
    ))
}

/// 在程序自身所在目录及其上级查找随应用分发的 `engine/pikafish/` 引擎。
///
/// 依次覆盖：安装布局（exe 同级 `engine/pikafish`）、`cargo run`/测试布局
/// （`target/debug/deps` 向上 3 层即工作区根），以及当前工作目录向上 2 层。
fn find_bundled() -> Option<PathBuf> {
    let names: &[&str] = if cfg!(windows) {
        &[
            "pikafish.exe",
            "pikafish",
            "Pikafish-Windows-x86-64-universal.exe",
        ]
    } else {
        &["pikafish", "pikafish.exe"]
    };
    let mut roots = Vec::new();
    if let Ok(exe) = env::current_exe() {
        let mut dir = exe.parent();
        for _ in 0..4 {
            let Some(current) = dir else { break };
            roots.push(current.to_path_buf());
            dir = current.parent();
        }
    }
    if let Ok(cwd) = env::current_dir() {
        let mut dir = Some(cwd.as_path());
        for _ in 0..3 {
            let Some(current) = dir else { break };
            roots.push(current.to_path_buf());
            dir = current.parent();
        }
    }
    roots.into_iter().find_map(|root| {
        let folder = root.join("engine").join("pikafish");
        names
            .iter()
            .map(|name| folder.join(name))
            .find(|p| p.is_file())
    })
}

/// 校验路径指向真实文件，并返回可读错误。
fn ensure_file(path: PathBuf) -> Result<PathBuf, EngineError> {
    if path.is_file() {
        Ok(path)
    } else {
        Err(EngineError::Backend(format!(
            "Pikafish 可执行文件 `{}` 不存在或不是文件",
            path.display()
        )))
    }
}

/// 在 `PATH` 中查找 `pikafish`，Windows 下同时尝试 `.exe`。
fn find_on_path() -> Option<PathBuf> {
    let names: &[&str] = if cfg!(windows) {
        &["pikafish.exe", "pikafish"]
    } else {
        &["pikafish", "pikafish.exe"]
    };
    let path = env::var_os("PATH")?;
    env::split_paths(&path)
        .flat_map(|dir| names.iter().map(move |name| dir.join(name)))
        .find(|candidate| candidate.is_file())
}

/// 解析 NNUE 权重：优先 `XQ_PIKAFISH_NNUE`，其次可执行文件所在目录。
fn resolve_nnue(executable: &Path) -> Option<PathBuf> {
    let explicit = env::var_os("XQ_PIKAFISH_NNUE")
        .map(PathBuf::from)
        .filter(|path| path.is_file());
    pick_nnue(explicit, executable.parent())
}

/// 从显式路径或目录中挑选权重文件：优先 `pikafish.nnue`，其次目录内唯一的 `.nnue`。
fn pick_nnue(explicit: Option<PathBuf>, dir: Option<&Path>) -> Option<PathBuf> {
    if explicit.is_some() {
        return explicit;
    }
    let dir = dir?;
    let preferred = dir.join("pikafish.nnue");
    if preferred.is_file() {
        return Some(preferred);
    }
    let mut candidates = std::fs::read_dir(dir)
        .ok()?
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("nnue"))
        });
    let first = candidates.next()?;
    // 多个候选时无法判断哪个才是配套权重，宁可不设置而沿用引擎默认值。
    if candidates.next().is_some() {
        return None;
    }
    Some(first)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = env::temp_dir().join(format!("xq-nnue-{}-{tag}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("创建临时目录");
        dir
    }

    #[test]
    fn pick_nnue_prefers_explicit_then_default_name() {
        let dir = temp_dir("prefer");
        let other = dir.join("other.nnue");
        std::fs::write(&other, b"x").expect("写入测试权重");
        assert_eq!(pick_nnue(None, Some(&dir)), Some(other));

        let preferred = dir.join("pikafish.nnue");
        std::fs::write(&preferred, b"x").expect("写入测试权重");
        assert_eq!(pick_nnue(None, Some(&dir)), Some(preferred.clone()));
        assert_eq!(
            pick_nnue(Some(preferred.clone()), Some(&dir)),
            Some(preferred)
        );

        std::fs::remove_dir_all(&dir).expect("清理临时目录");
    }

    #[test]
    fn pick_nnue_ignores_ambiguous_directory() {
        let dir = temp_dir("ambiguous");
        std::fs::write(dir.join("a.nnue"), b"x").expect("写入测试权重");
        std::fs::write(dir.join("b.nnue"), b"x").expect("写入测试权重");
        assert_eq!(pick_nnue(None, Some(&dir)), None);
        std::fs::remove_dir_all(&dir).expect("清理临时目录");
    }
}
