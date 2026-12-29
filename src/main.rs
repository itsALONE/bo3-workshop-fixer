#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod fixer;
mod formatting;
mod keybinds;
mod platform;
mod scanner;
mod steam;
mod ui;
mod updater;
mod worker;

use eframe::egui;
use std::sync::Arc;

fn main() -> eframe::Result<()> {
    let icon = build_app_icon();

    let viewport = egui::ViewportBuilder::default()
        .with_title("BO3 Workshop Fixer")
        .with_inner_size([1080.0, 740.0])
        .with_min_inner_size([880.0, 540.0])
        .with_icon(Arc::new(icon));

    let native_options = eframe::NativeOptions {
        viewport,
        centered: true,
        renderer: eframe::Renderer::Glow,
        ..Default::default()
    };

    eframe::run_native(
        "BO3 Workshop Fixer",
        native_options,
        Box::new(|cc| Ok(Box::new(ui::Bo3FixerApp::new(cc)))),
    )
}

/// Generate a crisp 32x32 RGBA window icon procedurally (obsidian badge with BO3 orange "III" tally)
/// so we need zero external image-decoding crates or bundled asset files.
fn build_app_icon() -> egui::IconData {
    const SIZE: usize = 32;
    let mut rgba = vec![0u8; SIZE * SIZE * 4];

    for y in 0..SIZE {
        for x in 0..SIZE {
            let idx = (y * SIZE + x) * 4;

            // Rounded-corner mask (radius ~5px)
            let dx = if x < 5 {
                5 - x
            } else if x >= SIZE - 5 {
                x - (SIZE - 6)
            } else {
                0
            };
            let dy = if y < 5 {
                5 - y
            } else if y >= SIZE - 5 {
                y - (SIZE - 6)
            } else {
                0
            };
            if dx * dx + dy * dy > 28 {
                rgba[idx..idx + 4].copy_from_slice(&[0, 0, 0, 0]);
                continue;
            }

            let is_border = x <= 1 || y <= 1 || x >= SIZE - 2 || y >= SIZE - 2;
            // Three bold vertical BO3 tally bars in ember orange
            let in_bar_y = (7..=24).contains(&y);
            let in_bar_x =
                (7..=10).contains(&x) || (14..=17).contains(&x) || (21..=24).contains(&x);

            let color = if in_bar_y && in_bar_x {
                // Subtle vertical gradient across the orange tally marks
                let g = (115u8).saturating_add(((24 - y) as u8) * 3);
                [249, g, 22, 255]
            } else if is_border {
                [234, 88, 12, 255]
            } else {
                [17, 19, 24, 255]
            };

            rgba[idx..idx + 4].copy_from_slice(&color);
        }
    }

    egui::IconData {
        rgba,
        width: SIZE as u32,
        height: SIZE as u32,
    }
}
