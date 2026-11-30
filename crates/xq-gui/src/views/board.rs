//! 棋盘绘制：底色、格线、九宫、河界、坐标、棋子与各类高亮。

use egui::{Align2, CornerRadius, FontId, Rect, Stroke, StrokeKind};
use xq_core::{Color, Square};
use xq_play::EvalSnapshot;

use crate::app::XiangqiApp;
use crate::board::BoardGeometry;
use crate::labels::{eval_red_ratio, eval_text, red_perspective_score};
use crate::theme::Theme;

/// 绘制棋盘、坐标与棋子。
pub(crate) fn paint_board(app: &XiangqiApp, painter: &egui::Painter, area: Rect, theme: &Theme) {
    let tokens = &theme.tokens;
    painter.rect_filled(
        area,
        CornerRadius::same(tokens.radius_lg as u8),
        theme.board_bg,
    );

    let geometry = BoardGeometry::new_flipped(app.board_rect, app.board_flipped);
    let rect = geometry.rect();
    let cell = geometry.cell_size();
    let line = Stroke::new(tokens.grid_stroke, theme.grid_line);

    painter.rect_stroke(
        rect,
        CornerRadius::ZERO,
        Stroke::new(tokens.border_stroke, theme.board_border),
        StrokeKind::Outside,
    );

    // 横线。
    for rank in 0..10u8 {
        let y = geometry.square_center(Square { file: 0, rank }).y;
        painter.line_segment(
            [egui::pos2(rect.left(), y), egui::pos2(rect.right(), y)],
            line,
        );
    }

    // 竖线：边线贯通，中间 7 条在河界处断开。
    let river_top = geometry.square_center(Square { file: 0, rank: 5 }).y;
    let river_bottom = geometry.square_center(Square { file: 0, rank: 4 }).y;
    for file in 0..9u8 {
        let x = geometry.square_center(Square { file, rank: 0 }).x;
        if file == 0 || file == 8 {
            painter.line_segment(
                [egui::pos2(x, rect.top()), egui::pos2(x, rect.bottom())],
                line,
            );
        } else {
            painter.line_segment([egui::pos2(x, rect.top()), egui::pos2(x, river_top)], line);
            painter.line_segment(
                [egui::pos2(x, river_bottom), egui::pos2(x, rect.bottom())],
                line,
            );
        }
    }

    // 九宫斜线。
    let palace = Stroke::new(tokens.grid_stroke, theme.grid_line);
    for (from, to) in [
        (Square { file: 3, rank: 9 }, Square { file: 5, rank: 7 }),
        (Square { file: 5, rank: 9 }, Square { file: 3, rank: 7 }),
        (Square { file: 3, rank: 0 }, Square { file: 5, rank: 2 }),
        (Square { file: 5, rank: 0 }, Square { file: 3, rank: 2 }),
    ] {
        painter.line_segment(
            [geometry.square_center(from), geometry.square_center(to)],
            palace,
        );
    }

    // 楚河汉界。
    let river_y = (river_top + river_bottom) / 2.0;
    let river_font = FontId::proportional((cell.y * 0.62).clamp(tokens.font_body, 32.0));
    painter.text(
        egui::pos2(rect.left() + cell.x * 2.0, river_y),
        Align2::CENTER_CENTER,
        "楚 河",
        river_font.clone(),
        theme.river_text,
    );
    painter.text(
        egui::pos2(rect.right() - cell.x * 2.0, river_y),
        Align2::CENTER_CENTER,
        "汉 界",
        river_font,
        theme.river_text,
    );

    // 坐标：上下两边的 a~i 与左右两边的 0~9，四边完整一致。
    // 偏移量大于棋子半径，避免边线上的棋子把标签盖住。
    // 用户可在面板关闭，获得更干净的棋盘。
    if app.show_coords {
        let label_size = label_font_size(cell.y);
        let offset = coordinate_offset(cell.y, label_size);
        let label_font = FontId::proportional(label_size);
        for (pos, text) in coordinate_labels(&geometry, rect, offset) {
            painter.text(
                pos,
                Align2::CENTER_CENTER,
                text,
                label_font.clone(),
                theme.muted_text,
            );
        }
    }

    // 评估条与最佳着箭头：只在评估结果对应当前局面、且未在思考时绘制。
    if let Some(eval) = board_eval(app) {
        paint_eval_bar(painter, area, rect, &eval, theme);
        paint_best_move_arrow(painter, &geometry, &eval, theme);
    }

    let position = app.position();
    let board = position.board();
    let radius = (cell.x.min(cell.y) * tokens.piece_radius_ratio).max(tokens.radius_sm);

    // 上一步高亮：只标记落点一处，避免与选中态或起点混淆。
    if let Some(last) = app.last_move {
        painter.circle_stroke(
            geometry.square_center(last.to),
            radius + tokens.ring_offset,
            Stroke::new(tokens.ring_stroke, theme.last_move),
        );
    }

    // 被将军：帅/将下方红色光晕，按时间轻微脉冲，便于快速定位。
    if let Some(check) = app.check_square() {
        let pulse = if app.reduce_motion {
            1.0
        } else {
            let time = painter.ctx().input(|input| input.time) as f32;
            let pulse = 0.55 + 0.45 * (time * 4.0).sin().abs();
            painter
                .ctx()
                .request_repaint_after(std::time::Duration::from_millis(80));
            pulse
        };
        painter.circle_filled(
            geometry.square_center(check),
            radius * tokens.check_glow_scale,
            theme.check_glow.gamma_multiply(pulse),
        );
    }

    // 棋子；落子动画期间目标点由移动中的棋子绘制。
    let animation = app.move_anim.zip(app.animation_progress());
    for index in 0..90usize {
        let Some(square) = Square::from_index(index) else {
            continue;
        };
        let Some(piece) = board.get(square) else {
            continue;
        };
        if animation.is_some_and(|(anim, _)| square == anim.to) {
            continue;
        }
        // 拖拽中的起点暂时留空，由跟随指针的棋子表达「拿起」。
        if app.drag_source == Some(square) {
            continue;
        }
        paint_piece(
            painter,
            geometry.square_center(square),
            piece,
            radius,
            theme,
        );
    }
    if let Some((anim, progress)) = animation
        && let Some(piece) = board.get(anim.to)
    {
        let from = geometry.square_center(anim.from);
        let to = geometry.square_center(anim.to);
        paint_piece(painter, from.lerp(to, progress), piece, radius, theme);
    }

    // 拖拽中的棋子跟随指针；绘制区域由 allocate_painter 裁剪，不会压到侧面板。
    if let (Some(from), Some(pos)) = (app.drag_source, app.drag_pointer)
        && let Some(piece) = board.get(from)
    {
        paint_piece(painter, pos, piece, radius * 1.06, theme);
    }

    // 合法落点：空点为圆点，可吃子处画外圈。
    for target in &app.legal_targets {
        let center = geometry.square_center(*target);
        if board.get(*target).is_some() {
            painter.circle_stroke(
                center,
                radius + tokens.ring_offset,
                Stroke::new(tokens.ring_stroke, theme.legal_target),
            );
        } else {
            painter.circle_filled(
                center,
                (radius * tokens.legal_dot_ratio).max(2.0),
                theme.legal_target,
            );
        }
    }

    // 选中棋子：更醒目的外圈。
    if let Some(selected) = app.selected {
        painter.circle_stroke(
            geometry.square_center(selected),
            radius + tokens.selected_offset,
            Stroke::new(tokens.selected_stroke, theme.selected),
        );
    }

    // 键盘光标：仅在键盘操作后显示，鼠标点击后隐藏，避免落子后起点残留方框。
    if app.cursor_visible {
        let cursor_center = geometry.square_center(app.cursor);
        let cursor_rect = Rect::from_center_size(cursor_center, cell * 0.92);
        painter.rect_stroke(
            cursor_rect,
            CornerRadius::same(tokens.radius_sm as u8),
            Stroke::new(2.0, theme.selected),
            StrokeKind::Inside,
        );
    }
}

/// 取当前可绘制的评估结果：开关开启、未思考、对局未结束且 FEN 一致。
fn board_eval(app: &XiangqiApp) -> Option<EvalSnapshot> {
    if !app.show_eval || app.is_thinking() || app.status().is_over() {
        return None;
    }
    let eval = app.eval()?;
    (eval.fen == app.position().to_fen()).then_some(eval)
}

/// 在棋盘左侧、网格外绘制竖向评估条。
fn paint_eval_bar(
    painter: &egui::Painter,
    area: Rect,
    grid: Rect,
    eval: &EvalSnapshot,
    theme: &Theme,
) {
    let Some(score_cp) = eval.score_cp else {
        return;
    };
    let Some(text) = eval_text(Some(score_cp), eval.side_to_move) else {
        return;
    };
    let tokens = &theme.tokens;
    let cell = grid.height() / 9.0;
    let Some(bar) = eval_bar_rect(area, grid) else {
        // 极窄棋盘连外侧留白都不够：只保留右侧状态行的评估分。
        return;
    };
    let radius = CornerRadius::same(3);

    painter.rect_filled(bar, radius, theme.board_border.gamma_multiply(0.18));
    let red_cp = red_perspective_score(score_cp, eval.side_to_move);
    let red_ratio = eval_red_ratio(red_cp);
    let split = bar.bottom() - bar.height() * red_ratio;
    painter.rect_filled(
        Rect::from_min_max(bar.min, egui::pos2(bar.right(), split)),
        radius,
        theme.black_piece_fg,
    );
    painter.rect_filled(
        Rect::from_min_max(egui::pos2(bar.left(), split), bar.max),
        radius,
        theme.red_piece_fg,
    );
    painter.line_segment(
        [
            egui::pos2(bar.left() - 2.0, bar.center().y),
            egui::pos2(bar.right() + 2.0, bar.center().y),
        ],
        Stroke::new(1.0, theme.board_border),
    );
    painter.rect_stroke(
        bar,
        radius,
        Stroke::new(1.0, theme.board_border),
        StrokeKind::Inside,
    );
    // 分值放在棋盘左上角的留白里，带胶囊底色，小窗口也不与行号或列标相撞。
    let score_color = if red_cp >= 0 {
        theme.red_piece_fg
    } else {
        theme.text
    };
    let font = FontId::proportional((cell * 0.22).clamp(tokens.font_small, 13.0));
    let max_badge_width = (grid.left() - area.left() - 8.0).max(0.0);
    let mut galley = painter.layout_no_wrap(text.clone(), font.clone(), score_color);
    if galley.size().x + 12.0 > max_badge_width
        && let Some(compact) = crate::labels::eval_text_compact(Some(score_cp), eval.side_to_move)
    {
        galley = painter.layout_no_wrap(compact, font, score_color);
    }
    if galley.size().x + 12.0 > max_badge_width {
        // 极窄棋盘只保留评估条，分值改由右侧状态行展示。
        return;
    }
    let badge = eval_badge_rect(area, grid, bar, galley.size().x);
    painter.rect_filled(badge, 4.0, theme.board_bg);
    painter.rect_stroke(
        badge,
        4.0,
        Stroke::new(1.0, theme.board_border.gamma_multiply(0.8)),
        StrokeKind::Inside,
    );
    let text_pos = badge.center() - galley.size() / 2.0;
    painter.galley(text_pos, galley, score_color);
}

/// 评估条矩形：放在行号外侧的留白里，避开棋子外沿；空间不足时返回 `None`。
fn eval_bar_rect(area: Rect, grid: Rect) -> Option<Rect> {
    let cell = grid.height() / 9.0;
    let width = (cell * 0.14).clamp(6.0, 12.0);
    let height = (grid.height() * 0.72).clamp(60.0, grid.height());
    let font = label_font_size(cell);
    let label_offset = coordinate_offset(cell, font);
    // 行号文字的左缘；评估条贴在其外侧，避免压到棋子外沿。
    let labels_left = grid.left() - label_offset - font * 0.35;
    let gap = (cell * 0.10).clamp(4.0, 8.0);
    let x = labels_left - width - gap;
    if x < area.left() + 2.0 {
        return None;
    }
    Some(Rect::from_min_size(
        egui::pos2(x, grid.center().y - height / 2.0),
        egui::vec2(width, height),
    ))
}

/// 评估分胶囊矩形：水平居中对齐评估条，固定在棋盘区域上方的留白里。
fn eval_badge_rect(area: Rect, grid: Rect, bar: Rect, text_width: f32) -> Rect {
    let height = 20.0;
    let width = text_width + 12.0;
    let min_x = area.left() + 2.0;
    let max_x = (grid.left() - width - 4.0).max(min_x);
    let x = (bar.center().x - width / 2.0).clamp(min_x, max_x);
    Rect::from_min_size(egui::pos2(x, area.top() + 5.0), egui::vec2(width, height))
}

/// 在棋盘上绘制半透明的「最佳着」箭头。
fn paint_best_move_arrow(
    painter: &egui::Painter,
    geometry: &BoardGeometry,
    eval: &EvalSnapshot,
    theme: &Theme,
) {
    let from = geometry.square_center(eval.best_move.from);
    let to = geometry.square_center(eval.best_move.to);
    let delta = to - from;
    let length = delta.length();
    if length < 1.0 {
        return;
    }
    let cell = geometry.cell_size();
    let unit = delta / length;
    let inset = (cell.x.min(cell.y) * 0.28).min(length * 0.3);
    let start = from + unit * inset;
    let end = to - unit * inset;
    let color = theme.selected.gamma_multiply(0.62);
    let head_len = (cell.x.min(cell.y) * 0.34).clamp(8.0, 18.0);
    let head_half = head_len * 0.55;
    let base = end - unit * head_len;
    let perp = egui::vec2(-unit.y, unit.x);
    let shaft = (cell.x.min(cell.y) * 0.09).clamp(2.5, 5.0);
    painter.line_segment([start, end], Stroke::new(shaft, color));
    painter.add(egui::Shape::convex_polygon(
        vec![end, base + perp * head_half, base - perp * head_half],
        color,
        Stroke::NONE,
    ));
}

/// 棋盘四边的坐标标签：返回每个标签的位置与文本。
///
/// 先返回上下两边的列标 a–i，再返回左右两边的行号 0–9。标签位置由格点
/// 决定，因此翻转棋盘后仍与对应棋子位置一致。
fn coordinate_labels(
    geometry: &BoardGeometry,
    rect: Rect,
    offset: f32,
) -> Vec<(egui::Pos2, String)> {
    let mut labels = Vec::with_capacity(38);
    for file in 0..9u8 {
        let x = geometry.square_center(Square { file, rank: 0 }).x;
        let text = char::from(b'a' + file).to_string();
        labels.push((egui::pos2(x, rect.top() - offset), text.clone()));
        labels.push((egui::pos2(x, rect.bottom() + offset), text));
    }
    for rank in 0..10u8 {
        let y = geometry.square_center(Square { file: 0, rank }).y;
        let text = rank.to_string();
        labels.push((egui::pos2(rect.left() - offset, y), text.clone()));
        labels.push((egui::pos2(rect.right() + offset, y), text));
    }
    labels
}

/// 绘制单枚棋子。
fn paint_piece(
    painter: &egui::Painter,
    center: egui::Pos2,
    piece: xq_core::Piece,
    radius: f32,
    theme: &Theme,
) {
    let tokens = &theme.tokens;
    let (fg, bg) = match piece.color {
        Color::Red => (theme.red_piece_fg, theme.red_piece_bg),
        Color::Black => (theme.black_piece_fg, theme.black_piece_bg),
    };
    // 轻微投影：2–3px 下移的半透明黑圆，让棋片从棋盘上「浮」起来。
    let shadow_offset = (radius * 0.08).clamp(2.0, 3.0);
    painter.circle_filled(
        center + egui::vec2(0.0, shadow_offset),
        radius,
        egui::Color32::from_black_alpha(45),
    );
    painter.circle_filled(center, radius, bg);
    painter.circle_stroke(center, radius, Stroke::new(tokens.ring_stroke, fg));
    painter.circle_stroke(center, radius * 0.82, Stroke::new(1.0, fg));
    // 上缘一道很淡的高光弧，只增加一条折线，不做模糊。
    painter.add(egui::Shape::line(
        highlight_arc(center, radius * 0.9),
        Stroke::new(1.0, egui::Color32::from_white_alpha(70)),
    ));
    painter.text(
        center,
        Align2::CENTER_CENTER,
        piece.symbol().to_string(),
        FontId::proportional((radius * tokens.piece_font_ratio).max(tokens.font_small)),
        fg,
    );
}

/// 棋子上缘的高光弧采样点（屏幕坐标 y 向下）。
fn highlight_arc(center: egui::Pos2, radius: f32) -> Vec<egui::Pos2> {
    let start = std::f32::consts::PI * 1.08;
    let end = std::f32::consts::PI * 1.92;
    (0..=10)
        .map(|step| {
            let t = step as f32 / 10.0;
            let angle = start + (end - start) * t;
            center + egui::vec2(angle.cos() * radius, angle.sin() * radius)
        })
        .collect()
}

/// 坐标字号：随单格大小变化，并限制在可读区间。
fn label_font_size(cell: f32) -> f32 {
    (cell * 0.34).clamp(10.0, 18.0)
}

/// 坐标标签中心到网格边缘的距离。
///
/// 必须大于棋子半径（约 `0.42 × cell`）加上半个字号，否则边线上的棋子会
/// 遮住标签；这里再留 8 像素呼吸空间。
fn coordinate_offset(cell: f32, font_size: f32) -> f32 {
    (cell * 0.5).max(10.0) + font_size * 0.5 + 8.0
}

/// 网格外留给棋子外沿与坐标标签的总边距。
fn board_margin(cell: f32, font_size: f32) -> f32 {
    coordinate_offset(cell, font_size) + font_size * 0.5 + 4.0
}

/// 左侧为评估条预留的凹槽宽度。
///
/// 始终保留，避免开关「显示评估」时棋盘左右跳动。
const EVAL_GUTTER: f32 = 18.0;

/// 由棋盘区域计算网格矩形，四周留出棋子与坐标标签的空间并保持 8:9。
pub(crate) fn compute_board_rect(area: Rect) -> Rect {
    // 先让出左侧凹槽，再在剩余区域里居中，右侧标签不会因此被挤出。
    let area = Rect::from_min_max(egui::pos2(area.left() + EVAL_GUTTER, area.top()), area.max);
    let mut margin = 56.0;
    let mut cell = 1.0;
    for _ in 0..4 {
        let available_w = (area.width() - margin * 2.0).max(1.0);
        let available_h = (area.height() - margin * 2.0).max(1.0);
        cell = (available_w / 8.0).min(available_h / 9.0);
        let next = board_margin(cell, label_font_size(cell));
        if (next - margin).abs() < 0.5 {
            break;
        }
        margin = next;
    }
    Rect::from_center_size(area.center(), egui::vec2(cell * 8.0, cell * 9.0))
}

/// 构造前用于鼠标测试的默认棋盘矩形。
pub(crate) fn default_board_rect() -> Rect {
    Rect::from_min_size(egui::pos2(40.0, 40.0), egui::vec2(480.0, 540.0))
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;
    use crate::test_support::{app, app_with_eval, move_cursor_to, render, rendered_text};

    #[test]
    fn coordinate_labels_cover_four_sides_at_all_sizes() {
        for (width, height) in [(800.0, 600.0), (992.0, 768.0), (1280.0, 800.0)] {
            for flipped in [false, true] {
                let area = Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(width, height));
                let board = compute_board_rect(area);
                let geometry = BoardGeometry::new_flipped(board, flipped);
                let cell = geometry.cell_size().y;
                let font = label_font_size(cell);
                let offset = coordinate_offset(cell, font);
                assert!(
                    offset > cell * 0.42 + font * 0.5,
                    "{width}×{height} 坐标偏移应越过棋子外沿，否则会被棋子遮挡"
                );
                let labels = coordinate_labels(&geometry, geometry.rect(), offset);
                assert_eq!(labels.len(), 38, "{width}×{height} 四边应有 38 个坐标标签");
                for (pos, text) in &labels {
                    assert!(
                        area.contains(*pos),
                        "{width}×{height} 坐标「{text}」越出棋盘区域：{pos:?}"
                    );
                }
                let texts: HashSet<&str> = labels.iter().map(|(_, text)| text.as_str()).collect();
                for file in 0..9u8 {
                    let file_label = char::from(b'a' + file).to_string();
                    assert!(texts.contains(file_label.as_str()), "缺少列标 {file_label}");
                }
                for rank in 0..10u8 {
                    let rank_label = rank.to_string();
                    assert!(texts.contains(rank_label.as_str()), "缺少行号 {rank_label}");
                }
            }
        }
    }

    #[test]
    fn cursor_box_only_appears_after_keyboard_use() {
        let mut app = app();
        assert!(!app.cursor_visible, "启动时不应有键盘光标方框");

        move_cursor_to(&mut app, 2, 2);
        assert!(app.cursor_visible, "方向键操作后应显示键盘光标");

        app.click_square(Square { file: 0, rank: 0 });
        assert!(!app.cursor_visible, "鼠标点击后不应残留键盘光标");
    }

    fn collect_arrow(
        shape: &egui::Shape,
        color: egui::Color32,
        lines: &mut Vec<[egui::Pos2; 2]>,
        heads: &mut Vec<Vec<egui::Pos2>>,
    ) {
        match shape {
            egui::Shape::LineSegment { points, stroke } if stroke.color == color => {
                lines.push(*points);
            }
            egui::Shape::Path(path) if path.fill == color && path.points.len() == 3 => {
                heads.push(path.points.clone());
            }
            egui::Shape::Vec(shapes) => {
                for shape in shapes {
                    collect_arrow(shape, color, lines, heads);
                }
            }
            _ => {}
        }
    }

    #[test]
    fn eval_bar_and_best_move_arrow_render_at_all_sizes_and_flips() {
        for flipped in [false, true] {
            for (width, height) in [(800.0, 600.0), (1200.0, 800.0)] {
                let mut app = app_with_eval(42);
                app.board_flipped = flipped;
                // 第一帧派发静默评估，第二帧读取结果并绘制。
                let _ = render(&mut app, width, height);
                let output = render(&mut app, width, height);
                let text = rendered_text(&output);
                assert!(
                    text.contains("+0.42"),
                    "{width}×{height}（翻转={flipped}）应显示红方视角评估分：{text}"
                );
                let arrow_color = Theme::by_kind(app.theme_kind).selected.gamma_multiply(0.62);
                let mut lines = Vec::new();
                let mut heads = Vec::new();
                for clipped in &output.shapes {
                    collect_arrow(&clipped.shape, arrow_color, &mut lines, &mut heads);
                }
                let board = app.board_rect().expand(16.0);
                assert!(
                    lines
                        .iter()
                        .any(|[a, b]| board.contains(*a) && board.contains(*b)),
                    "{width}×{height}（翻转={flipped}）应绘制棋盘内最佳着箭头：{lines:?}"
                );
                assert!(
                    heads
                        .iter()
                        .any(|head| head.iter().all(|point| board.contains(*point))),
                    "{width}×{height}（翻转={flipped}）应绘制箭头头部：{heads:?}"
                );
            }
        }
    }

    #[test]
    fn eval_bar_and_badge_stay_clear_of_labels_at_small_sizes() {
        for (width, height, expect_bar) in [
            (372.0, 456.0, true),
            (556.0, 576.0, true),
            (800.0, 768.0, true),
            (912.0, 776.0, true),
        ] {
            let area = Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(width, height));
            let grid = compute_board_rect(area);
            let cell = grid.height() / 9.0;
            let font = label_font_size(cell);
            let labels_left = grid.left() - coordinate_offset(cell, font) - font * 0.35;

            match eval_bar_rect(area, grid) {
                Some(bar) => {
                    assert!(expect_bar, "{width}×{height} 本应放不下评估条");
                    assert!(
                        area.contains_rect(bar),
                        "{width}×{height} 评估条越界：{bar:?}"
                    );
                    assert!(
                        bar.right() < labels_left - 2.0,
                        "{width}×{height} 评估条压到行号：{bar:?}"
                    );
                    assert!(
                        bar.right() < grid.left() - cell * 0.42 - 4.0,
                        "{width}×{height} 评估条压到棋子外沿：{bar:?}"
                    );
                    assert!(bar.width() >= 6.0 && bar.width() <= 12.0);

                    // 极窄棋盘使用一位小数的紧凑分值，按最宽情况校验。
                    let badge = eval_badge_rect(area, grid, bar, 20.0);
                    assert!(
                        area.contains_rect(badge),
                        "{width}×{height} 分值胶囊越界：{badge:?}"
                    );
                    assert!(
                        badge.right() <= grid.left() - 4.0,
                        "{width}×{height} 分值胶囊压到列标：{badge:?}"
                    );
                    assert!(badge.bottom() < grid.top(), "分值胶囊应位于网格上方");
                }
                None => assert!(!expect_bar, "{width}×{height} 评估条应能放下"),
            }
        }
    }

    #[test]
    fn eval_marks_disappear_when_switched_off() {
        let mut app = app_with_eval(42);
        let _ = render(&mut app, 900.0, 700.0);
        let output = render(&mut app, 900.0, 700.0);
        assert!(rendered_text(&output).contains("+0.42"));

        app.set_show_eval(false);
        let output = render(&mut app, 900.0, 700.0);
        let text = rendered_text(&output);
        assert!(!text.contains("+0.42"), "关闭开关后不得显示评估：{text}");
        let arrow_color = Theme::by_kind(app.theme_kind).selected.gamma_multiply(0.62);
        let mut lines = Vec::new();
        let mut heads = Vec::new();
        for clipped in &output.shapes {
            collect_arrow(&clipped.shape, arrow_color, &mut lines, &mut heads);
        }
        assert!(
            lines.is_empty() && heads.is_empty(),
            "关闭开关后不得绘制最佳着箭头"
        );
    }
}
