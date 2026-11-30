//! 测试辅助：临时目录、假引擎与无头渲染。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use egui::{Key, Rect};
use xq_core::{Color, Move, Position, Square};
use xq_play::{
    AiWorker, Engine, EngineError, Message, OnlineEvent, OnlineRole, Play, Score, SearchLimits,
    StrengthLevel,
};

use crate::app::{Mode, XiangqiApp, local_play};
use crate::theme::Theme;
use crate::views::panels;

/// 测试最长等待时间，防止通道异常时永久卡死。
///
/// 提示与评估可能触发真实 Pikafish 握手（超时 3s），并行测试时留出足够余量。
pub(crate) const WAIT: Duration = Duration::from_secs(8);

/// 测试临时目录的序号，保证并行测试互不干扰。
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// 进程唯一的临时目录，析构时 best-effort 清理。
pub(crate) struct TempDir(PathBuf);

impl TempDir {
    pub(crate) fn new() -> Self {
        let unique = format!(
            "xq-gui-puzzle-{}-{}",
            std::process::id(),
            TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
        );
        let path = std::env::temp_dir().join(unique);
        fs::create_dir_all(&path).expect("创建临时目录");
        TempDir(path)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }

    pub(crate) fn progress_path(&self) -> PathBuf {
        self.0.join("puzzles_progress.json")
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// 可注入的假引擎：先通知「已开始」，再等待测试放行结果。
struct FakeEngine {
    started: Sender<()>,
    permits: Receiver<Result<Move, EngineError>>,
}

impl Engine for FakeEngine {
    fn name(&self) -> &'static str {
        "fake"
    }

    fn best_move(
        &mut self,
        _position: &Position,
        _limits: SearchLimits,
    ) -> Result<Move, EngineError> {
        if self.started.send(()).is_err() {
            return Err(EngineError::Backend("测试已结束".to_string()));
        }
        match self.permits.recv() {
            Ok(result) => result,
            Err(_) => Err(EngineError::Backend("测试未放行".to_string())),
        }
    }
}

pub(crate) struct AiFixture {
    pub(crate) app: XiangqiApp,
    pub(crate) permit: Sender<Result<Move, EngineError>>,
    pub(crate) started: Receiver<()>,
}

/// 独立的人机假引擎，供恢复流程测试注入。
pub(crate) struct FakeWorker {
    pub(crate) worker: AiWorker,
    pub(crate) permit: Sender<Result<Move, EngineError>>,
    pub(crate) started: Receiver<()>,
}

/// 创建不会访问真实 Pikafish 的假引擎 Worker。
pub(crate) fn fake_worker(level: StrengthLevel) -> FakeWorker {
    let (permit, permits) = channel();
    let (started, started_rx) = channel();
    FakeWorker {
        worker: AiWorker::with_engine_strength(Box::new(FakeEngine { started, permits }), level),
        permit,
        started: started_rx,
    }
}

pub(crate) fn ai_fixture(ai_color: Color) -> AiFixture {
    let (permit, permits) = channel();
    let (started, started_rx) = channel();
    let worker = AiWorker::with_engine_strength(
        Box::new(FakeEngine { started, permits }),
        StrengthLevel::L3,
    );
    let play =
        Play::new_with_worker(Position::startpos(), ai_color, None, worker).expect("创建人机对局");
    AiFixture {
        app: XiangqiApp::from_play(play, Mode::Ai),
        permit,
        started: started_rx,
    }
}

/// 声明自身进程已退出的假引擎，用于验证连接标签的实时刷新。
struct DeadEngine;

impl Engine for DeadEngine {
    fn name(&self) -> &'static str {
        "dead"
    }

    fn best_move(
        &mut self,
        _position: &Position,
        _limits: SearchLimits,
    ) -> Result<Move, EngineError> {
        Err(EngineError::Backend("引擎进程已退出".to_string()))
    }

    fn is_alive(&mut self) -> bool {
        false
    }
}

/// 构造引擎进程已退出的人机应用，并把连接标签预置为「已连接」，
/// 用于验证界面能在一个健康检查周期内改回「未连接」。
pub(crate) fn dead_engine_app() -> XiangqiApp {
    let worker = AiWorker::with_engine_strength(Box::new(DeadEngine), StrengthLevel::L3);
    let play = Play::new_with_worker(Position::startpos(), Color::Black, None, worker)
        .expect("创建人机对局");
    let mut app = XiangqiApp::from_play(play, Mode::Ai);
    app.engine_ready = true;
    app.engine_status = "已连接：测试引擎".to_string();
    app
}

pub(crate) fn app() -> XiangqiApp {
    XiangqiApp::from_play(local_play(Position::startpos()), Mode::Local)
}

/// 返回首个合法着法并报告固定评估分的假引擎。
struct ScoreEngine {
    score: i32,
}

impl Engine for ScoreEngine {
    fn name(&self) -> &'static str {
        "score-support"
    }

    fn best_move(
        &mut self,
        position: &Position,
        _limits: SearchLimits,
    ) -> Result<Move, EngineError> {
        position
            .legal_moves()
            .first()
            .copied()
            .ok_or(EngineError::NoLegalMove)
    }

    fn last_score(&self) -> Option<Score> {
        Some(Score::Cp(self.score))
    }
}

/// 本地应用，注入会立即返回固定评估分的假引擎。
pub(crate) fn app_with_eval(score: i32) -> XiangqiApp {
    let mut app = app();
    app.game.set_hint_engine(Box::new(ScoreEngine { score }));
    app
}

/// 以给定模式构造一个起始局面的门面应用。
pub(crate) fn app_with_mode(mode: Mode) -> XiangqiApp {
    XiangqiApp::from_play(local_play(Position::startpos()), mode)
}

pub(crate) fn square(text: &str) -> Square {
    text.parse().expect("测试坐标合法")
}

pub(crate) fn first_legal(position: Position) -> Move {
    position.legal_moves()[0]
}

/// 用 egui 无头上下文渲染一帧。
pub(crate) fn render(app: &mut XiangqiApp, width: f32, height: f32) -> egui::FullOutput {
    let ctx = egui::Context::default();
    let input = egui::RawInput {
        screen_rect: Some(Rect::from_min_size(
            egui::pos2(0.0, 0.0),
            egui::vec2(width, height),
        )),
        ..Default::default()
    };
    let mut output = ctx.run_pass(input, |ctx| app.ui(ctx));
    // 无头测试不消费纹理增量；显式清空以避免 epaint 在析构时 panic。
    output.textures_delta.clear();
    output
}

pub(crate) fn press(app: &mut XiangqiApp, key: Key) {
    assert!(!app.handle_key(key), "该按键不应退出程序");
}

pub(crate) fn move_cursor_to(app: &mut XiangqiApp, file: u8, rank: u8) {
    while app.cursor.file > file {
        press(app, Key::ArrowLeft);
    }
    while app.cursor.file < file {
        press(app, Key::ArrowRight);
    }
    while app.cursor.rank > rank {
        press(app, Key::ArrowDown);
    }
    while app.cursor.rank < rank {
        press(app, Key::ArrowUp);
    }
}

pub(crate) fn wait_started(started: &Receiver<()>) {
    started.recv_timeout(WAIT).expect("引擎应开始思考");
}

pub(crate) fn release(
    permit: &Sender<Result<Move, EngineError>>,
    result: Result<Move, EngineError>,
) {
    permit.send(result).expect("测试应能放行引擎");
}

/// 轮询一帧的 AI 处理逻辑。
pub(crate) fn poll_once(app: &mut XiangqiApp) {
    let ctx = egui::Context::default();
    app.poll_ai(&ctx);
}

/// 反复轮询直到条件成立或超时。
pub(crate) fn poll_until(app: &mut XiangqiApp, predicate: impl Fn(&XiangqiApp) -> bool) -> bool {
    let deadline = Instant::now() + WAIT;
    while Instant::now() < deadline {
        poll_once(app);
        if predicate(app) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    false
}

/// 递归收集一帧中的文本图元，供无头渲染断言使用。
pub(crate) fn shape_text(shape: &egui::Shape, out: &mut String) {
    match shape {
        egui::Shape::Text(text) => {
            out.push_str(text.galley.text());
            out.push('\n');
        }
        egui::Shape::Vec(shapes) => {
            for shape in shapes {
                shape_text(shape, out);
            }
        }
        _ => {}
    }
}

pub(crate) fn rendered_text(output: &egui::FullOutput) -> String {
    let mut text = String::new();
    for clipped in &output.shapes {
        shape_text(&clipped.shape, &mut text);
    }
    text
}

/// 单独渲染右侧信息面板，避免整体布局把面板裁到可视区外而漏掉文本。
pub(crate) fn render_panel_text(app: &mut XiangqiApp, width: f32, height: f32) -> String {
    let theme = Theme::by_kind(app.theme_kind);
    let ctx = egui::Context::default();
    let input = egui::RawInput {
        screen_rect: Some(Rect::from_min_size(
            egui::pos2(0.0, 0.0),
            egui::vec2(width, height),
        )),
        ..Default::default()
    };
    let mut output = ctx.run_pass(input, |ctx| {
        ctx.root_ui(|ui| {
            ui.set_width(320.0);
            panels::draw_panel(app, ui, &theme);
        });
    });
    output.textures_delta.clear();
    rendered_text(&output)
}

/// 单独渲染联机面板，避免整体布局把面板裁到可视区外而漏掉文本。
pub(crate) fn render_online_panel_text(app: &mut XiangqiApp, width: f32, height: f32) -> String {
    let theme = Theme::by_kind(app.theme_kind);
    let ctx = egui::Context::default();
    let input = egui::RawInput {
        screen_rect: Some(Rect::from_min_size(
            egui::pos2(0.0, 0.0),
            egui::vec2(width, height),
        )),
        ..Default::default()
    };
    let mut output = ctx.run_pass(input, |ctx| {
        ctx.root_ui(|ui| {
            ui.set_width(width);
            panels::draw_online_panel(app, ui, &theme);
        });
    });
    output.textures_delta.clear();
    rendered_text(&output)
}

/// 构造注入了临时进度路径的残局应用，并选中第一道内置题。
pub(crate) fn puzzle_app(temp: &TempDir) -> XiangqiApp {
    let mut app = XiangqiApp::new_puzzle(Some(temp.progress_path()));
    app.set_progress_path(Some(temp.progress_path()));
    assert!(app.select_puzzle(0), "应能选中第一道内置题");
    app
}

/// 请求一次提示并解析出建议着法。
pub(crate) fn hinted_move(app: &mut XiangqiApp) -> Move {
    app.show_hint();
    let text = app.puzzle_hint.as_deref().expect("应给出提示");
    let rest = text.strip_prefix("提示：").expect("提示格式");
    let (from, to) = rest.split_once('→').expect("提示应含箭头");
    Move::new(
        from.trim().parse().expect("起点合法"),
        to.trim().parse().expect("终点合法"),
    )
}

/// 按提示依次落子，直到当前残局解出。
pub(crate) fn solve_current_puzzle(app: &mut XiangqiApp) {
    let _ = render(app, 1200.0, 800.0);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !app.puzzle_solved() {
        let before = app.ply();
        let mv = hinted_move(app);
        assert!(app.click_at(app.square_center(mv.from)), "应命中起点");
        assert!(app.click_at(app.square_center(mv.to)), "应命中终点");
        assert!(app.ply() > before || app.puzzle_solved(), "提示着法应落地");
        assert!(Instant::now() < deadline, "解残局超时");
    }
}

/// 构造注入了事件与出站通道的联机应用，避免启动任何网络线程。
pub(crate) fn online_app(
    role: OnlineRole,
    my_color: Color,
) -> (XiangqiApp, Sender<OnlineEvent>, Receiver<Message>) {
    let (event_tx, event_rx) = channel();
    let (outbox_tx, outbox_rx) = channel();
    let play = Play::online_with_channels(role, my_color, event_rx, outbox_tx);
    let mut app = app_with_mode(Mode::Lan);
    app.game = play;
    (app, event_tx, outbox_rx)
}
