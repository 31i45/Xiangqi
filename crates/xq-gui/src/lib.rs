//! 中国象棋桌面界面（egui）。

#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

pub mod app;
pub mod board;
pub mod fonts;
pub mod theme;

mod actions;
mod input;
mod labels;
mod prefs;
mod shell;
mod sound;
mod views;

#[cfg(test)]
mod test_support;

pub use app::{Mode, XiangqiApp};
pub use theme::{Theme, ThemeKind};
