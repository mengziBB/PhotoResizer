#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod model;
mod processor;
mod ui;
mod update;

use std::path::PathBuf;
use std::sync::Arc;

use eframe::egui::{self, FontData, FontDefinitions, FontFamily, IconData, ViewportBuilder};
use ui::PhotoResizerApp;

const ICON_RGBA_64: &[u8] = include_bytes!("../assets/app_icon_64.rgba");

fn main() -> eframe::Result<()> {
    let initial_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(PathBuf::from))
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."));

    let icon = Arc::new(IconData {
        rgba: ICON_RGBA_64.to_vec(),
        width: 64,
        height: 64,
    });

    let options = eframe::NativeOptions {
        viewport: ViewportBuilder::default()
            .with_title("照片尺寸调整工具")
            .with_icon(icon)
            .with_inner_size([600.0, 950.0])
            .with_min_inner_size([560.0, 600.0])
            .with_resizable(true),
        centered: true,
        ..Default::default()
    };

    eframe::run_native(
        "照片尺寸调整工具",
        options,
        Box::new(move |cc| {
            setup_chinese_fonts(&cc.egui_ctx);
            setup_light_visuals(&cc.egui_ctx);
            Ok(Box::new(PhotoResizerApp::new(initial_dir)))
        }),
    )
}

/// 优先加载 Windows 系统微软雅黑，保证中文渲染锐利不乱码
fn setup_chinese_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    let candidates = [
        r"C:\Windows\Fonts\msyh.ttc",
        r"C:\Windows\Fonts\msyhl.ttc",
        r"C:\Windows\Fonts\simhei.ttf",
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
    ];

    for path in candidates {
        if let Ok(bytes) = std::fs::read(path) {
            fonts
                .font_data
                .insert("cn_ui".to_owned(), Arc::new(FontData::from_owned(bytes)));
            fonts
                .families
                .entry(FontFamily::Proportional)
                .or_default()
                .insert(0, "cn_ui".to_owned());
            fonts
                .families
                .entry(FontFamily::Monospace)
                .or_default()
                .push("cn_ui".to_owned());
            break;
        }
    }

    ctx.set_fonts(fonts);
}

fn setup_light_visuals(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::light();
    visuals.window_corner_radius = egui::CornerRadius::same(18);
    visuals.widgets.noninteractive.bg_fill = egui::Color32::TRANSPARENT;
    visuals.selection.bg_fill = egui::Color32::from_rgb(99, 102, 241);
    ctx.set_visuals(visuals);
}
