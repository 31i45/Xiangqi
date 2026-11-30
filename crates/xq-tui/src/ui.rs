//! 终端渲染：棋盘、高亮、信息栏与走子记录。
//!
//! 局面与联机状态全部读取 [`Snapshot`]，本模块只负责把它们画出来。

use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Alignment, Constraint, Layout, Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Paragraph, Wrap};
use xq_core::{Color as PieceColor, Square, Status};
use xq_play::{PeerStatus, Snapshot};

use crate::app::{AppState, MessageKind, color_name, status_text};

/// 相邻交叉点的水平列距（为宽度 2 的中文棋子留出空间）。
const FILE_STEP: u16 = 4;
/// 棋盘格线宽度：9 条竖线、8 段横线。
const GRID_WIDTH: u16 = FILE_STEP * 8 + 1;
/// 行号标注的横向位置。
const RANK_LABEL_X: u16 = GRID_WIDTH + 1;
/// 棋盘内容宽度（含行号）。
const BOARD_INNER_WIDTH: u16 = RANK_LABEL_X + 1;
/// 棋盘内容高度：10 条横线 + 9 条间隔线 + 1 行列号。
const BOARD_INNER_HEIGHT: u16 = 20;
/// 棋盘面板总宽度（含边框）。
const BOARD_PANEL_WIDTH: u16 = BOARD_INNER_WIDTH + 2;
/// 走子记录最多显示的最近手数。
const LOG_LINES: usize = 8;

/// 光标底色（灰）。
const CURSOR_BG: Color = Color::Gray;
/// 选中棋子底色（黄）。
const SELECTED_BG: Color = Color::Yellow;
/// 合法落点底色（绿）。
const TARGET_BG: Color = Color::Green;

/// 渲染整个界面。
pub fn draw(frame: &mut Frame, state: &AppState) {
    let snapshot = state.snapshot();
    let columns = Layout::horizontal([Constraint::Length(BOARD_PANEL_WIDTH), Constraint::Min(0)])
        .split(frame.area());

    draw_board(frame, state, columns[0]);
    if columns[1].width > 0 {
        draw_info(frame, state, &snapshot, columns[1]);
    }
}

fn draw_board(frame: &mut Frame, state: &AppState, area: Rect) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .title(" 中国象棋 ");
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.width < BOARD_INNER_WIDTH || inner.height < BOARD_INNER_HEIGHT {
        frame.render_widget(
            Paragraph::new("终端过小，无法绘制棋盘").alignment(Alignment::Center),
            inner,
        );
        return;
    }

    let position = state.position();
    let board = position.board();
    let buf = frame.buffer_mut();
    let grid = Style::default().fg(Color::DarkGray);
    let label = Style::default().fg(Color::Gray);

    for rank in 0..10u8 {
        let row = u16::from(9 - rank);
        let y = inner.y + row * 2;

        for x in 0..GRID_WIDTH {
            let symbol = if x % FILE_STEP == 0 { "+" } else { "-" };
            buf.set_string(inner.x + x, y, symbol, grid);
        }

        for file in 0..9u8 {
            let square = Square { file, rank };
            if let Some(piece) = board.get(square) {
                let x = inner.x + u16::from(file) * FILE_STEP;
                buf.set_string(x, y, piece.symbol().to_string(), piece_style(piece.color));
            }
        }

        buf.set_string(inner.x + RANK_LABEL_X, y, rank.to_string(), label);
    }

    for lower in 0..9u8 {
        let row = u16::from(8 - lower);
        let y = inner.y + row * 2 + 1;

        for file in 0..9u8 {
            buf.set_string(inner.x + u16::from(file) * FILE_STEP, y, "|", grid);
        }

        if matches!(lower, 0 | 1 | 7 | 8) {
            let (left, right) = if lower % 2 == 0 {
                ("/", "\\")
            } else {
                ("\\", "/")
            };
            buf.set_string(inner.x + 14, y, left, grid);
            buf.set_string(inner.x + 18, y, right, grid);
        }

        if lower == 4 {
            let river = Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD);
            buf.set_string(inner.x + 3, y, "楚 河", river);
            buf.set_string(inner.x + 20, y, "汉 界", river);
        }
    }

    let labels_y = inner.y + 19;
    for file in 0..9u8 {
        let text = char::from(b'a' + file).to_string();
        buf.set_string(inner.x + u16::from(file) * FILE_STEP, labels_y, text, label);
    }

    draw_highlights(buf, inner, state, board);
}

/// 按「合法落点 → 选中棋子 → 光标」的顺序叠加高亮。
fn draw_highlights(buf: &mut Buffer, inner: Rect, state: &AppState, board: &xq_core::Board) {
    for &target in state.legal_targets() {
        paint_square(buf, inner, target, TARGET_BG, board.get(target).is_none());
    }
    if let Some(selected) = state.selected() {
        paint_square(buf, inner, selected, SELECTED_BG, false);
    }

    let cursor = state.cursor();
    let overlaps = state.selected() == Some(cursor) || state.legal_targets().contains(&cursor);
    if overlaps {
        // 光标与选中/落点重合时保留底色，用下划线标出光标位置。
        mark_cursor(buf, inner, cursor);
    } else {
        paint_square(buf, inner, cursor, CURSOR_BG, board.get(cursor).is_none());
    }
}

/// 给交叉点涂底色；中文棋子宽 2 列，需要覆盖两个缓冲区单元。
fn paint_square(buf: &mut Buffer, inner: Rect, square: Square, background: Color, empty: bool) {
    let position = square_on_screen(inner, square);
    for dx in 0..2 {
        if let Some(cell) = buf.cell_mut(Position::new(position.x + dx, position.y)) {
            cell.bg = background;
            if empty {
                cell.fg = Color::Black;
            }
        }
    }
}

/// 光标与已有高亮重合时，用下划线与加粗区分光标位置。
fn mark_cursor(buf: &mut Buffer, inner: Rect, square: Square) {
    let position = square_on_screen(inner, square);
    for dx in 0..2 {
        if let Some(cell) = buf.cell_mut(Position::new(position.x + dx, position.y)) {
            cell.modifier.insert(Modifier::UNDERLINED | Modifier::BOLD);
        }
    }
}

fn square_on_screen(inner: Rect, square: Square) -> Position {
    Position::new(
        inner.x + u16::from(square.file) * FILE_STEP,
        inner.y + u16::from(9 - square.rank) * 2,
    )
}

fn draw_info(frame: &mut Frame, state: &AppState, snapshot: &Snapshot, area: Rect) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .title(" 信息 ");
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let status = state.status();
    let side = snapshot.position.side_to_move();
    let selected = state
        .selected()
        .map_or_else(|| "无".to_string(), |square| square.to_string());

    let mode_text = match (snapshot.role, state.my_color()) {
        (Some(_), Some(color)) => format!("{}（{}）", state.net_mode_text(), color_name(color)),
        (None, Some(color)) if state.is_ai() => {
            format!("{}（你执{}）", state.net_mode_text(), color_name(color))
        }
        _ => state.net_mode_text().to_string(),
    };
    let connection_style = if snapshot.role.is_none() {
        Style::default().fg(Color::DarkGray)
    } else if snapshot.peer == PeerStatus::Connected {
        Style::default().fg(Color::Green)
    } else {
        Style::default()
            .fg(Color::Yellow)
            .add_modifier(Modifier::BOLD)
    };

    let mut lines = vec![
        Line::from(vec![
            label("走子方"),
            Span::styled(color_name(side), piece_style(side)),
        ]),
        Line::from(vec![
            label("状态"),
            Span::styled(status_text(status), status_style(status)),
        ]),
        Line::from(vec![label("模式"), Span::raw(mode_text)]),
        Line::from(vec![
            label("连接"),
            Span::styled(state.net_status_text(), connection_style),
        ]),
    ];

    if let Some(addr) = state.local_addr() {
        lines.push(Line::from(vec![label("监听"), Span::raw(addr)]));
    }
    if let Some(hint) = state.turn_hint() {
        let style = if hint == "轮到你走子" {
            Style::default().fg(Color::Green)
        } else {
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD)
        };
        lines.push(Line::from(vec![label("轮次"), Span::styled(hint, style)]));
    }

    lines.push(Line::from(vec![
        label("光标"),
        Span::raw(state.cursor().to_string()),
        Span::raw("    "),
        label("选中"),
        Span::raw(selected),
    ]));
    lines.push(Line::from(vec![
        label("FEN"),
        Span::raw(snapshot.position.to_fen()),
    ]));

    match state.message() {
        Some(message) => {
            let style = match message.kind {
                MessageKind::Info => Style::default().fg(Color::Cyan),
                MessageKind::Error => Style::default()
                    .fg(Color::LightRed)
                    .add_modifier(Modifier::BOLD),
            };
            lines.push(Line::from(vec![
                label("提示"),
                Span::styled(message.text.clone(), style),
            ]));
        }
        None => lines.push(Line::from(vec![
            label("提示"),
            Span::styled("—", Style::default().fg(Color::DarkGray)),
        ])),
    }

    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "走子记录",
        Style::default().add_modifier(Modifier::BOLD),
    )));

    let records = state.move_log();
    if records.is_empty() {
        lines.push(Line::from(Span::styled(
            "（暂无）",
            Style::default().fg(Color::DarkGray),
        )));
    } else {
        let start = records.len().saturating_sub(LOG_LINES);
        for record in &records[start..] {
            lines.push(Line::from(Span::styled(
                record.notation(),
                piece_style(record.side),
            )));
        }
    }

    lines.push(Line::from(""));
    lines.push(Line::from("方向键 / WASD  移动光标"));
    lines.push(Line::from("Enter / Space  选子、落子"));
    lines.push(Line::from("u 悔棋   r 重开   q 退出"));
    if snapshot.request.is_some() {
        lines.push(Line::from("y 同意对手请求   n 拒绝对手请求"));
    }
    lines.push(Line::from("Esc 取消选择（无选择时退出）"));

    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), inner);
}

fn label(text: &'static str) -> Span<'static> {
    Span::styled(
        format!("{text}  "),
        Style::default().add_modifier(Modifier::BOLD),
    )
}

fn piece_style(color: PieceColor) -> Style {
    let foreground = match color {
        PieceColor::Red => Color::Red,
        PieceColor::Black => Color::Blue,
    };
    Style::default().fg(foreground).add_modifier(Modifier::BOLD)
}

fn status_style(status: Status) -> Style {
    match status {
        Status::Ongoing => Style::default().fg(Color::Green),
        Status::Check => Style::default()
            .fg(Color::Yellow)
            .add_modifier(Modifier::BOLD),
        Status::Checkmate { winner } | Status::Stalemate { winner } => piece_style(winner),
        Status::Forfeit { winner, .. } => piece_style(winner),
        Status::Draw { .. } => Style::default().fg(Color::Yellow),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;
    use crate::app::AppState;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use xq_core::{Board, EMPTY_FEN, START_FEN, parse_xiangqi_fen};
    use xq_play::{MatchConfig, Mode as PlayMode, OnlineEvent, OnlineRole, Play};

    fn local_state(initial: xq_core::Position) -> AppState {
        let play = Play::new(MatchConfig {
            mode: PlayMode::Local,
            initial,
        })
        .expect("创建本地对局");
        AppState::new(play)
    }

    fn startpos_state() -> AppState {
        local_state(xq_core::Position::startpos())
    }

    /// 构造一个注入通道齐全的联机状态。
    fn online_state(
        role: OnlineRole,
        my_color: PieceColor,
    ) -> (AppState, mpsc::Sender<OnlineEvent>) {
        let (event_tx, event_rx) = mpsc::channel();
        let (outbox_tx, _outbox_rx) = mpsc::channel();
        let play = Play::online_with_channels(role, my_color, event_rx, outbox_tx);
        (AppState::new(play), event_tx)
    }

    fn render(state: &AppState) -> Buffer {
        let backend = TestBackend::new(120, 30);
        let mut terminal = Terminal::new(backend).expect("TestBackend 应可创建");
        terminal
            .draw(|frame| draw(frame, state))
            .expect("渲染不应失败");
        terminal.backend().buffer().clone()
    }

    fn find_symbol(buffer: &Buffer, symbol: &str) -> Option<Position> {
        for y in 0..buffer.area.height {
            for x in 0..buffer.area.width {
                let position = Position::new(x, y);
                if buffer
                    .cell(position)
                    .is_some_and(|cell| cell.symbol() == symbol)
                {
                    return Some(position);
                }
            }
        }
        None
    }

    fn buffer_text(buffer: &Buffer) -> String {
        let mut text = String::new();
        for y in 0..buffer.area.height {
            for x in 0..buffer.area.width {
                if let Some(cell) = buffer.cell(Position::new(x, y)) {
                    text.push_str(cell.symbol());
                }
            }
            text.push('\n');
        }
        text
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn startpos_renders_kings_with_distinct_colors() {
        let state = startpos_state();
        let buffer = render(&state);

        let red_king = find_symbol(&buffer, "帅").expect("应渲染红帅");
        let black_king = find_symbol(&buffer, "将").expect("应渲染黑将");
        let red_cell = buffer.cell(red_king).expect("红帅单元");
        let black_cell = buffer.cell(black_king).expect("黑将单元");

        assert_eq!(red_cell.fg, Color::Red);
        assert_eq!(black_cell.fg, Color::Blue);
        assert_ne!(red_cell.fg, black_cell.fg);
    }

    #[test]
    fn selected_pawn_highlights_forward_target() {
        let mut state = startpos_state();
        for _ in 0..4 {
            state.handle_key(key(KeyCode::Left));
        }
        state.handle_key(key(KeyCode::Down));
        state.handle_key(key(KeyCode::Enter));
        assert_eq!(state.selected(), Some("a3".parse().expect("坐标合法")));

        let buffer = render(&state);
        let pawn = find_symbol(&buffer, "兵").expect("应渲染红兵");
        // 棋盘上 rank 增大时屏幕行号减小；a4 位于 a3 上方两行。
        let target = Position::new(pawn.x, pawn.y - 2);
        let target_cell = buffer.cell(target).expect("落点单元存在");
        assert_eq!(target_cell.bg, TARGET_BG);

        let pawn_cell = buffer.cell(pawn).expect("选中棋子单元");
        assert_eq!(pawn_cell.bg, SELECTED_BG);
        assert!(pawn_cell.modifier.contains(Modifier::UNDERLINED));

        let text = buffer_text(&buffer);
        assert!(text.contains('楚'));
        assert!(text.contains('汉'));
        assert!(find_symbol(&buffer, "+").is_some());
        assert!(find_symbol(&buffer, "|").is_some());
    }

    #[test]
    fn checkmate_status_is_shown_in_info_panel() {
        let position =
            parse_xiangqi_fen("R3k3R/9/9/9/9/9/9/4R4/9/4K4 b - - 0 1").expect("将死 FEN 合法");
        let state = local_state(position);
        let buffer = render(&state);
        let compact: String = buffer_text(&buffer)
            .chars()
            .filter(|ch| !ch.is_whitespace())
            .collect();
        assert!(compact.contains("将死"));
        assert!(compact.contains("红方"));
    }

    #[test]
    fn empty_board_has_grid_river_and_no_pieces() {
        let board = Board::from_fen(EMPTY_FEN).expect("空棋盘 FEN 合法");
        let state = local_state(xq_core::Position::new(board, PieceColor::Red));
        let buffer = render(&state);

        assert!(find_symbol(&buffer, "帅").is_none());
        assert!(find_symbol(&buffer, "将").is_none());
        assert!(find_symbol(&buffer, "+").is_some());
        assert!(find_symbol(&buffer, "|").is_some());
        assert!(find_symbol(&buffer, "楚").is_some());
        assert!(find_symbol(&buffer, "汉").is_some());
    }

    fn has_foreground(buffer: &Buffer, color: Color) -> bool {
        for y in 0..buffer.area.height {
            for x in 0..buffer.area.width {
                if buffer
                    .cell(Position::new(x, y))
                    .is_some_and(|cell| cell.fg == color)
                {
                    return true;
                }
            }
        }
        false
    }

    #[test]
    fn capture_target_keeps_piece_and_gets_green_background() {
        let mut state = local_state(
            parse_xiangqi_fen("3k5/9/9/9/p8/P8/9/9/9/4K4 w - - 0 1").expect("可吃子 FEN 合法"),
        );
        // 光标移到 a4 并选中红兵。
        for _ in 0..4 {
            state.handle_key(key(KeyCode::Left));
        }
        state.handle_key(key(KeyCode::Enter));
        assert_eq!(state.selected(), Some("a4".parse().expect("坐标合法")));
        assert_eq!(state.legal_targets().len(), 1);
        assert!(
            state
                .legal_targets()
                .contains(&"a5".parse().expect("坐标合法"))
        );

        let buffer = render(&state);
        let target = find_symbol(&buffer, "卒").expect("应渲染被吃的黑卒");
        let cell = buffer.cell(target).expect("目标单元存在");
        assert_eq!(cell.bg, TARGET_BG);
        assert_eq!(cell.fg, Color::Blue);
    }

    #[test]
    fn small_terminal_sizes_render_without_panicking() {
        let state = startpos_state();
        for (width, height) in [(40, 12), (60, 20), (120, 30), (10, 6)] {
            let backend = TestBackend::new(width, height);
            let mut terminal = Terminal::new(backend).expect("TestBackend 应可创建");
            assert!(
                terminal.draw(|frame| draw(frame, &state)).is_ok(),
                "{width}x{height} 渲染失败"
            );
        }
    }

    #[test]
    fn info_and_error_messages_use_distinct_colors() {
        let mut info_state = startpos_state();
        info_state.handle_key(key(KeyCode::Char('r')));
        let info = render(&info_state);
        assert!(has_foreground(&info, Color::Cyan));
        assert!(!has_foreground(&info, Color::LightRed));

        let mut error_state = startpos_state();
        error_state.handle_key(key(KeyCode::Enter));
        let error = render(&error_state);
        assert!(has_foreground(&error, Color::LightRed));
        assert!(!has_foreground(&error, Color::Cyan));
    }

    #[test]
    fn start_fen_is_rendered_in_info_panel() {
        let state = startpos_state();
        let buffer = render(&state);
        let flat = buffer_text(&buffer)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        assert!(flat.contains(START_FEN));
    }

    #[test]
    fn host_waiting_state_shows_mode_and_connection() {
        let (mut state, events) = online_state(OnlineRole::Host, PieceColor::Red);
        events
            .send(OnlineEvent::RoleAssigned(OnlineRole::Host))
            .expect("可发送角色分配事件");
        state.poll();

        let buffer = render(&state);
        let text: String = buffer_text(&buffer)
            .chars()
            .filter(|ch| !ch.is_whitespace())
            .collect();
        assert!(text.contains("房主"));
        assert!(text.contains("红方"));
        assert!(text.contains("等待对手"));
        assert!(text.contains("等待连接"));
        assert!(text.contains("悔棋"), "联机模式也应提供悔棋键位");
    }

    #[test]
    fn small_terminal_renders_net_states_without_panicking() {
        let mut states = Vec::new();

        // 房主：等待连接。
        let (mut host_waiting, events) = online_state(OnlineRole::Host, PieceColor::Red);
        events
            .send(OnlineEvent::RoleAssigned(OnlineRole::Host))
            .expect("可发送角色分配事件");
        host_waiting.poll();
        states.push(host_waiting);

        // 房主：对手已连接。
        let (host_connected, _events) = online_state(OnlineRole::Host, PieceColor::Red);
        states.push(host_connected);

        // 客户端：已加入。
        let (mut client_joined, events) = online_state(OnlineRole::Client, PieceColor::Black);
        events
            .send(OnlineEvent::Connected {
                fen: START_FEN.to_string(),
            })
            .expect("可发送连接事件");
        client_joined.poll();
        states.push(client_joined);

        // 客户端：已断开。
        let (mut client_disconnected, events) = online_state(OnlineRole::Client, PieceColor::Black);
        events
            .send(OnlineEvent::Disconnected("对端已断开连接".to_string()))
            .expect("可发送断开事件");
        client_disconnected.poll();
        states.push(client_disconnected);

        for state in &states {
            for (width, height) in [(40, 12), (10, 6), (120, 30)] {
                let backend = TestBackend::new(width, height);
                let mut terminal = Terminal::new(backend).expect("TestBackend 应可创建");
                assert!(
                    terminal.draw(|frame| draw(frame, state)).is_ok(),
                    "联机状态在 {width}x{height} 渲染失败"
                );
            }
        }
    }
}
