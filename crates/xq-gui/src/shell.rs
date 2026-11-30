//! 应用外壳：整窗布局、面板编排与全局快捷键。

use egui::{Sense, ViewportCommand};

use crate::app::{Mode, XiangqiApp};
use crate::input;
use crate::theme::{DesignTokens, Theme};
use crate::views;

/// 窗口小于该尺寸时降级为提示文本，避免棋盘挤压到无法操作。
const MIN_WIDTH: f32 = 480.0;
/// 见 [`MIN_WIDTH`]。
const MIN_HEIGHT: f32 = 360.0;
/// 侧栏允许的最窄宽度。
const PANEL_MIN_WIDTH: f32 = 220.0;
/// 侧栏允许的最宽宽度。
const PANEL_MAX_WIDTH: f32 = 320.0;
/// 侧栏约占可用宽度的比例。
const PANEL_WIDTH_RATIO: f32 = 0.32;

/// 主区域水平分配的结果。
#[derive(Clone, Copy, Debug)]
struct LayoutMetrics {
    /// 右侧面板宽度。
    panel_width: f32,
    /// 棋盘可用宽度。
    board_width: f32,
}

/// 在给定可用宽度下分配侧栏与棋盘。
///
/// 预留 `3 × space_sm` 给「棋盘—分隔线—面板」两侧的间距与分隔线本身，
/// 保证 `panel_width + board_width + 预留` 不超过可用宽度。
fn layout_metrics(available: egui::Vec2, tokens: &DesignTokens) -> LayoutMetrics {
    let reserved = tokens.space_sm * 3.0;
    let desired_panel = (available.x * PANEL_WIDTH_RATIO).clamp(PANEL_MIN_WIDTH, PANEL_MAX_WIDTH);
    let panel_width = desired_panel.min((available.x - reserved).max(0.0));
    let board_width = (available.x - panel_width - reserved).max(0.0);
    LayoutMetrics {
        panel_width,
        board_width,
    }
}

/// 棋局快捷键当前是否应生效（仅测试直接验证门控语义）。
#[cfg(test)]
pub(crate) const fn should_handle_shortcuts(
    text_focus: bool,
    widget_focus: bool,
    popup_open: bool,
    modal: bool,
    escaped_focus: bool,
) -> bool {
    !text_focus && !widget_focus && !popup_open && !modal && !escaped_focus
}

/// 读取本帧按键并交给 [`XiangqiApp::handle_key`]。
pub(crate) fn process_keys(app: &mut XiangqiApp, ctx: &egui::Context) {
    // 记录上一帧焦点状态：egui 在 begin_pass 里就会因 Esc 释放焦点，
    // 因此必须提前保存，才能区分「Esc 释放焦点」与「Esc 退出」。
    let focus_now = ctx.memory(|memory| memory.focused().is_some());
    let focus_was = std::mem::replace(&mut app.widget_focus_last_frame, focus_now);

    // 文本输入聚焦时完全让位，避免在路径/棋谱里打字触发悔棋或退出。
    if ctx.egui_wants_keyboard_input() {
        return;
    }
    if app.pending_action.is_some() {
        // 确认框是模态的：这里只拦 Esc；Enter/空格由 egui 交给当前焦点按钮，
        // 「取消」默认获得焦点，避免误确认。
        if ctx.input(|input| input.key_pressed(egui::Key::Escape)) {
            app.cancel_confirm();
        }
        return;
    }
    // 下拉框/右键菜单打开时，Esc 或方向键属于弹层；若继续处理，Esc 会退出程序。
    if ctx.any_popup_open() {
        return;
    }
    // 通过 Tab 获得焦点的按钮/下拉框等控件拥有本帧的 Enter、空格与方向键；
    // 若不拦截，回车会同时激活控件并让棋盘选子。
    if focus_now {
        return;
    }
    // 本帧 Esc 只是让控件释放焦点时，不再执行清选择或退出。
    if focus_was && ctx.input(|input| input.key_pressed(egui::Key::Escape)) {
        return;
    }
    let mut quit = false;
    for key in input::KEYS {
        if ctx.input(|input| input.key_pressed(key)) && app.handle_key(key) {
            quit = true;
        }
    }
    if quit {
        ctx.send_viewport_cmd(ViewportCommand::Close);
    }
}

/// 棋盘的无障碍名称：状态、局面摘要与最近一手中文记谱。
fn board_label(app: &mut XiangqiApp) -> String {
    let mut label = format!(
        "中国象棋棋盘；{}；{}",
        crate::labels::status_text(app.status()),
        crate::labels::board_summary(app.position()),
    );
    if let Some(note) = app.last_move_notation() {
        label.push_str("；上一步：");
        label.push_str(&note);
    }
    label
}

/// 绘制整个窗口：棋盘、右侧面板与棋谱窗口。
pub(crate) fn draw(app: &mut XiangqiApp, ui: &mut egui::Ui) {
    let theme = Theme::by_kind(app.theme_kind);
    let mut style = ui.style().as_ref().clone();
    theme.apply_visuals(&mut style.visuals);
    // 弹窗与菜单通过 Context 取全局样式；同时覆盖深/浅两套，避免跟随系统主题。
    for egui_theme in [egui::Theme::Dark, egui::Theme::Light] {
        ui.ctx().set_style_of(egui_theme, style.clone());
    }
    ui.set_style(style);
    let tokens = theme.tokens;
    let frame = egui::Frame::NONE
        .fill(theme.panel_bg)
        .inner_margin(egui::Margin::same(tokens.space_md as i8));
    egui::CentralPanel::default_margins()
        .frame(frame)
        .show(ui, |ui| {
            ui.visuals_mut().override_text_color = Some(theme.text);
            ui.spacing_mut().item_spacing = egui::vec2(tokens.space_sm, tokens.space_sm);
            // 确认框打开时禁用背景：否则 Tab 仍能聚焦背景按钮并回车触发，
            // 与「模态」语义不符。禁用后控件同时退出无障碍焦点序列。
            if app.pending_action.is_some() {
                ui.disable();
            }
            let window_size = ui.ctx().viewport_rect().size();
            let size = ui.available_size();
            if window_size.x < MIN_WIDTH || window_size.y < MIN_HEIGHT {
                ui.centered_and_justified(|ui| {
                    ui.label("窗口过小，请放大窗口后继续对弈");
                });
                return;
            }
            if app.mode == Mode::Lan && !app.is_online() {
                views::panels::draw_lan_setup(app, ui, &theme);
                return;
            }

            let metrics = layout_metrics(size, &tokens);
            ui.horizontal_top(|ui| {
                // 棋盘是不可聚焦的点击区域：Tab 焦点只落在按钮/输入框上，
                // 方向键始终由棋盘光标消费，不会去驱动 egui 的空间焦点导航。
                let (response, painter) = ui.allocate_painter(
                    egui::vec2(metrics.board_width, size.y),
                    Sense::CLICK | Sense::DRAG,
                );
                let board_label = board_label(app);
                response.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::Role::Canvas, true, board_label.clone())
                });

                let board_area = response.rect;
                let board_rect = views::board::compute_board_rect(board_area);
                app.board_rect = board_rect;
                let geometry =
                    crate::board::BoardGeometry::new_flipped(board_rect, app.board_flipped);

                // 拖拽起点只接受己方棋子；不接受时不进入拖拽，避免误拖对手棋子。
                if response.drag_started_by(egui::PointerButton::Primary)
                    && let Some(pos) = response.interact_pointer_pos()
                    && let Some(square) = geometry.hit_test(pos)
                    && app.drag_start(square)
                {
                    app.drag_source = Some(square);
                    app.drag_pointer = Some(pos);
                }
                if response.dragged_by(egui::PointerButton::Primary) {
                    app.drag_pointer = response.interact_pointer_pos();
                }

                views::board::paint_board(app, &painter, board_area, &theme);

                if response.drag_stopped() {
                    if let Some(from) = app.drag_source.take()
                        && let Some(pos) = response.interact_pointer_pos()
                        && let Some(to) = geometry.hit_test(pos)
                    {
                        app.drag_drop(from, to);
                    }
                    app.drag_pointer = None;
                }

                if response.clicked()
                    && let Some(pos) = response.interact_pointer_pos()
                {
                    app.click_at(pos);
                }
                // 右键取消选中，避免误点后必须再点空位。
                if response.secondary_clicked() {
                    app.clear_selection();
                }

                ui.separator();
                ui.vertical(|ui| {
                    ui.set_width(metrics.panel_width);
                    if app.mode == Mode::Puzzle {
                        views::panels::draw_puzzle_panel(app, ui, &theme);
                    } else if app.mode == Mode::Lan {
                        views::panels::draw_online_panel(app, ui, &theme);
                    } else {
                        views::panels::draw_panel(app, ui, &theme);
                    }
                });
            });
        });

    views::panels::draw_record_window(app, ui, &theme);
    views::panels::draw_board_editor(app, ui, &theme);
    views::panels::draw_confirm_dialog(app, ui);
}

#[cfg(test)]
mod tests {
    use crate::test_support::{app, render, rendered_text};
    use crate::theme::ThemeKind;

    use super::*;

    #[test]
    fn board_exposes_accessible_label() {
        let mut app = app();
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let mut found = false;
        for _ in 0..2 {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1180.0, 760.0),
                )),
                ..Default::default()
            };
            let mut output = ctx.run_pass(input, |ctx| app.ui(ctx));
            output.textures_delta.clear();
            if let Some(update) = &output.platform_output.accesskit_update {
                found = update.nodes.iter().any(|(_, node)| {
                    node.label().is_some_and(|text| {
                        text.starts_with("中国象棋棋盘") && text.contains("轮到红方行棋")
                    })
                });
                if found {
                    break;
                }
            }
        }
        assert!(found, "棋盘应在无障碍树中暴露可读名称");
    }

    #[test]
    fn board_label_announces_last_move_in_chinese_notation() {
        let mut app = app();
        let _ = render(&mut app, 1180.0, 760.0);
        let mv = crate::test_support::first_legal(app.position());
        assert!(app.click_at(app.square_center(mv.from)), "应命中起点");
        assert!(app.click_at(app.square_center(mv.to)), "应命中终点");
        assert_eq!(app.ply(), 1, "应已落下一手");

        let label = board_label(&mut app);
        assert!(label.contains("轮到黑方行棋"), "{label}");
        let note = label
            .split("上一步：")
            .nth(1)
            .expect("棋盘名称应包含最近一手");
        assert!(
            !note.chars().any(|c| c.is_ascii_alphabetic()),
            "最近一手应使用中文记谱而非坐标串：{label}"
        );
    }

    #[test]
    fn confirm_dialog_disables_background_controls() {
        let mut app = app();
        app.request_confirm(crate::actions::PendingAction::Restart);
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let mut start_disabled = None;
        let mut cancel_disabled = None;
        for _ in 0..3 {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1180.0, 760.0),
                )),
                ..Default::default()
            };
            let mut output = ctx.run_pass(input, |ctx| app.ui(ctx));
            output.textures_delta.clear();
            if let Some(update) = &output.platform_output.accesskit_update {
                for (_, node) in &update.nodes {
                    match node.label() {
                        Some("开始") => start_disabled = Some(node.is_disabled()),
                        Some("取消") => cancel_disabled = Some(node.is_disabled()),
                        _ => {}
                    }
                }
            }
            if start_disabled.is_some() && cancel_disabled.is_some() {
                break;
            }
        }
        assert_eq!(
            start_disabled,
            Some(true),
            "确认框打开时背景「开始」应禁用，Tab/回车不能触发背景操作"
        );
        assert_eq!(
            cancel_disabled,
            Some(false),
            "确认框自身的「取消」必须保持可用，否则用户无法退出模态"
        );
    }

    #[test]
    fn tab_focus_reaches_multiple_panel_controls() {
        let ctx = egui::Context::default();
        let mut app = app();
        let mut seen = std::collections::HashSet::new();
        for _ in 0..40 {
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1180.0, 760.0),
                )),
                events: vec![egui::Event::Key {
                    key: egui::Key::Tab,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::default(),
                }],
                ..Default::default()
            };
            let mut output = ctx.run_pass(raw, |ctx| app.ui(ctx));
            output.textures_delta.clear();
            if let Some(id) = ctx.memory(|memory| memory.focused()) {
                seen.insert(id);
            }
        }
        // Tab 应能依次走到面板上的多个控件；若全部控件失去可聚焦性，这里会退化。
        assert!(
            seen.len() >= 6,
            "Tab 焦点只到达 {} 个控件，键盘遍历可能失效",
            seen.len()
        );
    }

    #[test]
    fn tab_focus_cycles_back_to_first_control() {
        let ctx = egui::Context::default();
        let mut app = app();
        let mut order: Vec<egui::Id> = Vec::new();
        let mut wrapped = false;
        for _ in 0..140 {
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1180.0, 760.0),
                )),
                events: vec![egui::Event::Key {
                    key: egui::Key::Tab,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::default(),
                }],
                ..Default::default()
            };
            let mut output = ctx.run_pass(raw, |ctx| app.ui(ctx));
            output.textures_delta.clear();
            if let Some(id) = ctx.memory(|memory| memory.focused())
                && order.last() != Some(&id)
            {
                if !order.is_empty() && id == order[0] {
                    wrapped = true;
                    break;
                }
                order.push(id);
            }
        }
        assert!(
            wrapped,
            "Tab 焦点应循环回到起始控件，而不是卡住；已访问 {} 个控件",
            order.len()
        );
        assert!(order.len() >= 8, "Tab 顺序覆盖的控件过少：{}", order.len());
    }

    #[test]
    fn shortcuts_are_disabled_by_text_focus_and_modal() {
        assert!(should_handle_shortcuts(false, false, false, false, false));
        assert!(
            !should_handle_shortcuts(true, false, false, false, false),
            "文本输入聚焦时不应处理棋局快捷键"
        );
        assert!(
            !should_handle_shortcuts(false, true, false, false, false),
            "Tab 焦点在控件上时不应处理棋局快捷键"
        );
        assert!(
            !should_handle_shortcuts(false, false, true, false, false),
            "下拉框/菜单打开时不应处理棋局快捷键"
        );
        assert!(
            !should_handle_shortcuts(false, false, false, true, false),
            "确认框显示时不应处理棋局快捷键"
        );
        assert!(
            !should_handle_shortcuts(false, false, false, false, true),
            "Esc 仅用于释放焦点时不应处理棋局快捷键"
        );
        assert!(!should_handle_shortcuts(true, true, true, true, true));
    }

    #[test]
    fn escape_that_releases_focus_does_not_clear_selection() {
        let ctx = egui::Context::default();
        let mut app = app();
        crate::test_support::move_cursor_to(&mut app, 0, 3);
        crate::test_support::press(&mut app, egui::Key::Enter);
        assert!(app.selected().is_some(), "应已选中红兵");

        let raw = egui::RawInput {
            events: vec![egui::Event::Key {
                key: egui::Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::default(),
            }],
            ..Default::default()
        };
        // 上一帧控件持有焦点；本帧 egui 会先用 Esc 释放焦点，不应顺带取消选择。
        app.widget_focus_last_frame = true;
        let mut output = ctx.run_pass(raw, |ctx| process_keys(&mut app, ctx));
        output.textures_delta.clear();
        assert!(app.selected().is_some(), "Esc 释放焦点时不应取消选择");

        // 没有焦点时，Esc 仍保持原有的取消选择语义。
        let raw = egui::RawInput {
            events: vec![egui::Event::Key {
                key: egui::Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::default(),
            }],
            ..Default::default()
        };
        app.widget_focus_last_frame = false;
        let mut output = ctx.run_pass(raw, |ctx| process_keys(&mut app, ctx));
        output.textures_delta.clear();
        assert_eq!(app.selected(), None, "无焦点时 Esc 应取消选择");
    }

    #[test]
    fn focused_widget_blocks_board_enter() {
        let ctx = egui::Context::default();
        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(800.0, 600.0),
            )),
            events: vec![egui::Event::Key {
                key: egui::Key::Enter,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::default(),
            }],
            ..Default::default()
        };
        let mut app = app();
        crate::test_support::move_cursor_to(&mut app, 0, 3);
        let mut output = ctx.run_pass(raw, |ctx| {
            // 模拟 Tab 把焦点落在按钮上；此时回车应激活按钮而不是棋盘选子。
            let id = egui::Id::unique("focused-button");
            ctx.memory_mut(|memory| memory.request_focus(id));
            process_keys(&mut app, ctx);
        });
        output.textures_delta.clear();
        assert_eq!(app.selected(), None, "焦点在控件上时回车不应操作棋盘");
    }

    #[test]
    fn layout_metrics_never_exceed_available_width() {
        let tokens = Theme::by_kind(ThemeKind::Wood).tokens;
        for width in [1280.0, 1024.0, 800.0, 640.0, 480.0, 360.0, 320.0] {
            for height in [600.0, 640.0, 800.0] {
                let metrics = layout_metrics(egui::vec2(width, height), &tokens);
                let used = metrics.panel_width + metrics.board_width + tokens.space_sm * 3.0;
                assert!(
                    used <= width + 0.01,
                    "{width}×{height} 布局超宽：{metrics:?}"
                );
                assert!(metrics.board_width > 0.0, "{width}×{height} 棋盘宽度应为正");
                assert!(metrics.panel_width > 0.0, "{width}×{height} 面板宽度应为正");

                let area = egui::Rect::from_min_size(
                    egui::pos2(0.0, 0.0),
                    egui::vec2(metrics.board_width, height),
                );
                let board = views::board::compute_board_rect(area);
                assert!(
                    area.contains_rect(board),
                    "{width}×{height} 的棋盘网格超出棋盘区域：{board:?}"
                );
            }
        }
    }

    #[test]
    fn paused_banner_stays_inside_narrow_window() {
        // 引擎连续失败会显示较长的暂停横幅；640×480 是允许的最小窗口，
        // 横幅与顶部错误消息都必须换行而不是越界。
        use crate::test_support::{
            AiFixture, ai_fixture, first_legal, poll_once, release, wait_started,
        };
        use xq_play::EngineError;

        let AiFixture {
            mut app,
            permit,
            started,
        } = ai_fixture(xq_core::Color::Black);
        let human = first_legal(app.position());
        app.play_move(human.from, human.to);
        wait_started(&started);
        for _ in 0..3 {
            release(
                &permit,
                Err(EngineError::Backend("引擎进程已退出".to_string())),
            );
            poll_once(&mut app);
            if app.ai_paused() {
                break;
            }
            wait_started(&started);
        }
        assert!(app.ai_paused(), "连续失败后应进入暂停态");

        let output = render_with_ppp(&mut app, 640.0, 480.0, 1.5);
        let banner = "引擎异常：对局已暂停，可重连、更换引擎或认输";
        let bounds = find_text_bounds(&output, banner).expect("应渲染暂停横幅");
        assert!(
            bounds.right() <= 640.0 + 0.5,
            "640×480 下暂停横幅应完整可见，实际右缘 {:.1}",
            bounds.right()
        );

        let message = app.message().expect("失败后应有状态消息").to_string();
        let message_bounds = find_text_bounds(&output, &message).expect("应渲染状态消息");
        assert!(
            message_bounds.right() <= 640.0 + 0.5,
            "640×480 下错误消息应完整可见，实际右缘 {:.1}",
            message_bounds.right()
        );
    }

    #[test]
    fn narrow_window_volume_label_stays_inside() {
        // 640×480 是允许的最小窗口；150% 缩放下「音量」曾与滑杆同排被右缘裁切。
        let mut app = app();
        let output = render_with_ppp(&mut app, 640.0, 480.0, 1.5);
        let bounds = find_text_bounds(&output, "音量").expect("应渲染音量标签");
        assert!(
            bounds.right() <= 640.0 + 0.5,
            "640×480 下「音量」应完整可见，实际右缘 {:.1}",
            bounds.right()
        );
    }

    #[test]
    fn board_coordinates_can_be_hidden() {
        let mut app = app();
        let text = rendered_text(&render(&mut app, 1200.0, 800.0));
        assert!(text.lines().any(|line| line == "a"), "默认应绘制棋盘坐标");

        app.set_show_coords(false);
        let text = rendered_text(&render(&mut app, 1200.0, 800.0));
        assert!(
            !text
                .lines()
                .any(|line| { line.len() == 1 && line.chars().all(|c| c.is_ascii_alphanumeric()) }),
            "关闭坐标后不应再绘制单字符坐标：{text}"
        );
    }

    #[test]
    fn board_editor_modal_renders_and_cancels() {
        let mut app = app();
        app.open_board_editor();
        let text = rendered_text(&render(&mut app, 1180.0, 760.0));
        assert!(text.contains("摆棋"), "应渲染摆棋弹窗：{text}");
        assert!(text.contains("开始对局"), "应渲染开局按钮：{text}");
        assert!(text.contains("载入当前局面"), "应能载入当前局面：{text}");

        app.cancel_board_editor();
        let text = rendered_text(&render(&mut app, 1180.0, 760.0));
        assert!(!text.contains("开始对局"), "取消后不应再渲染摆棋弹窗");
    }

    #[test]
    fn narrow_window_renders_hint_without_panicking() {
        let mut app = app();
        let output = render(&mut app, 360.0, 640.0);
        let text = rendered_text(&output);
        assert!(!output.shapes.is_empty(), "窄窗口也应产生图元");
        assert!(text.contains("窗口过小"), "窄窗口应给出放大提示：{text}");
    }

    #[test]
    fn supported_window_keeps_board_inside_and_in_ratio() {
        let mut app = app();
        for (width, height) in [(800.0, 600.0), (1200.0, 800.0)] {
            let _ = render(&mut app, width, height);
            let board = app.board_rect();
            assert!(board.width() > 0.0 && board.height() > 0.0);
            let window = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(width, height));
            assert!(
                window.contains_rect(board),
                "{width}×{height} 棋盘超出窗口：{board:?}"
            );
            let ratio = board.width() / board.height();
            assert!((ratio - 8.0 / 9.0).abs() < 0.01, "棋盘应保持 8:9：{ratio}");
        }
    }

    /// 用指定缩放因子渲染一帧，模拟真实 DPI 下的字体栅格化路径。
    ///
    /// egui 的 `set_pixels_per_point` 会在下一次 pass 才生效，并会用上一帧的
    /// 矩形换算缩放；因此先跑一帧预热，再用正常输入跑测量帧。
    fn render_with_ppp(
        app: &mut XiangqiApp,
        width: f32,
        height: f32,
        ppp: f32,
    ) -> egui::FullOutput {
        let ctx = egui::Context::default();
        // 加载与真实运行一致的中文字体；默认字体缺少汉字，会让布局宽度失真。
        let _ = crate::fonts::install_cjk_fonts(&ctx);
        ctx.set_pixels_per_point(ppp);
        let make_input = || egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::pos2(0.0, 0.0),
                egui::vec2(width, height),
            )),
            ..Default::default()
        };
        let mut warmup = ctx.run_pass(make_input(), |ctx| app.ui(ctx));
        warmup.textures_delta.clear();
        let mut output = ctx.run_pass(make_input(), |ctx| app.ui(ctx));
        output.textures_delta.clear();
        output
    }

    #[test]
    fn high_dpi_logical_sizes_keep_board_visible() {
        // 高 DPI 会缩小逻辑可用尺寸：200% + 1920×1080 ≈ 960×540，
        // 125% + 1366×768 ≈ 1093×614。布局与字体栅格化都必须在该约束下仍可用。
        for ppp in [1.0, 1.5, 2.0] {
            for (width, height) in [(960.0, 540.0), (1093.0, 614.0), (640.0, 480.0)] {
                for kind in ThemeKind::ALL {
                    let mut app = app();
                    app.set_theme(kind);
                    let output = render_with_ppp(&mut app, width, height, ppp);
                    assert!(
                        !output.shapes.is_empty(),
                        "{ppp}x {width}×{height} 应产生图元"
                    );
                    let board = app.board_rect();
                    let window =
                        egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(width, height));
                    assert!(
                        window.contains_rect(board),
                        "{ppp}x {width}×{height} 棋盘超出窗口：{board:?}"
                    );
                    let ratio = board.width() / board.height();
                    assert!(
                        (ratio - 8.0 / 9.0).abs() < 0.01,
                        "{ppp}x 棋盘应保持 8:9：{ratio}"
                    );
                    let mut violations = Vec::new();
                    for clipped in &output.shapes {
                        collect_horizontal_overflow(
                            &clipped.shape,
                            clipped.clip_rect,
                            &mut violations,
                        );
                    }
                    assert!(
                        violations.is_empty(),
                        "{ppp}x {width}×{height} 存在横向越界文字：{violations:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn text_is_not_clipped_horizontally_at_supported_sizes() {
        for (width, height) in [
            (640.0, 480.0),
            (800.0, 600.0),
            (992.0, 768.0),
            (1280.0, 800.0),
        ] {
            let mut app = app();
            let output = render_with_ppp(&mut app, width, height, 1.0);
            let mut violations = Vec::new();
            for clipped in &output.shapes {
                collect_horizontal_overflow(&clipped.shape, clipped.clip_rect, &mut violations);
            }
            assert!(
                violations.is_empty(),
                "{width}×{height} 存在横向越界文字：{violations:?}"
            );
        }
    }

    #[test]
    fn all_themes_render_cleanly_at_supported_sizes() {
        for kind in ThemeKind::ALL {
            for (width, height) in [(800.0, 600.0), (1280.0, 800.0)] {
                let mut app = app();
                app.set_theme(kind);
                let output = render(&mut app, width, height);
                let mut violations = Vec::new();
                for clipped in &output.shapes {
                    collect_horizontal_overflow(&clipped.shape, clipped.clip_rect, &mut violations);
                }
                assert!(
                    violations.is_empty(),
                    "{kind:?} 主题 {width}×{height} 存在越界文字：{violations:?}"
                );
                let text = rendered_text(&output);
                assert!(
                    text.contains("开始"),
                    "{kind:?} 主题 {width}×{height} 应渲染首屏主操作"
                );
            }
        }
    }

    #[test]
    fn start_button_is_visible_on_first_screen() {
        let mut app = app();
        let output = render(&mut app, 800.0, 600.0);
        let bounds = find_text_bounds(&output, "开始").expect("新对局面板应渲染「开始」按钮");
        assert!(
            bounds.bottom() <= 600.0,
            "「开始」应位于 800×600 首屏内，实际底边 {:.1}",
            bounds.bottom()
        );
    }

    #[test]
    fn speak_position_banner_is_visible_near_top() {
        // 真实桌面操作受安全策略限制，这里用无头渲染验证同一条链路：
        // 按 V → 写入提示区 → 局面文本出现在首屏面板顶部。
        let mut app = app();
        crate::test_support::press(&mut app, egui::Key::V);
        let expected = crate::labels::position_text(app.position());
        let output = render(&mut app, 1180.0, 760.0);
        let bounds = find_text_bounds(&output, &expected).expect("按 V 后应渲染局面文本");
        assert!(
            bounds.top() >= 0.0 && bounds.bottom() <= 760.0,
            "局面文本应位于窗口内：{bounds:?}"
        );
        assert!(
            bounds.top() < 400.0,
            "局面文本应靠近面板顶部，实际顶边 {:.1}",
            bounds.top()
        );
    }

    fn collect_horizontal_overflow(shape: &egui::Shape, clip: egui::Rect, out: &mut Vec<String>) {
        match shape {
            egui::Shape::Text(text) => {
                let bounds = egui::Rect::from_min_size(text.pos, text.galley.size());
                if bounds.right() > clip.right() + 0.5 {
                    out.push(format!(
                        "「{}」右缘 {:.1} 超出裁切 {:.1}",
                        text.galley.text(),
                        bounds.right(),
                        clip.right()
                    ));
                }
            }
            egui::Shape::Vec(shapes) => {
                for shape in shapes {
                    collect_horizontal_overflow(shape, clip, out);
                }
            }
            _ => {}
        }
    }

    fn find_text_bounds(output: &egui::FullOutput, needle: &str) -> Option<egui::Rect> {
        output
            .shapes
            .iter()
            .find_map(|clipped| find_shape_text_bounds(&clipped.shape, needle))
    }

    fn find_shape_text_bounds(shape: &egui::Shape, needle: &str) -> Option<egui::Rect> {
        match shape {
            egui::Shape::Text(text) if text.galley.text() == needle => {
                Some(egui::Rect::from_min_size(text.pos, text.galley.size()))
            }
            egui::Shape::Vec(shapes) => shapes
                .iter()
                .find_map(|shape| find_shape_text_bounds(shape, needle)),
            _ => None,
        }
    }
}
