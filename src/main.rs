#![windows_subsystem = "windows"]

mod action;
mod fonts;
mod leftover;
mod model;
mod scan;
mod ui;

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([980.0, 620.0])
            .with_min_inner_size([640.0, 400.0])
            .with_title("Just Uninstaller"),
        ..Default::default()
    };
    eframe::run_native(
        "Just Uninstaller",
        options,
        Box::new(|cc| Ok(Box::new(ui::App::new(cc)))),
    )
}
