//! 右侧面板：信息、新对局、AI、残局、联机、棋谱窗口与帮助。

use xq_core::{Color, Piece, PieceKind, Square, Status};
use xq_play::{PeerStatus, StrengthLevel, format_clock};

use crate::actions::{HANDICAP_PRESETS, LOW_TIME_WARNING_MS, NavAction, PendingAction};
use crate::app::{Mode, TimeControlChoice, XiangqiApp};
use crate::labels::{color_name, eval_text, peer_text, status_text, strength_name};
use crate::prefs::EnginePrefs;
use crate::theme::{Theme, ThemeKind};

/// 残局面板中的操作。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PuzzleAction {
    /// 切换到第 `index` 道题。
    Select(usize),
    /// 显示下一手提示。
    Hint,
    /// 重置当前题目。
    Reset,
    /// 跳到下一道未解题目。
    Next,
}

/// 棋谱窗口中的按钮动作。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RecordAction {
    /// 用当前对局刷新文本框。
    Refresh,
    /// 复制文本框内容到剪贴板。
    Copy,
    /// 复制中文记谱到剪贴板。
    CopyChinese,
    /// 按文本框内容导入棋谱。
    Import,
    /// 把当前对局保存到文件。
    Save,
    /// 从文件读取对局。
    Load,
}

/// 把文本标签标记为无障碍实时区域，读屏会主动播报。
///
/// 普通文本标签在无障碍树中是 `Label` 角色且文本写入 value；这里改为
/// `Status` 角色与 label，并清空 value，避免读屏重复朗读。
fn mark_live_status(ui: &egui::Ui, response: &egui::Response, text: &str) {
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_role(egui::Role::Status);
        node.set_label(text);
        node.clear_value();
        node.set_live(egui::accesskit::Live::Polite);
    });
}

/// 显示键盘光标所在格，并作为实时区域供读屏播报。
///
/// 仅在使用键盘走查棋盘时显示，避免鼠标用户看到冗余信息；方向键每次移动
/// 都会更新标签，读屏据此朗读当前格的棋子或「空位」。
fn draw_cursor_status(app: &XiangqiApp, ui: &mut egui::Ui) {
    if !app.cursor_visible {
        return;
    }
    let text = match app.position().board().piece_at(app.cursor) {
        Some(piece) => format!("光标：{} {}", app.cursor, crate::labels::piece_text(piece)),
        None => format!("光标：{} 空位", app.cursor),
    };
    let response = ui.small(text.clone());
    mark_live_status(ui, &response, &text);
}

/// 显示上一步的中文记谱，并作为实时区域供读屏播报。
///
/// 人机与本地对局中双方每一步都会更新该行，读屏用户无需主动重读棋盘
/// 即可知道刚才走的是哪一步；开局无着法时不显示。
fn draw_last_move(app: &mut XiangqiApp, ui: &mut egui::Ui) {
    if let Some(notation) = app.last_move_notation() {
        let text = format!("上一步：{notation}");
        let response = ui.small(text.clone());
        mark_live_status(ui, &response, &text);
    }
}

/// 显示当前选中子与其合法落点，并作为实时区域供读屏播报。
///
/// 选中时播报一次即可让盲人玩家知道能走哪些格；落点过多时只列前 10 个。
fn draw_selection_status(app: &XiangqiApp, ui: &mut egui::Ui) {
    let Some(from) = app.selected else {
        return;
    };
    let Some(piece) = app.position().board().piece_at(from) else {
        return;
    };
    let mut text = format!("已选中：{from} {}", crate::labels::piece_text(piece));
    if app.legal_targets.is_empty() {
        text.push_str("，没有合法走法");
    } else {
        let listed: Vec<String> = app
            .legal_targets
            .iter()
            .take(10)
            .map(ToString::to_string)
            .collect();
        text.push_str(&format!(
            "，可走 {} 处：{}",
            app.legal_targets.len(),
            listed.join("、")
        ));
        if app.legal_targets.len() > 10 {
            text.push_str(" 等");
        }
    }
    let response = ui.small(text.clone());
    mark_live_status(ui, &response, &text);
}

/// 绘制置顶的状态消息。
///
/// 消息紧贴顶部状态行，滚动面板时也始终可见；同时作为无障碍实时区域
/// （`aria-live=polite`）暴露，将军、终局与错误出现时读屏会主动宣读。
fn draw_status_message(ui: &mut egui::Ui, message: Option<&str>, theme: &Theme) {
    let Some(text) = message else {
        return;
    };
    ui.horizontal_wrapped(|ui| {
        let response = ui.colored_label(theme.selected, text);
        mark_live_status(ui, &response, text);
    });
}

/// 绘制「新对局」区：模式、档位与主操作。
///
/// 该区固定在面板顶部，保证「开始」在 800×600 首屏可见，并与普通按钮有主次。
fn draw_new_game_section(app: &mut XiangqiApp, ui: &mut egui::Ui, theme: &Theme) {
    ui.add_space(6.0);
    ui.separator();
    ui.label("新对局");
    ui.horizontal(|ui| {
        ui.selectable_value(&mut app.new_mode, Mode::Local, "本地");
        ui.selectable_value(&mut app.new_mode, Mode::Ai, "人机");
    });
    // 标签统一左置并分列对齐，避免同一面板里控件与文字左右摇摆。
    egui::Grid::new("xq_new_game_grid")
        .num_columns(2)
        .spacing([8.0, 6.0])
        .show(ui, |ui| {
            ui.label("时间制");
            egui::ComboBox::from_id_salt("xq_time_control")
                .selected_text(app.new_time_control.name())
                .show_ui(ui, |ui| {
                    for candidate in TimeControlChoice::ALL {
                        ui.selectable_value(&mut app.new_time_control, candidate, candidate.name());
                    }
                    let is_custom =
                        matches!(app.new_time_control, TimeControlChoice::Custom { .. });
                    if ui.selectable_label(is_custom, "自定义…").clicked() && !is_custom {
                        app.new_time_control = TimeControlChoice::Custom {
                            minutes: 15,
                            increment: 10,
                        };
                    }
                });
            ui.end_row();
            if let TimeControlChoice::Custom { minutes, increment } = &mut app.new_time_control {
                ui.label("具体时间");
                ui.horizontal(|ui| {
                    ui.add(egui::DragValue::new(minutes).range(1..=180).suffix(" 分"));
                    ui.add(egui::DragValue::new(increment).range(0..=60).suffix(" 秒"));
                });
                ui.end_row();
            }
            if app.new_mode == Mode::Ai {
                ui.label("AI 执方");
                egui::ComboBox::from_id_salt("xq_ai_color")
                    .selected_text(color_name(app.new_ai_color))
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut app.new_ai_color, Color::Red, "红方");
                        ui.selectable_value(&mut app.new_ai_color, Color::Black, "黑方");
                    });
                ui.end_row();
                ui.label("棋力");
                egui::ComboBox::from_id_salt("xq_strength")
                    .selected_text(strength_name(app.new_strength))
                    .show_ui(ui, |ui| {
                        for candidate in StrengthLevel::ALL {
                            ui.selectable_value(
                                &mut app.new_strength,
                                candidate,
                                strength_name(candidate),
                            );
                        }
                    });
                ui.end_row();
            }
        });
    if app.new_mode == Mode::Ai {
        ui.small(app.new_strength.description());
        ui.small("人机统一使用专业引擎（Pikafish）；未连接时无法开始。");
        ui.horizontal(|ui| {
            ui.label("引擎路径");
            let width = (ui.available_width() - 8.0).max(80.0);
            ui.add(
                egui::TextEdit::singleline(&mut app.engine_bin_text)
                    .desired_width(width)
                    .hint_text("留空自动查找 engine\\pikafish\\"),
            );
        });
        ui.horizontal_wrapped(|ui| {
            if ui.button("检测引擎").clicked() {
                app.refresh_engine_status();
            }
            if ui.button("重连引擎").clicked() {
                app.reconnect_engine();
            }
            let color = if app.engine_ready {
                theme.selected
            } else {
                theme.red_piece_fg
            };
            // 状态只显示「已连接/未连接」，完整版本与路径放在悬停提示里。
            let short = if app.engine_ready {
                "已连接"
            } else {
                "未连接"
            };
            ui.colored_label(color, short)
                .on_hover_text(&app.engine_status);
        });
        if app.ai_paused() {
            ui.colored_label(
                theme.red_piece_fg,
                "引擎异常：对局已暂停，可重连、更换引擎或认输",
            );
        }
        if app.new_strength.is_external() {
            ui.small("「自定义」受以下深度、时间与线程上限约束，并非字面无限。");
            let mut custom = app.engine_prefs.is_some();
            if ui.checkbox(&mut custom, "自定义深度、时间、线程").changed() {
                app.engine_prefs = if custom {
                    Some(EnginePrefs::for_level(app.new_strength))
                } else {
                    None
                };
            }
            if let Some(engine) = app.engine_prefs.as_mut() {
                ui.horizontal(|ui| {
                    ui.label("深度");
                    ui.add(egui::DragValue::new(&mut engine.depth).range(1..=128));
                });
                ui.horizontal(|ui| {
                    ui.label("时间（ms）");
                    ui.add(egui::DragValue::new(&mut engine.time_ms).range(50..=600_000));
                });
                ui.horizontal(|ui| {
                    ui.label("线程");
                    ui.add(egui::DragValue::new(&mut engine.threads).range(1..=64));
                });
                ui.small("线程仅对外部 Pikafish 生效");
            }
        }
    }
    egui::CollapsingHeader::new("起始局面（FEN）").show(ui, |ui| {
        let width = (ui.available_width() - 8.0).max(120.0);
        ui.add(
            egui::TextEdit::singleline(&mut app.start_fen_text)
                .desired_width(width)
                .hint_text("粘贴完整 FEN，例如标准开局"),
        );
        ui.horizontal_wrapped(|ui| {
            if ui.button("应用并重开").clicked() {
                app.apply_start_fen();
            }
            if ui.button("标准开局").clicked() {
                app.apply_standard_start();
            }
            if ui.small_button("填入当前局面").clicked() {
                app.fill_start_fen_from_current();
            }
            if ui.button("可视化摆棋").clicked() {
                app.open_board_editor();
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.small("常用让子：");
            for (label, fen) in HANDICAP_PRESETS {
                if ui.small_button(label).clicked() {
                    app.apply_handicap_preset(fen);
                }
            }
        });
        ui.small("自定义局面不会跨启动保存；重开会保留该起始局面。");
    });
    // 主操作：整宽实心按钮，普通按钮保持默认外观。
    let start = egui::Button::new(egui::RichText::new("开始").strong().color(theme.panel_bg))
        .fill(theme.selected)
        .min_size(egui::vec2(ui.available_width(), 30.0));
    if ui.add(start).clicked() {
        app.request_start_new_game();
    }
    if ui.button("残局挑战").clicked() {
        app.start_puzzle();
    }
}

/// 绘制紧凑的首启欢迎卡：说明入口、操作与辅助功能。
fn draw_welcome_card(app: &mut XiangqiApp, ui: &mut egui::Ui, theme: &Theme) {
    let tokens = theme.tokens;
    egui::Frame::NONE
        .fill(theme.board_bg)
        .stroke(egui::Stroke::new(1.0, theme.board_border))
        .corner_radius(egui::CornerRadius::same(tokens.radius_sm as u8))
        .inner_margin(egui::Margin::same(tokens.space_sm as i8))
        .show(ui, |ui| {
            ui.strong("欢迎使用中国象棋");
            ui.small("选模式与棋力 → 开始。");
            ui.small("鼠标拖动或点选棋子落子；方向键移动，Enter 或空格选子与落子。");
            ui.small("「提示」给出建议，「棋谱」可复盘与导入导出。");
            if ui.button("开始体验").clicked() {
                app.dismiss_welcome();
            }
        });
    ui.add_space(tokens.space_xs);
}

/// 绘制右侧信息面板。
pub(crate) fn draw_panel(app: &mut XiangqiApp, ui: &mut egui::Ui, theme: &Theme) {
    egui::ScrollArea::vertical()
        .id_salt("xq_panel")
        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            // 给滚动条预留宽度，避免右侧文字被裁掉半个字或竖排。
            let bar = ui.spacing().scroll.bar_width;
            ui.set_max_width((ui.available_width() - bar).max(120.0));
            ui.heading("中国象棋");
            // 始终可见的对局状态：模式、状态、走子方；有评估时附在末尾。
            let status = app.status();
            let mut line = app.mode.name().to_string();
            if status.is_over() {
                // 终局后不再显示「轮到」，避免误以为还能继续走子。
                line.push_str(" · ");
                line.push_str(&status_text(status));
            } else {
                if status != Status::Ongoing {
                    line.push_str(" · ");
                    line.push_str(&status_text(status));
                }
                line.push_str(" · 轮到");
                line.push_str(color_name(app.position().side_to_move()));
                if app.show_eval
                    && let Some(eval) = app.eval()
                    && eval.fen == app.position().to_fen()
                    && let Some(text) = eval_text(eval.score_cp, eval.side_to_move)
                {
                    line.push_str(" · 评估 ");
                    line.push_str(&text);
                }
            }
            ui.small(line);
            draw_last_move(app, ui);
            draw_cursor_status(app, ui);
            draw_selection_status(app, ui);
            ui.add_space(4.0);
            draw_status_message(ui, app.message.as_deref(), theme);
            if app.welcome_pending {
                draw_welcome_card(app, ui, theme);
            }
            if app.recovery_pending {
                ui.horizontal_wrapped(|ui| {
                    ui.label("发现未完成对局");
                    if ui.button("继续").clicked() {
                        app.resume_recovery();
                    }
                    if ui.button("放弃").clicked() {
                        app.discard_recovery();
                    }
                });
            }
            // 主操作区置于首屏：配置档位后无需滚动即可看到「开始」。
            draw_new_game_section(app, ui, theme);
            ui.add_space(4.0);
            ui.separator();
            if !app.recent_games.is_empty() {
                egui::CollapsingHeader::new("最近对局").show(ui, |ui| {
                    let recent = app.recent_games.clone();
                    for (name, path) in recent {
                        if ui.button(name).clicked() {
                            app.record_file_path = path.display().to_string();
                            app.load_record_file();
                        }
                    }
                });
            }
            if let Some(clock) = app.clock() {
                ui.horizontal(|ui| {
                    let red = format!("红 {}", format_clock(clock.red_ms));
                    let black = format!("黑 {}", format_clock(clock.black_ms));
                    let over = app.status().is_over();
                    let warning = egui::Color32::from_rgb(225, 55, 45);
                    let red_low = !over && clock.red_ms <= LOW_TIME_WARNING_MS;
                    let black_low = !over && clock.black_ms <= LOW_TIME_WARNING_MS;
                    let red_text = if red_low {
                        egui::RichText::new(red).strong().color(warning)
                    } else if clock.active == Some(Color::Red) {
                        egui::RichText::new(red).strong().color(theme.red_piece_fg)
                    } else {
                        egui::RichText::new(red).color(theme.red_piece_fg)
                    };
                    let black_text = if black_low {
                        egui::RichText::new(black).strong().color(warning)
                    } else if clock.active == Some(Color::Black) {
                        egui::RichText::new(black)
                            .strong()
                            .color(theme.black_piece_fg)
                    } else {
                        egui::RichText::new(black).color(theme.black_piece_fg)
                    };
                    ui.label(red_text);
                    ui.label("·");
                    ui.label(black_text);
                    if !app.status().is_over() {
                        let label = if clock.active.is_some() {
                            "暂停计时"
                        } else {
                            "继续计时"
                        };
                        if ui.small_button(label).clicked() {
                            app.toggle_clock();
                        }
                    }
                });
            }

            let (red_lost, black_lost) = app.captured_pieces();
            if !red_lost.is_empty() || !black_lost.is_empty() {
                ui.horizontal_wrapped(|ui| {
                    ui.label("被吃：");
                    if !red_lost.is_empty() {
                        ui.colored_label(
                            theme.red_piece_fg,
                            format!("红 {}", red_lost.iter().collect::<String>()),
                        );
                    }
                    if !black_lost.is_empty() {
                        ui.colored_label(
                            theme.black_piece_fg,
                            format!("黑 {}", black_lost.iter().collect::<String>()),
                        );
                    }
                });
            }
            let balance = app.material_balance();
            if balance.abs() < 0.05 {
                ui.small("子力差：均势");
            } else {
                ui.small(format!(
                    "子力差：{} {:+.1}",
                    if balance > 0.0 { "红方" } else { "黑方" },
                    balance.abs()
                ));
            }
            ui.horizontal_wrapped(|ui| {
                let mut sound_on = app.sound.enabled();
                if ui.checkbox(&mut sound_on, "音效").changed() {
                    app.set_sound_enabled(sound_on);
                }
                if ui.small_button("试听").clicked() {
                    app.play_sound_test();
                }
            });
            ui.horizontal_wrapped(|ui| {
                // 音量单独占一行：窄面板下与「音效/试听」同排会把「音量」挤出右缘。
                let mut volume = app.sound.volume();
                ui.spacing_mut().slider_width = 56.0;
                if ui
                    .add(egui::Slider::new(&mut volume, 0..=100).text("音量"))
                    .changed()
                {
                    app.set_sound_volume(volume);
                }
            });
            ui.horizontal_wrapped(|ui| {
                let mut flipped = app.board_flipped;
                if ui.checkbox(&mut flipped, "翻转棋盘").changed() {
                    app.set_board_flipped(flipped);
                }
                let mut reduce_motion = app.reduce_motion;
                if ui.checkbox(&mut reduce_motion, "减少动效").changed() {
                    app.set_reduce_motion(reduce_motion);
                }
                let mut show_eval = app.show_eval;
                if ui.checkbox(&mut show_eval, "显示评估").changed() {
                    app.set_show_eval(show_eval);
                }
                let mut show_coords = app.show_coords;
                if ui.checkbox(&mut show_coords, "显示坐标").changed() {
                    app.set_show_coords(show_coords);
                }
            });
            if let Some(note) = app.sound_test_note {
                // 就地反馈：面板内容较长时，底部「提示」可能不在视野内。
                // 同时作为实时区域，读屏会播报试听结果。
                let response = ui.small(note);
                mark_live_status(ui, &response, note);
            }

            if app.is_thinking() {
                ui.add_space(2.0);
                ui.horizontal(|ui| {
                    // 动态指示让长时间搜索也能看出程序仍在工作。
                    ui.add(egui::Spinner::new().size(12.0).color(theme.selected));
                    // 思考开始/结束本身也应可被读屏感知，避免人类落子后陷入静默。
                    let response = ui.colored_label(theme.selected, "AI 思考中…");
                    mark_live_status(ui, &response, "AI 思考中");
                });
            } else if let Some(color) = app.ai_color() {
                ui.small(format!("AI 执{}", color_name(color)));
            }

            if app.is_ai() {
                let text = app
                    .engine_note()
                    .unwrap_or_else(|| app.engine_label().to_string());
                ui.label(format!("引擎：{text}"));
            }

            ui.add_space(2.0);
            ui.horizontal_wrapped(|ui| {
                if ui.button("悔棋").clicked() {
                    app.undo();
                }
                if ui.button("重开").clicked() {
                    if app.ply() > 0 {
                        app.request_confirm(PendingAction::Restart);
                    } else {
                        app.restart();
                    }
                }
                if app.mode != Mode::Puzzle {
                    let label = if app.hint_pending() {
                        "取消提示"
                    } else {
                        "提示"
                    };
                    if ui.button(label).clicked() {
                        app.show_hint();
                    }
                }
                if ui.button("复制 FEN").clicked() {
                    app.copy_position_fen(ui.ctx());
                }
                if app.is_ai() && ui.button("退出对局").clicked() {
                    app.request_confirm(PendingAction::LeaveAiGame);
                }
            });
            if !app.status().is_over() && app.mode != Mode::Puzzle {
                ui.horizontal(|ui| {
                    if ui.button("认输").clicked() {
                        app.request_confirm(PendingAction::Resign);
                    }
                    if ui.button("提和").clicked() {
                        app.offer_draw();
                    }
                });
            }
            if let Some(by) = app.draw_offer() {
                ui.horizontal_wrapped(|ui| {
                    ui.colored_label(theme.selected, format!("{}提议和棋", color_name(by)));
                    if ui.button("接受").clicked() {
                        app.accept_draw();
                    }
                    if ui.button("拒绝").clicked() {
                        app.decline_draw();
                    }
                });
            }

            if app.status().is_over() {
                ui.add_space(2.0);
                if ui.button("再来一局").clicked() {
                    app.restart();
                }
            }

            ui.add_space(6.0);
            ui.separator();
            if let Some(ply) = app.fork_notice {
                ui.colored_label(theme.last_move, format!("已从第 {ply} 手分叉"));
            }

            ui.add_space(6.0);
            ui.separator();
            ui.label("棋谱");
            let cursor = app.ply();
            let lines = app.move_lines();
            let review = app.review.clone();
            let mut jump = None;
            egui::ScrollArea::vertical()
                .id_salt("xq_move_list")
                .max_height(150.0)
                .show(ui, |ui| {
                    if lines.is_empty() {
                        ui.colored_label(theme.muted_text, "尚无着法");
                    }
                    for (ply, side, text) in &lines {
                        let color = match side {
                            Color::Red => theme.red_piece_fg,
                            Color::Black => theme.black_piece_fg,
                        };
                        let text = match review.iter().find(|mark| mark.ply + 1 == *ply) {
                            Some(mark) => {
                                let best = mark
                                    .best_move
                                    .as_ref()
                                    .map_or_else(String::new, |mv| format!("；推荐 {mv}"));
                                format!("{text} ⚠ {}：{}{best}", mark.severity.label(), mark.reason)
                            }
                            None => text.clone(),
                        };
                        let rich = egui::RichText::new(text).color(color);
                        if ui.selectable_label(cursor == *ply, rich).clicked() {
                            jump = Some(*ply);
                        }
                    }
                });
            if let Some(ply) = jump {
                app.goto_ply(ply);
            }
            ui.horizontal(|ui| {
                let label = if app.is_reviewing() {
                    "分析中…"
                } else {
                    "分析复盘"
                };
                if ui
                    .add_enabled(!app.is_reviewing(), egui::Button::new(label))
                    .clicked()
                {
                    app.analyze_review();
                }
                if app.is_reviewing() {
                    ui.spinner();
                }
            });
            if app.review_curve.len() > 1 {
                draw_review_curve(app, ui, theme);
            }
            if !app.review.is_empty() {
                let blunders = app
                    .review
                    .iter()
                    .filter(|mark| mark.severity == xq_play::ReviewSeverity::Blunder)
                    .count();
                ui.small(format!(
                    "共 {} 处失误，其中严重失误 {} 处",
                    app.review.len(),
                    blunders
                ));
                if let Some(next) = app.review.iter().find(|mark| mark.ply + 1 > app.ply())
                    && ui
                        .button(format!("跳到下一失误（第 {} 手）", next.ply + 1))
                        .clicked()
                {
                    app.goto_ply(next.ply + 1);
                }
            }

            let mut nav = None;
            ui.horizontal(|ui| {
                if ui.button("首").clicked() {
                    nav = Some(NavAction::First);
                }
                if ui.button("前").clicked() {
                    nav = Some(NavAction::Back);
                }
                if ui.button("后").clicked() {
                    nav = Some(NavAction::Forward);
                }
                if ui.button("末").clicked() {
                    nav = Some(NavAction::Last);
                }
            });
            if let Some(action) = nav {
                app.navigate(action);
            }
            if ui.button("棋谱窗口").clicked() {
                app.show_record_window = true;
                app.record_text = app.export_text();
                app.import_error = None;
            }

            ui.add_space(6.0);
            ui.separator();
            ui.label(format!("主题：{}", app.theme_kind.name()));
            let mut kind = app.theme_kind;
            ui.horizontal_wrapped(|ui| {
                for candidate in ThemeKind::ALL {
                    ui.selectable_value(&mut kind, candidate, candidate.name());
                }
            });
            app.set_theme(kind);

            ui.add_space(6.0);
            ui.separator();
            ui.label("帮助");
            ui.small("方向键移动光标，Enter 或空格选子与落子");
            ui.small("Esc 取消选择或退出，U 悔棋，R 重开，T 切换主题");
            ui.small("Tab 切换控件焦点，Esc 返回棋盘；H 提示，F 翻转棋盘，V 朗读局面");
            ui.small("文本输入时快捷键暂停；Esc 优先关闭弹窗");
            ui.small("鼠标拖动棋子落子，或点击选中后再点合法落点；右键取消选中");
            ui.small("点击棋谱中的着法可复盘，历史位置落子会分叉");
            ui.small("人机引擎随应用分发于 engine\\pikafish\\，路径留空即自动查找");
            ui.small("规则：长将、长杀、长捉、一将一捉、一将一杀、一杀一捉判负");
            ui.small("未覆盖：自毙、献兼捉、多步将军得子、深远杀");
            ui.small("反杀：校验两步内连续将军的强制杀；更深或非将军强制反杀未覆盖");
            if ui.button("查看引导").clicked() {
                app.welcome_pending = true;
            }
            // 底部留白，滚动到末尾时最后一个按钮不贴窗口边缘。
            ui.add_space(8.0);
        });
}

/// 绘制危险操作确认对话框：确认前不改变对局状态。
pub(crate) fn draw_confirm_dialog(app: &mut XiangqiApp, ui: &egui::Ui) {
    let Some(action) = app.pending_action else {
        return;
    };
    let mut confirm = false;
    let mut cancel = false;
    let focus_cancel = app.confirm_focus_pending;
    egui::Modal::new(egui::Id::unique("xq_confirm_dialog")).show(ui.ctx(), |ui| {
        ui.strong("请确认");
        ui.label(action.prompt());
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            let cancel_response = ui.button("取消");
            if focus_cancel {
                cancel_response.request_focus();
            }
            if cancel_response.clicked() {
                cancel = true;
            }
            if ui.button("确认").clicked() {
                confirm = true;
            }
        });
    });
    app.confirm_focus_pending = false;
    if confirm {
        app.confirm_pending();
    }
    if cancel {
        app.cancel_confirm();
    }
}

/// 绘制联机的匹配入口：服务地址、快速匹配按钮与状态。
pub(crate) fn draw_lan_setup(app: &mut XiangqiApp, ui: &mut egui::Ui, theme: &Theme) {
    let mut start = false;
    let mut leave = false;
    let mut host = false;
    let mut join = false;
    let local_addr = app.game.snapshot().local_addr;
    egui::ScrollArea::vertical()
        .id_salt("xq_lan_setup")
        .show(ui, |ui| {
            ui.heading("联机对战");
            ui.add_space(4.0);
            draw_status_message(ui, app.message.as_deref(), theme);
            ui.label("通过匹配服务快速找到对手：房主执红，客户端执黑。");
            ui.colored_label(theme.muted_text, "局域网/可达主机（无公网中继）");
            ui.add_space(6.0);
            match &app.identity_display_name {
                Some(name) => {
                    ui.label(format!("我的标识：{name}"));
                }
                None => {
                    ui.colored_label(theme.muted_text, "未识别设备");
                }
            }
            ui.add_space(6.0);
            ui.separator();
            ui.label("局域网直连");
            ui.horizontal(|ui| {
                ui.label("监听端口：");
                ui.add(
                    egui::TextEdit::singleline(&mut app.lan_port)
                        .desired_width(90.0)
                        .hint_text("9527"),
                );
                if ui.button("创建房间").clicked() {
                    host = true;
                }
            });
            if let Some(addr) = local_addr.as_deref() {
                ui.label(format!("监听：{addr}"));
                if let Some(port) = addr.rsplit(':').next() {
                    ui.label(format!("本机联调：127.0.0.1:{port}"));
                }
                ui.small("对手需填写你的局域网 IP 与端口");
            }
            ui.horizontal(|ui| {
                ui.label("对手地址：");
                ui.add(
                    egui::TextEdit::singleline(&mut app.lan_peer_addr)
                        .desired_width(220.0)
                        .hint_text("127.0.0.1:9527"),
                );
                if ui.button("加入房间").clicked() {
                    join = true;
                }
            });

            ui.add_space(6.0);
            ui.separator();
            ui.horizontal(|ui| {
                ui.label("匹配服务地址：");
                ui.add(
                    egui::TextEdit::singleline(&mut app.hub_addr)
                        .desired_width(220.0)
                        .hint_text("127.0.0.1:9000"),
                );
            });

            let matching = app.game.snapshot().peer == PeerStatus::Matching;
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(!matching, egui::Button::new("快速匹配"))
                    .clicked()
                {
                    start = true;
                }
                if ui.button("返回").clicked() {
                    leave = true;
                }
            });
            if matching {
                ui.colored_label(theme.selected, "正在匹配…");
            }
            ui.label(format!("状态：{}", app.lan_status));

            ui.add_space(6.0);
            ui.separator();
            ui.label(format!("主题：{}", app.theme_kind.name()));
            let mut kind = app.theme_kind;
            ui.horizontal_wrapped(|ui| {
                for candidate in ThemeKind::ALL {
                    ui.selectable_value(&mut kind, candidate, candidate.name());
                }
            });
            app.set_theme(kind);

            ui.add_space(6.0);
            ui.separator();
            ui.label("帮助");
            ui.small("匹配成功后显示棋盘；等待对手连接期间不能走子");
            ui.small("对局中一方断开时，另一方会收到断线提示并禁止继续落子");
            ui.small("Esc 退出，T 切换主题");
        });

    if host {
        app.host_lan_room();
    }
    if join {
        app.join_lan_room();
    }
    if start {
        app.start_quick_match();
    }
    if leave {
        app.leave_lan();
    }
}

/// 绘制联机对局面板：角色、执方、连接与走子状态。
pub(crate) fn draw_online_panel(app: &mut XiangqiApp, ui: &mut egui::Ui, theme: &Theme) {
    let snapshot = app.game.snapshot();
    let Some(role) = snapshot.role else {
        return;
    };
    let my_color = snapshot.my_color;
    let peer = snapshot.peer;
    let pending = snapshot.pending;
    let request = snapshot.request;
    let pending_request = snapshot.pending_request;
    let side = snapshot.position.side_to_move();
    let status = snapshot.status;
    let local_addr = snapshot.local_addr.clone();
    let lines = app.move_lines();
    let message = app.message.clone();
    let mut undo = false;
    let mut restart = false;
    let mut accept = false;
    let mut decline = false;
    let mut leave = false;

    egui::ScrollArea::vertical()
        .id_salt("xq_online_panel")
        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible)
        .show(ui, |ui| {
            ui.heading("联机对战");
            ui.add_space(4.0);
            ui.label(format!("角色：{}", role.name()));
            ui.label(format!("你执：{}", my_color.map_or("—", color_name)));
            if !status.is_over() {
                ui.label(format!("走子方：{}", color_name(side)));
            }
            ui.label(format!("状态：{}", status_text(status)));
            ui.label(format!("连接：{}", peer_text(&peer, Some(role))));
            ui.label(format!("联机状态：{}", app.lan_status));
            draw_status_message(ui, message.as_deref(), theme);
            if matches!(peer, PeerStatus::Disconnected(_)) {
                ui.small("断线后当前房间无法继续；请「断开并返回」后重新创建/加入房间或快速匹配。");
            }
            if let Some(addr) = local_addr.as_deref() {
                ui.label(format!("监听：{addr}"));
                if let Some(port) = addr.rsplit(':').next() {
                    ui.label(format!("本机联调：127.0.0.1:{port}"));
                }
                ui.small("对手需填写你的局域网 IP 与端口");
            }
            ui.colored_label(theme.muted_text, "局域网/可达主机（无公网中继）");
            if let Some(kind) = request {
                ui.colored_label(
                    theme.selected,
                    format!("对手请求{}，是否同意？", kind.name()),
                );
                ui.horizontal(|ui| {
                    if ui.button("同意").clicked() {
                        accept = true;
                    }
                    if ui.button("拒绝").clicked() {
                        decline = true;
                    }
                });
            } else if let Some(kind) = pending_request {
                ui.colored_label(
                    theme.selected,
                    format!("已请求{}，等待对手确认…", kind.name()),
                );
            } else if pending {
                ui.colored_label(theme.selected, "已发送走子，等待对手确认…");
            } else if peer == PeerStatus::Connected && !status.is_over() && Some(side) == my_color {
                ui.colored_label(theme.legal_target, "轮到你走子");
            }

            ui.add_space(2.0);
            ui.horizontal(|ui| {
                if ui.button("悔棋").clicked() {
                    undo = true;
                }
                if ui.button("重开").clicked() {
                    restart = true;
                }
                if ui.button("断开并返回").clicked() {
                    leave = true;
                }
            });

            ui.add_space(6.0);
            ui.separator();
            ui.label("棋谱");
            egui::ScrollArea::vertical()
                .id_salt("xq_online_move_list")
                .max_height(150.0)
                .show(ui, |ui| {
                    if lines.is_empty() {
                        ui.colored_label(theme.muted_text, "尚无着法");
                    }
                    for (_, side, text) in &lines {
                        let color = match side {
                            Color::Red => theme.red_piece_fg,
                            Color::Black => theme.black_piece_fg,
                        };
                        ui.label(egui::RichText::new(text).color(color));
                    }
                });

            ui.add_space(6.0);
            ui.separator();
            ui.label(format!("主题：{}", app.theme_kind.name()));
            let mut kind = app.theme_kind;
            ui.horizontal_wrapped(|ui| {
                for candidate in ThemeKind::ALL {
                    ui.selectable_value(&mut kind, candidate, candidate.name());
                }
            });
            app.set_theme(kind);

            ui.add_space(6.0);
            ui.separator();
            ui.label("帮助");
            ui.small("拖动棋子或依次点击起点与终点落子；房主校验后同步给对手");
            ui.small("悔棋/重开由房主确认或直接执行；对手请求时在面板中同意或拒绝");
            ui.small("Esc 退出，T 切换主题");
        });

    if accept {
        app.accept_request();
    }
    if decline {
        app.decline_request();
    }
    if undo {
        app.undo();
    }
    if restart {
        app.restart();
    }
    if leave {
        app.leave_lan();
    }
}

/// 绘制残局面板：题目列表、当前题目信息、提示与进度操作。
pub(crate) fn draw_puzzle_panel(app: &mut XiangqiApp, ui: &mut egui::Ui, theme: &Theme) {
    let mut action = None;
    let puzzle = app.game.snapshot().puzzle;
    let current = puzzle.as_ref().map(|puzzle| puzzle.id.clone());
    let items = puzzle
        .as_ref()
        .map(|puzzle| puzzle.items.clone())
        .unwrap_or_default();
    let cumulative_hints = puzzle
        .as_ref()
        .and_then(|puzzle| {
            app.puzzle_progress()
                .and_then(|progress| progress.hints.get(&puzzle.id).copied())
        })
        .unwrap_or(0);
    let current_difficulty = puzzle.as_ref().and_then(|puzzle| {
        items
            .iter()
            .find(|item| item.id == puzzle.id)
            .and_then(|item| item.difficulty.clone())
    });
    let hint_text = app.puzzle_hint.clone();
    let message = app.message.clone();
    let solved = app.puzzle_solved();

    egui::ScrollArea::vertical()
        .id_salt("xq_puzzle_panel")
        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible)
        .show(ui, |ui| {
            ui.heading("残局挑战");
            ui.add_space(4.0);
            draw_last_move(app, ui);
            draw_cursor_status(app, ui);
            draw_selection_status(app, ui);
            draw_status_message(ui, message.as_deref(), theme);
            ui.label("全部题目");
            egui::ScrollArea::vertical()
                .id_salt("xq_puzzle_list")
                .max_height(220.0)
                .show(ui, |ui| {
                    for (index, item) in items.iter().enumerate() {
                        let mark = if item.solved { " ✓" } else { "" };
                        let difficulty = item.difficulty.as_deref().unwrap_or("未标注");
                        let text = format!("{}{} · {}", item.name, mark, difficulty);
                        let selected = current.as_deref() == Some(item.id.as_str());
                        if ui.selectable_label(selected, text).clicked() {
                            action = Some(PuzzleAction::Select(index));
                        }
                    }
                });

            ui.add_space(6.0);
            ui.separator();
            match puzzle.as_ref() {
                Some(puzzle) => {
                    ui.label(format!("题目：{}", puzzle.name));
                    ui.label(format!("目标：{}", puzzle.objective));
                    if let Some(difficulty) = &current_difficulty {
                        ui.small(format!("难度：{difficulty}"));
                    }
                    ui.label(format!("进度：{}/{}", puzzle.step, puzzle.total));
                    ui.label(format!("本次提示：{} 次", puzzle.hints_used));
                    ui.small(format!("累计提示：{cumulative_hints} 次"));
                }
                None => {
                    ui.colored_label(theme.muted_text, "请选择一道残局题");
                }
            }

            ui.horizontal(|ui| {
                if ui.button("提示").clicked() {
                    action = Some(PuzzleAction::Hint);
                }
                if ui.button("重置").clicked() {
                    action = Some(PuzzleAction::Reset);
                }
            });
            if solved && ui.button("下一题").clicked() {
                action = Some(PuzzleAction::Next);
            }

            if let Some(text) = &hint_text {
                ui.colored_label(theme.selected, text);
            }
            if solved {
                ui.colored_label(theme.legal_target, "闯关成功，可进入下一题");
            }

            ui.add_space(6.0);
            ui.separator();
            ui.label(format!("主题：{}", app.theme_kind.name()));
            let mut kind = app.theme_kind;
            ui.horizontal_wrapped(|ui| {
                for candidate in ThemeKind::ALL {
                    ui.selectable_value(&mut kind, candidate, candidate.name());
                }
            });
            app.set_theme(kind);

            ui.add_space(6.0);
            ui.separator();
            ui.label("帮助");
            ui.small("拖动棋子或按参考解法依次点击起点与终点落子");
            ui.small("提示显示下一手的起点与终点；重置可重新作答");
            ui.small("Esc 退出，R 重置本题，T 切换主题");
            ui.small("Tab 切换控件焦点，Esc 返回棋盘；H 提示，F 翻转棋盘，V 朗读局面");
        });

    match action {
        Some(PuzzleAction::Select(index)) => {
            app.select_puzzle(index);
        }
        Some(PuzzleAction::Hint) => app.show_hint(),
        Some(PuzzleAction::Reset) => app.reset_puzzle(),
        Some(PuzzleAction::Next) => {
            app.next_puzzle();
        }
        None => {}
    }
}

/// 绘制可编辑的棋谱窗口：导出、导入与剪贴板复制。
pub(crate) fn draw_record_window(app: &mut XiangqiApp, ui: &mut egui::Ui, theme: &Theme) {
    if !app.show_record_window {
        return;
    }
    let mut open = app.show_record_window;
    let mut text = std::mem::take(&mut app.record_text);
    let error = app.import_error.clone();
    let mut action = None;
    egui::Window::new("棋谱")
        .open(&mut open)
        .resizable(true)
        .default_size([520.0, 420.0])
        .show(ui.ctx(), |ui| {
            ui.label("可编辑文本后导入；导出内容为类 PGN 文本。");
            ui.horizontal(|ui| {
                ui.label("文件");
                ui.add(
                    egui::TextEdit::singleline(&mut app.record_file_path)
                        .desired_width(320.0)
                        .hint_text("棋谱 JSON 文件路径"),
                );
            });
            ui.horizontal(|ui| {
                if ui.button("保存到文件").clicked() {
                    action = Some(RecordAction::Save);
                }
                if ui.button("从文件读取").clicked() {
                    action = Some(RecordAction::Load);
                }
            });
            egui::ScrollArea::vertical()
                .id_salt("xq_record_scroll")
                .max_height(300.0)
                .show(ui, |ui| {
                    ui.add(
                        egui::TextEdit::multiline(&mut text)
                            .desired_width(f32::INFINITY)
                            .desired_rows(14),
                    );
                });
            ui.horizontal(|ui| {
                if ui.button("刷新为当前棋谱").clicked() {
                    action = Some(RecordAction::Refresh);
                }
                if ui.button("复制棋谱文本").clicked() {
                    action = Some(RecordAction::Copy);
                }
                if ui.button("复制中文记谱").clicked() {
                    action = Some(RecordAction::CopyChinese);
                }
                if ui.button("从文本导入").clicked() {
                    action = Some(RecordAction::Import);
                }
            });
            if let Some(err) = &error {
                ui.colored_label(theme.selected, err);
            }
        });
    app.record_text = text;
    app.show_record_window = open;

    match action {
        Some(RecordAction::Refresh) => {
            app.record_text = app.export_text();
            app.import_error = None;
        }
        Some(RecordAction::Copy) => {
            ui.ctx().copy_text(app.record_text.clone());
            app.message = Some("棋谱已复制到剪贴板".to_string());
        }
        Some(RecordAction::CopyChinese) => {
            let text = app.export_chinese_text();
            ui.ctx().copy_text(text);
            app.message = Some("中文记谱已复制到剪贴板".to_string());
        }
        Some(RecordAction::Import) => {
            let text = app.record_text.clone();
            app.import_record(&text);
        }
        Some(RecordAction::Save) => app.save_record_file(),
        Some(RecordAction::Load) => app.load_record_file(),
        None => {}
    }
}

/// 绘制复盘子力差曲线。
fn draw_review_curve(app: &XiangqiApp, ui: &mut egui::Ui, theme: &Theme) {
    let (rect, _) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 56.0), egui::Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 4.0, theme.board_bg);
    let mid = rect.center().y;
    painter.line_segment(
        [egui::pos2(rect.left(), mid), egui::pos2(rect.right(), mid)],
        egui::Stroke::new(1.0, theme.muted_text),
    );
    let count = app.review_curve.len();
    let scale = app
        .review_curve
        .iter()
        .map(|value| value.abs())
        .max()
        .unwrap_or(1)
        .max(10) as f32;
    let points: Vec<egui::Pos2> = app
        .review_curve
        .iter()
        .enumerate()
        .map(|(index, value)| {
            let x = rect.left() + rect.width() * index as f32 / (count - 1).max(1) as f32;
            let y = mid - (*value as f32 / scale) * (rect.height() / 2.0 - 4.0);
            egui::pos2(x, y)
        })
        .collect();
    painter.add(egui::Shape::line(
        points,
        egui::Stroke::new(1.5, theme.last_move),
    ));
    ui.small("子力差曲线（红方视角，向上为红优）");
}

/// 绘制可视化摆棋弹窗；校验失败时保留弹窗并就地提示。
pub(crate) fn draw_board_editor(app: &mut XiangqiApp, ui: &egui::Ui, theme: &Theme) {
    let Some(mut editor) = app.editor.take() else {
        return;
    };
    let current = app.position();
    let mut start = false;
    let mut cancel = false;
    egui::Modal::new(egui::Id::unique("xq_board_editor")).show(ui.ctx(), |ui| {
        ui.set_min_width(380.0);
        ui.heading("摆棋");
        ui.label("选择棋子后点击棋盘放置；选择「擦除」清除格子。红方在下。");
        const KINDS: [PieceKind; 7] = [
            PieceKind::King,
            PieceKind::Advisor,
            PieceKind::Elephant,
            PieceKind::Horse,
            PieceKind::Chariot,
            PieceKind::Cannon,
            PieceKind::Pawn,
        ];
        for (label, color, fg) in [
            ("红方", Color::Red, theme.red_piece_fg),
            ("黑方", Color::Black, theme.black_piece_fg),
        ] {
            ui.horizontal_wrapped(|ui| {
                ui.label(label);
                for kind in KINDS {
                    let piece = Piece::new(color, kind);
                    let text = egui::RichText::new(piece.symbol().to_string())
                        .size(20.0)
                        .color(fg);
                    if ui
                        .selectable_label(editor.palette == Some(piece), text)
                        .clicked()
                    {
                        editor.palette = Some(piece);
                    }
                }
            });
        }
        ui.horizontal_wrapped(|ui| {
            if ui
                .selectable_label(editor.palette.is_none(), "擦除")
                .clicked()
            {
                editor.palette = None;
            }
            ui.separator();
            ui.radio_value(&mut editor.side_to_move, Color::Red, "红方先行");
            ui.radio_value(&mut editor.side_to_move, Color::Black, "黑方先行");
        });
        ui.separator();
        egui::ScrollArea::vertical()
            .max_height(340.0)
            .show(ui, |ui| {
                egui::Grid::new("xq_editor_grid")
                    .spacing([2.0, 2.0])
                    .show(ui, |ui| {
                        for rank in (0..10u8).rev() {
                            for file in 0..9u8 {
                                let square = Square { file, rank };
                                let piece = editor.board.get(square);
                                let mut text =
                                    egui::RichText::new(piece.map_or_else(String::new, |piece| {
                                        piece.symbol().to_string()
                                    }))
                                    .size(20.0);
                                if let Some(piece) = piece {
                                    text = text.color(match piece.color {
                                        Color::Red => theme.red_piece_fg,
                                        Color::Black => theme.black_piece_fg,
                                    });
                                }
                                if ui
                                    .add_sized([30.0, 30.0], egui::Button::new(text))
                                    .clicked()
                                {
                                    editor.place(square);
                                }
                            }
                            ui.end_row();
                        }
                    });
            });
        if let Some(error) = &editor.error {
            ui.colored_label(egui::Color32::from_rgb(200, 60, 60), error);
        }
        ui.horizontal_wrapped(|ui| {
            if ui.button("开始对局").clicked() {
                start = true;
            }
            if ui.button("标准开局").clicked() {
                editor.standard();
            }
            if ui.button("载入当前局面").clicked() {
                editor.load_from(&current);
            }
            if ui.button("清空").clicked() {
                editor.clear();
            }
            if ui.button("取消").clicked() {
                cancel = true;
            }
        });
    });
    if cancel {
        app.cancel_board_editor();
        return;
    }
    app.editor = Some(editor);
    if start {
        app.start_from_editor();
    }
}

#[cfg(test)]
mod tests {
    use xq_core::{Color, Position, parse_xiangqi_fen};
    use xq_play::{
        Command, EngineProfile, LadderConfig, MatchConfig, Mode as PlayMode, OnlineEvent,
        OnlineRole, PikafishConfig, Play, PlayEvent, StrengthLevel,
    };

    use super::*;
    use crate::app::XiangqiApp;
    use std::time::{Duration, Instant};

    use crate::test_support::{
        AiFixture, ai_fixture, app, app_with_mode, online_app, render, render_online_panel_text,
        render_panel_text, rendered_text,
    };

    #[test]
    fn lan_panel_renders_quick_match_text_at_sizes() {
        let mut app = app_with_mode(Mode::Lan);
        for (width, height) in [(640.0, 480.0), (1200.0, 800.0)] {
            let output = render(&mut app, width, height);
            assert!(!output.shapes.is_empty(), "{width}×{height} 应产生图元");
            let text = rendered_text(&output);
            assert!(text.contains("快速匹配"), "应包含「快速匹配」：{text}");
            assert!(text.contains("联机"), "应包含「联机」：{text}");
            assert!(
                text.contains("局域网/可达主机（无公网中继）"),
                "应说明联机范围：{text}"
            );
        }
    }

    #[test]
    fn lan_setup_panel_offers_direct_host_and_join() {
        let mut app = app_with_mode(Mode::Lan);
        let output = render(&mut app, 1200.0, 800.0);
        let text = rendered_text(&output);
        for needle in ["局域网直连", "创建房间", "加入房间", "快速匹配"] {
            assert!(text.contains(needle), "应包含「{needle}」：{text}");
        }
    }

    #[test]
    fn status_message_is_an_accessibility_live_region() {
        let mut app = app();
        app.message = Some("将军！".to_string());
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let theme = Theme::by_kind(app.theme_kind);
        let mut labels: Vec<String> = Vec::new();
        let mut live = None;
        for _ in 0..2 {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(360.0, 800.0),
                )),
                ..Default::default()
            };
            let mut output = ctx.run_pass(input, |ctx| {
                ctx.root_ui(|ui| {
                    ui.set_width(320.0);
                    draw_panel(&mut app, ui, &theme);
                });
            });
            output.textures_delta.clear();
            if let Some(update) = &output.platform_output.accesskit_update {
                labels = update
                    .nodes
                    .iter()
                    .filter_map(|(_, node)| node.label().map(str::to_string))
                    .collect();
                live = update
                    .nodes
                    .iter()
                    .find(|(_, node)| node.label() == Some("将军！"))
                    .map(|(_, node)| node.live());
                if live.is_some() {
                    break;
                }
            }
        }
        assert_eq!(
            live,
            Some(Some(egui::accesskit::Live::Polite)),
            "提示消息应作为实时区域，让读屏主动播报将军与终局；labels={labels:?}"
        );
    }

    #[test]
    fn online_panel_shows_lan_only_notice() {
        let (mut app, _events, _outbox) = online_app(OnlineRole::Host, Color::Red);
        let text = render_online_panel_text(&mut app, 320.0, 800.0);
        assert!(
            text.contains("局域网/可达主机（无公网中继）"),
            "联机对局面板应说明联机范围：{text}"
        );
    }

    #[test]
    fn online_panel_shows_host_listen_address() {
        let mut app = app_with_mode(Mode::Lan);
        app.lan_port = "0".to_string();
        app.host_lan_room();
        assert!(
            app.game.snapshot().local_addr.is_some(),
            "创建房间后应报告监听地址"
        );

        let text = render_online_panel_text(&mut app, 360.0, 800.0);
        assert!(text.contains("监听"), "联机对局面板应显示监听地址：{text}");
        assert!(text.contains("127.0.0.1:"), "应显示本机联调地址：{text}");
        assert!(
            text.contains("局域网 IP"),
            "应提示对手填写局域网 IP 与端口：{text}"
        );
    }

    #[test]
    fn lan_panel_shows_identity_display_name() {
        let mut app = app_with_mode(Mode::Lan);
        app.set_identity_display_name(Some("棋友-ab12cd".to_string()));
        let output = render(&mut app, 1200.0, 800.0);
        let text = rendered_text(&output);
        assert!(text.contains("我的标识"), "应包含「我的标识」：{text}");
        assert!(text.contains("棋友-ab12cd"), "应显示身份名：{text}");
    }

    #[test]
    fn lan_panel_without_identity_shows_unrecognized() {
        let mut app = app_with_mode(Mode::Lan);
        let output = render(&mut app, 1200.0, 800.0);
        let text = rendered_text(&output);
        assert!(
            text.contains("未识别设备"),
            "无身份应显示「未识别设备」：{text}"
        );
    }

    #[test]
    fn ai_panel_shows_engine_fallback_note() {
        // 注入一个不存在的引擎路径，保证「回退原因」分支与环境无关。
        let config = LadderConfig {
            profile: EngineProfile::for_level(StrengthLevel::L7),
            pikafish: PikafishConfig {
                path: Some("Z:/missing/pikafish.exe".into()),
                ..PikafishConfig::default()
            },
            limits: None,
        };
        let play = Play::new_configured(
            MatchConfig {
                mode: PlayMode::Ai {
                    ai_color: Color::Black,
                    strength: StrengthLevel::L7,
                },
                initial: Position::startpos(),
            },
            config,
        )
        .expect("人机对局构造不会失败");
        let mut app = XiangqiApp::from_play(play, Mode::Ai);
        let note = app.engine_note().expect("未配置专业引擎时应记录不可用原因");
        assert!(
            note.contains("不可用") || note.contains("未启用") || note.contains("未找到"),
            "不可用原因应可读：{note}"
        );

        let text = render_panel_text(&mut app, 320.0, 800.0);
        assert!(text.contains("引擎："), "AI 面板应显示引擎一行：{text}");
        assert!(text.contains(&note), "AI 面板应展示回退原因：{text}");
    }

    #[test]
    fn material_balance_zero_shows_equal_position() {
        let mut app = app();
        let text = render_panel_text(&mut app, 320.0, 800.0);
        assert!(
            text.contains("子力差：均势"),
            "起始局面应显示均势而不是「红方 +0.0」：{text}"
        );
    }

    #[test]
    fn ai_panel_shows_strength_selector_and_description() {
        let mut app = XiangqiApp::new_ai(
            Position::startpos(),
            Color::Black,
            StrengthLevel::L5,
            None,
            None,
        );
        let text = render_panel_text(&mut app, 320.0, 800.0);
        assert!(text.contains("棋力"), "应显示棋力选择：{text}");
        assert!(text.contains("中级"), "默认应为 L5 中级：{text}");
        assert!(
            text.contains(StrengthLevel::L5.description()),
            "应展示当前档位说明：{text}"
        );
    }

    #[test]
    fn ai_panel_shows_professional_engine_for_injected_l3_game() {
        let AiFixture {
            app: mut injected, ..
        } = ai_fixture(Color::Black);
        let text = render_panel_text(&mut injected, 320.0, 800.0);
        assert!(
            text.contains("引擎：Pikafish（专业引擎）"),
            "人机对局应显示专业引擎：{text}"
        );

        let mut local_app = app();
        let text = render_panel_text(&mut local_app, 320.0, 800.0);
        assert!(!text.contains("引擎："), "本地模式不应显示引擎信息：{text}");
    }

    #[test]
    fn ai_panel_external_level_shows_limits_editor() {
        let AiFixture { mut app, .. } = ai_fixture(Color::Black);
        app.new_mode = Mode::Ai;
        app.new_strength = StrengthLevel::L8;

        let text = render_panel_text(&mut app, 320.0, 900.0);
        assert!(
            text.contains("产品名") || text.contains("并非字面无限"),
            "外部档位应说明「无限」仅为产品名：{text}"
        );
        assert!(text.contains("自定义"), "外部档位应提供自定义上限：{text}");
    }

    #[test]
    fn ai_panel_offers_leave_game_button() {
        let AiFixture { mut app, .. } = ai_fixture(Color::Black);
        let text = render_panel_text(&mut app, 320.0, 800.0);
        assert!(
            text.contains("退出对局"),
            "人机面板应提供退出对局按钮：{text}"
        );
        assert!(text.contains("悔棋"), "人机面板应保留常规操作：{text}");
    }

    #[test]
    fn lan_online_panel_renders_peer_status() {
        let (mut app, events, _outbox) = online_app(OnlineRole::Host, Color::Red);
        let text = render_online_panel_text(&mut app, 320.0, 800.0);
        assert!(text.contains("已连接"), "已连接状态应可见：{text}");

        events
            .send(OnlineEvent::Disconnected("对端关闭".to_string()))
            .expect("注入断线");
        app.poll_lan(&egui::Context::default());
        let text = render_online_panel_text(&mut app, 320.0, 800.0);
        assert!(
            text.contains("已断开") || text.contains("断线"),
            "断线状态应可见：{text}"
        );
        assert!(
            text.contains("无法继续") && text.contains("重新"),
            "断线后应说明房间无法继续并给出重新联机入口：{text}"
        );
    }

    #[test]
    fn help_lists_all_uncovered_rule_boundaries() {
        let mut app = app();
        let text = render_panel_text(&mut app, 320.0, 2000.0);
        for term in ["自毙", "献兼捉", "多步将军得子", "深远杀"] {
            assert!(
                text.contains(term),
                "界面帮助应如实列出未覆盖边界「{term}」：{text}"
            );
        }
        assert!(
            text.contains("反杀") && text.contains("两步内连续将军"),
            "界面帮助应说明已覆盖两步连续将军反杀及其余反杀边界：{text}"
        );
    }

    #[test]
    fn copy_fen_button_is_rendered() {
        let mut app = app();
        let text = render_panel_text(&mut app, 320.0, 3000.0);
        assert!(text.contains("复制 FEN"), "面板应提供复制 FEN 入口：{text}");
    }

    #[test]
    fn sound_test_note_renders_next_to_controls() {
        let mut app = app();
        app.sound_test_note = Some("已播放");
        let text = render_panel_text(&mut app, 320.0, 2000.0);
        assert!(text.contains("已播放"), "试听结果应就地显示：{text}");
    }

    #[test]
    fn volume_slider_is_rendered() {
        let mut app = app();
        let text = render_panel_text(&mut app, 320.0, 2000.0);
        assert!(text.contains("音量"), "面板应提供音量滑杆：{text}");
    }

    #[test]
    fn start_fen_section_is_rendered() {
        let mut app = app();
        let text = render_panel_text(&mut app, 320.0, 2000.0);
        assert!(
            text.contains("起始局面"),
            "新对局面板应提供自定义起始局面入口：{text}"
        );
    }

    #[test]
    fn sound_test_note_is_a_live_region() {
        let mut app = app();
        app.sound_test_note = Some("已播放");
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let theme = Theme::by_kind(app.theme_kind);
        let mut live = None;
        for _ in 0..3 {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(360.0, 2000.0),
                )),
                ..Default::default()
            };
            let mut output = ctx.run_pass(input, |ctx| {
                ctx.root_ui(|ui| {
                    ui.set_width(320.0);
                    draw_panel(&mut app, ui, &theme);
                });
            });
            output.textures_delta.clear();
            if let Some(update) = &output.platform_output.accesskit_update {
                live = update
                    .nodes
                    .iter()
                    .find(|(_, node)| node.label() == Some("已播放"))
                    .map(|(_, node)| node.live());
                if live.is_some() {
                    break;
                }
            }
        }
        assert_eq!(
            live,
            Some(Some(egui::accesskit::Live::Polite)),
            "试听结果应作为实时区域，让读屏主动播报"
        );
    }

    #[test]
    fn last_move_is_reported_in_chinese_notation() {
        let mut app = app();
        let text = render_panel_text(&mut app, 320.0, 2000.0);
        assert!(!text.contains("上一步："), "开局不应显示上一步：{text}");

        app.play_move(
            crate::test_support::square("c3"),
            crate::test_support::square("c4"),
        );
        let notation = app.last_move_notation().expect("落子后应有记谱");
        let text = render_panel_text(&mut app, 320.0, 2000.0);
        assert!(text.contains(&format!("上一步：{notation}")), "{text}");
    }

    #[test]
    fn ai_thinking_is_reported_live() {
        // 保留假引擎通道，否则引擎会立刻失败退出，思考态一闪而过。
        let AiFixture {
            mut app,
            permit: _permit,
            started: _started,
        } = ai_fixture(Color::Black);
        let text = render_panel_text(&mut app, 320.0, 2000.0);
        assert!(!text.contains("AI 思考中"), "开局不应显示思考提示：{text}");

        let human = crate::test_support::first_legal(app.position());
        app.play_move(human.from, human.to);
        assert!(app.is_thinking(), "人类落子后 AI 应开始思考");
        let text = render_panel_text(&mut app, 320.0, 2000.0);
        assert!(text.contains("AI 思考中"), "思考中应显示提示：{text}");
    }

    #[test]
    fn selecting_piece_reports_legal_targets() {
        let mut app = app();
        crate::test_support::move_cursor_to(&mut app, 2, 3);
        crate::test_support::press(&mut app, egui::Key::Enter);
        assert_eq!(
            app.selected,
            Some(crate::test_support::square("c3")),
            "回车应选中光标下的红兵"
        );
        let text = render_panel_text(&mut app, 320.0, 2000.0);
        assert!(text.contains("已选中：c3 红兵"), "{text}");
        assert!(text.contains("可走 1 处：c4"), "{text}");
    }

    #[test]
    fn keyboard_cursor_is_reported_with_piece() {
        let mut app = app();
        crate::test_support::move_cursor_to(&mut app, 0, 3);
        let text = render_panel_text(&mut app, 320.0, 2000.0);
        assert!(text.contains("光标：a3 红兵"), "应播报光标所在格：{text}");
    }

    #[test]
    fn cursor_status_is_hidden_before_keyboard_use() {
        let mut app = app();
        let text = render_panel_text(&mut app, 320.0, 2000.0);
        assert!(!text.contains("光标："), "鼠标用户不应看到光标播报：{text}");
    }

    #[test]
    fn help_documents_keyboard_focus_model() {
        let mut app = app();
        let text = render_panel_text(&mut app, 320.0, 2000.0);
        assert!(
            text.contains("Tab") && text.contains("Esc"),
            "帮助应说明 Tab 切换焦点与 Esc 返回棋盘：{text}"
        );
        assert!(
            text.contains("拖动") && text.contains("右键"),
            "帮助应说明鼠标拖动落子与右键取消选中：{text}"
        );
    }

    #[test]
    fn finished_game_status_line_does_not_claim_turn() {
        let mut app = app();
        app.game.dispatch(Command::Resign);
        let text = render_panel_text(&mut app, 320.0, 800.0);
        assert!(text.contains("黑方胜"), "终局应显示胜方：{text}");
        assert!(!text.contains("轮到"), "终局后不应再提示「轮到」：{text}");
    }

    #[test]
    fn analyze_review_marks_hanging_chariot_in_move_list() {
        let initial =
            parse_xiangqi_fen("r2k5/9/9/9/9/9/9/9/9/1R3K3 w - - 0 1").expect("测试 FEN 合法");
        let play = Play::new(MatchConfig {
            mode: PlayMode::Local,
            initial,
        })
        .expect("创建本地对局");
        let mut app = XiangqiApp::from_play(play, Mode::Local);
        let events = app
            .game
            .dispatch(Command::Move("b0a0".parse().expect("着法合法")));
        assert!(
            events
                .iter()
                .any(|event| matches!(event, PlayEvent::MoveApplied { .. })),
            "白送车着法应落地"
        );

        app.analyze_review();
        assert!(app.is_reviewing(), "复盘应在后台线程分析");
        let deadline = Instant::now() + Duration::from_secs(30);
        while app.is_reviewing() {
            app.poll_review(&egui::Context::default());
            assert!(Instant::now() < deadline, "复盘分析超时");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!app.review.is_empty(), "白送车应被标记");

        let text = render_panel_text(&mut app, 320.0, 900.0);
        assert!(text.contains("分析复盘"), "面板应有分析按钮：{text}");
        assert!(text.contains("可能丢子"), "着法列表应显示失误标记：{text}");
    }
}
