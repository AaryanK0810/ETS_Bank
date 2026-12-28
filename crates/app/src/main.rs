#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod config;
mod net;
mod ui;
mod watcher;

use ui::Ets2BankApp;

fn main() -> eframe::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "ets2_bank=info".into()),
        )
        .init();

    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("ETS2 Bank — Money Transfer")
            .with_inner_size([960.0, 680.0])
            .with_min_inner_size([800.0, 540.0]),
        ..Default::default()
    };

    eframe::run_native(
        "ETS2 Bank",
        native_options,
        Box::new(|cc| Ok(Box::new(Ets2BankApp::new(cc)))),
    )
}
