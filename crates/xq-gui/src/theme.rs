//! 界面主题：木纹、水墨与高对比三套配色。

use egui::Color32;

/// 可选主题。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ThemeKind {
    /// 木纹棋盘：接近传统棋盘的暖色。
    Wood,
    /// 水墨棋盘：浅底深线的书卷气。
    Ink,
    /// 高对比：深底亮线，便于弱视用户。
    Contrast,
}

impl ThemeKind {
    /// 全部主题，顺序即界面中的展示顺序。
    pub const ALL: [Self; 3] = [Self::Wood, Self::Ink, Self::Contrast];

    /// 主题的中文名称。
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Wood => "木纹",
            Self::Ink => "水墨",
            Self::Contrast => "高对比",
        }
    }

    /// 循环切换到下一个主题。
    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::Wood => Self::Ink,
            Self::Ink => Self::Contrast,
            Self::Contrast => Self::Wood,
        }
    }

    /// 持久化使用的稳定键名。
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Wood => "wood",
            Self::Ink => "ink",
            Self::Contrast => "contrast",
        }
    }

    /// 从持久化键名还原主题；未知键名返回 `None`。
    #[must_use]
    pub const fn from_key(text: &str) -> Option<Self> {
        match text.as_bytes() {
            b"wood" => Some(Self::Wood),
            b"ink" => Some(Self::Ink),
            b"contrast" => Some(Self::Contrast),
            _ => None,
        }
    }
}

/// 三套主题共用的尺寸与字号 token。
///
/// 只描述「多大、多粗、多圆」，不包含颜色；颜色见 [`Theme`]。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DesignTokens {
    /// 最小间距，用于图标与文字的贴边。
    pub space_xs: f32,
    /// 小间距，用于紧凑控件之间。
    pub space_sm: f32,
    /// 中等间距，面板内边距。
    pub space_md: f32,
    /// 大间距，棋盘与面板之间的呼吸感。
    pub space_lg: f32,
    /// 最大间距，区块之间。
    pub space_xl: f32,
    /// 小圆角，用于光标框与提示。
    pub radius_sm: f32,
    /// 大圆角，用于棋盘与卡片。
    pub radius_lg: f32,
    /// 棋盘格线线宽。
    pub grid_stroke: f32,
    /// 棋盘外框线宽。
    pub border_stroke: f32,
    /// 上一步与合法落点的描边线宽。
    pub ring_stroke: f32,
    /// 选中棋子的描边线宽。
    pub selected_stroke: f32,
    /// 棋子半径相对单格短边的比例。
    pub piece_radius_ratio: f32,
    /// 棋子文字字号相对棋子半径的比例。
    pub piece_font_ratio: f32,
    /// 上一步圆环相对棋子半径的外扩量。
    pub ring_offset: f32,
    /// 选中圆环相对棋子半径的外扩量。
    pub selected_offset: f32,
    /// 将军光晕相对棋子半径的放大比例。
    pub check_glow_scale: f32,
    /// 空点提示相对棋子半径的比例。
    pub legal_dot_ratio: f32,
    /// 标题字号。
    pub font_title: f32,
    /// 正文字号。
    pub font_body: f32,
    /// 小字字号（坐标、次要说明）。
    pub font_small: f32,
}

impl DesignTokens {
    /// 三套主题共享的默认 token。
    pub const SHARED: Self = Self {
        space_xs: 4.0,
        space_sm: 8.0,
        space_md: 12.0,
        space_lg: 16.0,
        space_xl: 24.0,
        radius_sm: 6.0,
        radius_lg: 10.0,
        grid_stroke: 1.2,
        border_stroke: 2.4,
        ring_stroke: 2.5,
        selected_stroke: 4.0,
        piece_radius_ratio: 0.42,
        piece_font_ratio: 1.12,
        ring_offset: 4.0,
        selected_offset: 7.0,
        check_glow_scale: 1.22,
        legal_dot_ratio: 0.2,
        font_title: 20.0,
        font_body: 14.0,
        font_small: 10.0,
    };
}

/// 一套界面配色 token。
///
/// 所有颜色均为不透明色；高亮通过描边表达，避免依赖混合模式。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Theme {
    /// 三套主题共用的尺寸与字号。
    pub tokens: DesignTokens,
    /// 棋盘底色。
    pub board_bg: Color32,
    /// 格线与九宫斜线颜色。
    pub grid_line: Color32,
    /// 棋盘外框颜色。
    pub board_border: Color32,
    /// 楚河汉界文字颜色。
    pub river_text: Color32,
    /// 红方棋子文字颜色。
    pub red_piece_fg: Color32,
    /// 红方棋子底色。
    pub red_piece_bg: Color32,
    /// 黑方棋子文字颜色。
    pub black_piece_fg: Color32,
    /// 黑方棋子底色。
    pub black_piece_bg: Color32,
    /// 选中棋子与光标的强调色。
    pub selected: Color32,
    /// 合法落点提示色。
    pub legal_target: Color32,
    /// 上一步着法高亮色。
    pub last_move: Color32,
    /// 被将军时帅/将的光晕色。
    pub check_glow: Color32,
    /// 右侧面板底色。
    pub panel_bg: Color32,
    /// 常规文字颜色。
    pub text: Color32,
    /// 次要文字颜色（坐标、帮助）。
    pub muted_text: Color32,
}

/// 在两色之间按 `t` 线性混合（0 取 `a`，1 取 `b`），用于从底色推导控件表面色。
fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let channel = |x: u8, y: u8| (f32::from(x) + (f32::from(y) - f32::from(x)) * t).round() as u8;
    Color32::from_rgb(
        channel(a.r(), b.r()),
        channel(a.g(), b.g()),
        channel(a.b(), b.b()),
    )
}

impl Theme {
    /// 把主题配色写入 egui 全局视觉样式。
    ///
    /// 只设置 `override_text_color` 不会影响按钮、下拉框和弹窗文字；高对比主题下
    /// 这些控件仍可能沿用系统深色样式的灰字，放在黑底上难以辨认。这里统一把
    /// 非交互文字、按钮文字与控件底色绑定到主题：按钮底色由面板底色向文字色
    /// 轻微混合得到，保证任何主题下按钮文字都有足够对比度，而不是白底白字。
    pub(crate) fn apply_visuals(&self, visuals: &mut egui::Visuals) {
        visuals.override_text_color = Some(self.text);
        visuals.window_fill = self.panel_bg;
        visuals.panel_fill = self.panel_bg;
        visuals.extreme_bg_color = self.panel_bg;
        visuals.faint_bg_color = self.panel_bg;
        visuals.window_stroke.color = self.board_border;

        let surface = mix(self.panel_bg, self.text, 0.10);
        let hovered = mix(self.panel_bg, self.text, 0.18);
        let pressed = mix(self.panel_bg, self.text, 0.26);
        let border = mix(self.panel_bg, self.text, 0.55);

        let widgets = &mut visuals.widgets;
        widgets.noninteractive.bg_fill = self.panel_bg;
        widgets.noninteractive.weak_bg_fill = self.panel_bg;
        for (widget, fill) in [
            (&mut widgets.inactive, surface),
            (&mut widgets.hovered, hovered),
            (&mut widgets.active, pressed),
            (&mut widgets.open, hovered),
        ] {
            widget.bg_fill = fill;
            widget.weak_bg_fill = fill;
            widget.fg_stroke.color = self.text;
            widget.bg_stroke.color = border;
        }
        widgets.noninteractive.fg_stroke.color = self.text;
        widgets.noninteractive.bg_stroke.color = border;
        // egui 把键盘焦点视为 active 状态。统一用主题强调色描边并轻微外扩，
        // 让 Tab 导航时有清晰可见的焦点框，而不是只靠系统默认的暗色底。
        widgets.active.bg_stroke = egui::Stroke::new(2.0, self.selected);
        widgets.active.expansion = 1.0;
    }

    /// 取得指定主题的配色。
    #[must_use]
    pub const fn by_kind(kind: ThemeKind) -> Self {
        match kind {
            ThemeKind::Wood => Self {
                tokens: DesignTokens::SHARED,
                board_bg: Color32::from_rgb(0xE8, 0xC9, 0x8A),
                grid_line: Color32::from_rgb(0x6B, 0x4A, 0x2B),
                board_border: Color32::from_rgb(0x3E, 0x27, 0x23),
                river_text: Color32::from_rgb(0x6B, 0x3F, 0x1A),
                red_piece_fg: Color32::from_rgb(0x9E, 0x1A, 0x1A),
                red_piece_bg: Color32::from_rgb(0xFF, 0xF3, 0xE0),
                black_piece_fg: Color32::from_rgb(0x21, 0x21, 0x21),
                black_piece_bg: Color32::from_rgb(0xF5, 0xF5, 0xF5),
                selected: Color32::from_rgb(0xB3, 0x47, 0x00),
                legal_target: Color32::from_rgb(0x2E, 0x7D, 0x32),
                last_move: Color32::from_rgb(0x15, 0x65, 0xC0),
                check_glow: Color32::from_rgb(0xC6, 0x28, 0x28),
                panel_bg: Color32::from_rgb(0xF7, 0xEF, 0xE1),
                text: Color32::from_rgb(0x3E, 0x27, 0x23),
                muted_text: Color32::from_rgb(0x6D, 0x4C, 0x41),
            },
            ThemeKind::Ink => Self {
                tokens: DesignTokens::SHARED,
                board_bg: Color32::from_rgb(0xF5, 0xF5, 0xF0),
                grid_line: Color32::from_rgb(0x37, 0x47, 0x4F),
                board_border: Color32::from_rgb(0x26, 0x32, 0x38),
                river_text: Color32::from_rgb(0x26, 0x32, 0x38),
                red_piece_fg: Color32::from_rgb(0xB7, 0x1C, 0x1C),
                red_piece_bg: Color32::from_rgb(0xFF, 0xFF, 0xFF),
                black_piece_fg: Color32::from_rgb(0x00, 0x00, 0x00),
                black_piece_bg: Color32::from_rgb(0xE0, 0xE0, 0xE0),
                selected: Color32::from_rgb(0x00, 0x69, 0x5C),
                legal_target: Color32::from_rgb(0x45, 0x27, 0xA0),
                last_move: Color32::from_rgb(0xAD, 0x14, 0x57),
                check_glow: Color32::from_rgb(0xC6, 0x28, 0x28),
                panel_bg: Color32::from_rgb(0xEC, 0xEF, 0xF1),
                text: Color32::from_rgb(0x1A, 0x23, 0x7E),
                muted_text: Color32::from_rgb(0x54, 0x6E, 0x7A),
            },
            ThemeKind::Contrast => Self {
                tokens: DesignTokens::SHARED,
                board_bg: Color32::from_rgb(0x0B, 0x0B, 0x0B),
                grid_line: Color32::from_rgb(0xFF, 0xFF, 0xFF),
                board_border: Color32::from_rgb(0xFF, 0xD6, 0x00),
                river_text: Color32::from_rgb(0xFF, 0xEB, 0x3B),
                red_piece_fg: Color32::from_rgb(0xFF, 0x52, 0x52),
                red_piece_bg: Color32::from_rgb(0x1A, 0x00, 0x00),
                black_piece_fg: Color32::from_rgb(0x80, 0xD8, 0xFF),
                black_piece_bg: Color32::from_rgb(0x00, 0x00, 0x00),
                selected: Color32::from_rgb(0xFF, 0xD6, 0x00),
                legal_target: Color32::from_rgb(0x00, 0xE6, 0x76),
                last_move: Color32::from_rgb(0x29, 0x79, 0xFF),
                check_glow: Color32::from_rgb(0xFF, 0x3B, 0x3B),
                panel_bg: Color32::from_rgb(0x00, 0x00, 0x00),
                text: Color32::from_rgb(0xFF, 0xFF, 0xFF),
                muted_text: Color32::from_rgb(0xB0, 0xBE, 0xC5),
            },
        }
    }
}

/// sRGB 单通道转换为 WCAG 线性值。
fn linear_channel(channel: u8) -> f32 {
    let value = f32::from(channel) / 255.0;
    if value <= 0.040_45 {
        value / 12.92
    } else {
        ((value + 0.055) / 1.055).powf(2.4)
    }
}

/// 颜色的 WCAG 相对亮度，范围 0.0–1.0。
///
/// 仅考虑不透明色；本项目的主题颜色均为不透明色。
#[must_use]
pub fn relative_luminance(color: Color32) -> f32 {
    0.2126 * linear_channel(color.r())
        + 0.7152 * linear_channel(color.g())
        + 0.0722 * linear_channel(color.b())
}

/// 两色的 WCAG 对比度，范围 1.0–21.0。
#[must_use]
pub fn contrast_ratio(a: Color32, b: Color32) -> f32 {
    let la = relative_luminance(a);
    let lb = relative_luminance(b);
    let (light, dark) = if la >= lb { (la, lb) } else { (lb, la) };
    (light + 0.05) / (dark + 0.05)
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn all_contains_exactly_three_themes() {
        assert_eq!(ThemeKind::ALL.len(), 3);
        let names: HashSet<&str> = ThemeKind::ALL.iter().map(|kind| kind.name()).collect();
        assert_eq!(names.len(), 3, "主题名称必须互不相同");
    }

    #[test]
    fn themes_have_distinct_key_colors() {
        let keys = [
            |theme: &Theme| theme.board_bg,
            |theme: &Theme| theme.grid_line,
            |theme: &Theme| theme.red_piece_fg,
            |theme: &Theme| theme.black_piece_fg,
            |theme: &Theme| theme.selected,
            |theme: &Theme| theme.legal_target,
            |theme: &Theme| theme.last_move,
            |theme: &Theme| theme.panel_bg,
        ];
        for key in keys {
            let colors: HashSet<[u8; 4]> = ThemeKind::ALL
                .iter()
                .map(|kind| key(&Theme::by_kind(*kind)).to_array())
                .collect();
            assert_eq!(colors.len(), 3, "三套主题的关键颜色必须互不相同");
        }
    }

    #[test]
    fn next_cycles_through_all_kinds() {
        assert_eq!(ThemeKind::Wood.next(), ThemeKind::Ink);
        assert_eq!(ThemeKind::Ink.next(), ThemeKind::Contrast);
        assert_eq!(ThemeKind::Contrast.next(), ThemeKind::Wood);
    }

    #[test]
    fn relative_luminance_matches_wcag_extremes() {
        assert!(relative_luminance(Color32::BLACK).abs() < 1e-6);
        assert!((relative_luminance(Color32::WHITE) - 1.0).abs() < 1e-4);
        assert!((contrast_ratio(Color32::WHITE, Color32::BLACK) - 21.0).abs() < 0.01);
        assert!((contrast_ratio(Color32::WHITE, Color32::WHITE) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn widget_visuals_follow_theme() {
        for kind in ThemeKind::ALL {
            let theme = Theme::by_kind(kind);
            for mut visuals in [egui::Visuals::dark(), egui::Visuals::light()] {
                theme.apply_visuals(&mut visuals);
                assert_eq!(visuals.override_text_color, Some(theme.text));
                assert_eq!(visuals.window_fill, theme.panel_bg);
                assert_eq!(visuals.panel_fill, theme.panel_bg);
                for label in ["inactive", "hovered", "active", "noninteractive"] {
                    let color = match label {
                        "inactive" => visuals.widgets.inactive.fg_stroke.color,
                        "hovered" => visuals.widgets.hovered.fg_stroke.color,
                        "active" => visuals.widgets.active.fg_stroke.color,
                        _ => visuals.widgets.noninteractive.fg_stroke.color,
                    };
                    assert_eq!(color, theme.text, "{label} 控件文字未跟随 {:?} 主题", kind);
                }
                let ratio =
                    contrast_ratio(visuals.widgets.inactive.fg_stroke.color, theme.panel_bg);
                assert!(ratio >= 4.5, "{:?} 主题控件文字对比度仅 {ratio:.2}", kind);
                assert_eq!(
                    visuals.widgets.active.bg_stroke.color, theme.selected,
                    "{:?} 主题的键盘焦点框未使用强调色",
                    kind
                );
                assert!(
                    visuals.widgets.active.bg_stroke.width > 0.0,
                    "{:?} 主题的键盘焦点框线宽必须为正",
                    kind
                );
                for (state, widget) in [
                    ("inactive", &visuals.widgets.inactive),
                    ("hovered", &visuals.widgets.hovered),
                    ("active", &visuals.widgets.active),
                    ("open", &visuals.widgets.open),
                ] {
                    for (fill_label, fill) in [
                        ("bg_fill", widget.bg_fill),
                        ("weak_bg_fill", widget.weak_bg_fill),
                    ] {
                        let ratio = contrast_ratio(widget.fg_stroke.color, fill);
                        assert!(
                            ratio >= 4.5,
                            "{:?} 主题 {state}.{fill_label} 上的文字对比度仅 {ratio:.2}",
                            kind
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn pieces_and_text_meet_wcag_contrast() {
        for kind in ThemeKind::ALL {
            let theme = Theme::by_kind(kind);
            for (label, foreground) in
                [("红子", theme.red_piece_fg), ("黑子", theme.black_piece_fg)]
            {
                let ratio = contrast_ratio(foreground, theme.board_bg);
                assert!(
                    ratio >= 4.5,
                    "{label} 在 {:?} 主题棋盘上的对比度仅 {ratio:.2}",
                    kind
                );
            }
            let body = contrast_ratio(theme.text, theme.panel_bg);
            assert!(
                body >= 4.5,
                "正文在 {:?} 主题面板上的对比度仅 {body:.2}",
                kind
            );
            let muted = contrast_ratio(theme.muted_text, theme.panel_bg);
            assert!(
                muted >= 4.5,
                "次要文字在 {:?} 主题面板上的对比度仅 {muted:.2}",
                kind
            );
            let coordinate = contrast_ratio(theme.muted_text, theme.board_bg);
            assert!(
                coordinate >= 4.5,
                "棋盘坐标在 {:?} 主题棋盘上的对比度仅 {coordinate:.2}",
                kind
            );
            // 面板内的「未连接」标签、暂停横幅与状态消息使用强调色/红子色，
            // 都必须与面板底色保持 AA 对比度，不能只在棋盘底色上达标。
            for (label, foreground) in [
                ("未连接/暂停横幅", theme.red_piece_fg),
                ("状态消息", theme.selected),
            ] {
                let ratio = contrast_ratio(foreground, theme.panel_bg);
                assert!(
                    ratio >= 4.5,
                    "{label}在 {:?} 主题面板上的对比度仅 {ratio:.2}",
                    kind
                );
            }
            for (label, fg, bg) in [
                ("红子", theme.red_piece_fg, theme.red_piece_bg),
                ("黑子", theme.black_piece_fg, theme.black_piece_bg),
            ] {
                let ratio = contrast_ratio(fg, bg);
                assert!(
                    ratio >= 4.5,
                    "{label}文字在 {:?} 主题棋子底色上的对比度仅 {ratio:.2}",
                    kind
                );
            }
        }
    }

    #[test]
    fn board_marks_stand_out_from_board_background() {
        for kind in ThemeKind::ALL {
            let theme = Theme::by_kind(kind);
            for (label, color) in [
                ("格线", theme.grid_line),
                ("选中", theme.selected),
                ("上一步", theme.last_move),
                ("将军光晕", theme.check_glow),
            ] {
                let ratio = contrast_ratio(color, theme.board_bg);
                assert!(
                    ratio >= 3.0,
                    "{label} 在 {:?} 主题棋盘上的对比度仅 {ratio:.2}",
                    kind
                );
            }
        }
    }

    #[test]
    fn design_tokens_are_shared_and_monotonic() {
        let tokens = Theme::by_kind(ThemeKind::Wood).tokens;
        for kind in ThemeKind::ALL {
            assert_eq!(
                Theme::by_kind(kind).tokens,
                tokens,
                "三套主题必须共用同一套设计 token"
            );
        }

        let spacing = [
            tokens.space_xs,
            tokens.space_sm,
            tokens.space_md,
            tokens.space_lg,
            tokens.space_xl,
        ];
        assert!(
            spacing.windows(2).all(|pair| pair[0] < pair[1]),
            "间距 token 必须严格递增：{spacing:?}"
        );
        assert!(tokens.radius_sm < tokens.radius_lg, "圆角层级应递增");
        assert!(
            tokens.font_small < tokens.font_body && tokens.font_body < tokens.font_title,
            "字号层级应递增"
        );
        assert!(
            tokens.grid_stroke > 0.0 && tokens.grid_stroke < tokens.border_stroke,
            "棋盘格线应细于外框"
        );
        assert!(
            (0.2..=0.5).contains(&tokens.piece_radius_ratio),
            "棋子半径比例应落在可读范围"
        );
        assert!(tokens.piece_font_ratio > 0.0, "棋子字号比例应为正");
    }
}
