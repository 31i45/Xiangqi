//! 中文字体加载：优先使用系统中文字体，失败时保持 egui 默认字体。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use egui::{FontData, FontDefinitions, FontFamily};

/// 候选系统中文字体名，按优先级排列。
const FONT_NAME: &str = "xq-cjk";

/// 安装系统中文字体；找不到任何可用字体时返回 `false` 且保持默认字体。
#[must_use]
pub fn install_cjk_fonts(ctx: &egui::Context) -> bool {
    install_cjk_fonts_from(ctx, &candidate_paths())
}

/// 返回各平台常见的中文字体路径。
fn candidate_paths() -> Vec<PathBuf> {
    if cfg!(target_os = "windows") {
        vec![
            PathBuf::from(r"C:\Windows\Fonts\msyh.ttc"),
            PathBuf::from(r"C:\Windows\Fonts\simhei.ttf"),
        ]
    } else if cfg!(target_os = "macos") {
        vec![PathBuf::from("/System/Library/Fonts/PingFang.ttc")]
    } else {
        vec![
            PathBuf::from("/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc"),
            PathBuf::from("/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc"),
        ]
    }
}

/// 按给定路径尝试加载字体；全部失败时返回 `false`。
///
/// 该函数不 panic：文件不存在或读取失败都会被跳过。
fn install_cjk_fonts_from(ctx: &egui::Context, paths: &[PathBuf]) -> bool {
    for path in paths {
        if let Some(bytes) = read_font(path) {
            let mut fonts = FontDefinitions::default();
            fonts
                .font_data
                .insert(FONT_NAME.to_owned(), Arc::new(FontData::from_owned(bytes)));
            // 追加为回退字体：拉丁字母仍使用 egui 默认字体，中文由系统字体补足。
            for family in [FontFamily::Proportional, FontFamily::Monospace] {
                fonts
                    .families
                    .entry(family)
                    .or_default()
                    .push(FONT_NAME.to_owned());
            }
            ctx.set_fonts(fonts);
            return true;
        }
    }
    false
}

/// 读取字体文件；空文件视作失败，避免向 egui 注入无法解析的数据。
fn read_font(path: &Path) -> Option<Vec<u8>> {
    let bytes = std::fs::read(path).ok()?;
    (!bytes.is_empty()).then_some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_font_path_returns_false() {
        let ctx = egui::Context::default();
        let missing = vec![PathBuf::from("Z:/xq-gui/definitely-missing-font.ttf")];
        assert!(!install_cjk_fonts_from(&ctx, &missing));
    }

    #[test]
    fn empty_font_list_returns_false() {
        let ctx = egui::Context::default();
        assert!(!install_cjk_fonts_from(&ctx, &[]));
    }
}
