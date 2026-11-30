//! 键盘到界面动作的纯映射。
//!
//! 这里不触碰任何界面状态，便于单元测试；具体动作由
//! [`crate::actions`] 中的处理方法执行。

use egui::Key;

/// 键盘触发的界面动作。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UiAction {
    /// 移动光标：`dx` 为左右、`dy` 为上下（棋盘坐标正向）。
    MoveCursor {
        /// 横向增量。
        dx: i16,
        /// 纵向增量。
        dy: i16,
    },
    /// 选子或落子。
    Confirm,
    /// 取消选择；无选择时退出程序。
    Escape,
    /// 悔棋。
    Undo,
    /// 重开。
    Restart,
    /// 循环切换主题。
    ToggleTheme,
    /// 显示提示。
    Hint,
    /// 翻转棋盘。
    FlipBoard,
    /// 朗读当前局面（读屏用）。
    SpeakPosition,
}

/// 每帧需要检查的按键集合。
pub(crate) const KEYS: [Key; 13] = [
    Key::ArrowLeft,
    Key::ArrowRight,
    Key::ArrowUp,
    Key::ArrowDown,
    Key::Enter,
    Key::Space,
    Key::Escape,
    Key::U,
    Key::R,
    Key::T,
    Key::H,
    Key::F,
    Key::V,
];

/// 把按键映射为界面动作；未处理的按键返回 `None`。
#[must_use]
pub(crate) const fn map_key(key: Key) -> Option<UiAction> {
    match key {
        Key::ArrowLeft => Some(UiAction::MoveCursor { dx: -1, dy: 0 }),
        Key::ArrowRight => Some(UiAction::MoveCursor { dx: 1, dy: 0 }),
        Key::ArrowUp => Some(UiAction::MoveCursor { dx: 0, dy: 1 }),
        Key::ArrowDown => Some(UiAction::MoveCursor { dx: 0, dy: -1 }),
        Key::Enter | Key::Space => Some(UiAction::Confirm),
        Key::Escape => Some(UiAction::Escape),
        Key::U => Some(UiAction::Undo),
        Key::R => Some(UiAction::Restart),
        Key::T => Some(UiAction::ToggleTheme),
        Key::H => Some(UiAction::Hint),
        Key::F => Some(UiAction::FlipBoard),
        Key::V => Some(UiAction::SpeakPosition),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arrows_map_to_unit_steps() {
        assert_eq!(
            map_key(Key::ArrowLeft),
            Some(UiAction::MoveCursor { dx: -1, dy: 0 })
        );
        assert_eq!(
            map_key(Key::ArrowRight),
            Some(UiAction::MoveCursor { dx: 1, dy: 0 })
        );
        assert_eq!(
            map_key(Key::ArrowUp),
            Some(UiAction::MoveCursor { dx: 0, dy: 1 })
        );
        assert_eq!(
            map_key(Key::ArrowDown),
            Some(UiAction::MoveCursor { dx: 0, dy: -1 })
        );
    }

    #[test]
    fn enter_and_space_confirm() {
        assert_eq!(map_key(Key::Enter), Some(UiAction::Confirm));
        assert_eq!(map_key(Key::Space), Some(UiAction::Confirm));
    }

    #[test]
    fn shortcut_keys_map_to_actions() {
        assert_eq!(map_key(Key::Escape), Some(UiAction::Escape));
        assert_eq!(map_key(Key::U), Some(UiAction::Undo));
        assert_eq!(map_key(Key::R), Some(UiAction::Restart));
        assert_eq!(map_key(Key::T), Some(UiAction::ToggleTheme));
        assert_eq!(map_key(Key::H), Some(UiAction::Hint));
        assert_eq!(map_key(Key::F), Some(UiAction::FlipBoard));
        assert_eq!(map_key(Key::V), Some(UiAction::SpeakPosition));
    }

    #[test]
    fn unhandled_key_maps_to_none() {
        assert_eq!(map_key(Key::A), None);
    }

    #[test]
    fn every_polled_key_is_mapped() {
        for key in KEYS {
            assert!(map_key(key).is_some(), "{key:?} 应映射为界面动作");
        }
    }
}
