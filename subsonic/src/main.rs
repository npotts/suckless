mod app;
mod config;
mod db;
mod download;
mod keys;
mod library;
mod net;
mod player;
mod theme;
mod tray;

use std::path::PathBuf;

const USAGE: &str = "usage: subsonicsuckless [-c|--config PATH] [-s|--server NAME] [--settings[=general|servers|theme|keys]]";

fn main() -> anyhow::Result<()> {
    let mut cfg_path = config::default_path();
    let mut server = None;
    let mut open_settings: Option<String> = None;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "-c" | "--config" => cfg_path = PathBuf::from(args.next().ok_or_else(|| anyhow::anyhow!(USAGE))?),
            "-s" | "--server" => server = Some(args.next().ok_or_else(|| anyhow::anyhow!(USAGE))?),
            "--settings" => open_settings = Some("servers".into()),
            a if a.starts_with("--settings=") => open_settings = Some(a["--settings=".len()..].to_string()),
            "-h" | "--help" => {
                println!("{USAGE}\nconfig: {}", cfg_path.display());
                return Ok(());
            }
            other => anyhow::bail!("unknown argument '{other}'\n{USAGE}"),
        }
    }

    let cfg = config::Config::load(&cfg_path)?;

    let mut options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("subsonicsuckless")
            .with_app_id("subsonicsuckless")
            .with_inner_size([1200.0, 760.0])
            .with_icon(app_icon())
            // Always transparent so theme.opacity can change live; opaque fills look the same.
            .with_transparent(true)
            .with_decorations(cfg.system_titlebar),
        ..Default::default()
    };
    // Wayland windows can't be hidden, so with the tray on run through XWayland.
    if app::tray_needs_x11(&cfg) {
        options.event_loop_builder = Some(Box::new(|b| {
            use winit::platform::x11::EventLoopBuilderExtX11;
            b.with_x11();
        }));
    }
    eframe::run_native(
        "subsonicsuckless",
        options,
        Box::new(move |cc| Ok(Box::new(app::App::new(cc, cfg_path, cfg, server, open_settings)))),
    )
    .map_err(|e| anyhow::anyhow!("{e}"))
}

/// Window icon, embedded so it works without `make install`.
/// Wayland compositors ignore it and use the .desktop file's icon instead.
fn app_icon() -> eframe::egui::IconData {
    let img = image::load_from_memory_with_format(include_bytes!("../assets/icon.png"), image::ImageFormat::Png)
        .expect("embedded icon.png is valid")
        .into_rgba8();
    eframe::egui::IconData { width: img.width(), height: img.height(), rgba: img.into_raw() }
}
