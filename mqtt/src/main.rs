mod ansi;
mod app;
mod config;
mod decode;
mod dialog;
mod export;
mod filter;
mod format;
mod icons;
mod keys;
mod log;
mod mqtt;
mod series;
mod store;
mod stream;
mod textview;
mod theme;
mod viewer;

fn main() -> eframe::Result {
    // Use ring for TLS; it builds everywhere without extra toolchains.
    let _ = rustls::crypto::ring::default_provider().install_default();

    // Read first: the window starts with or without the system title bar to match.
    let loaded = config::load(config::default_path());
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("sucklessMqtt")
            .with_decorations(!loaded.config.ui.custom_title_bar)
            .with_inner_size([1280.0, 820.0])
            .with_min_inner_size([640.0, 400.0])
            // So the opacity setting can show the desktop through.
            .with_transparent(true)
            // Wayland matches the window to sucklessMqtt.desktop by this.
            .with_app_id("sucklessMqtt")
            .with_icon(
                eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon-256.png")).expect("bundled icon is a valid PNG"),
            ),
        ..Default::default()
    };
    let broker = std::env::args().nth(1);
    eframe::run_native("sucklessMqtt", options, Box::new(|cc| Ok(Box::new(app::App::new(cc, broker, loaded)))))
}


#[cfg(test)]
mod tests {
    #[test]
    fn bundled_icon_loads() {
        let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon-256.png")).unwrap();
        assert_eq!((icon.width, icon.height), (256, 256));
    }
}
