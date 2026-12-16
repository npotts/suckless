mod app;
mod capture;
mod config;
mod framer;
mod hexview;
mod keys;
mod port;
mod term;
mod theme;

/// Release tag (`v1`, `v2`, ...) or `git describe` output; see build.rs.
pub const VERSION: &str = env!("APP_VERSION");

const USAGE: &str = "usage: sucklessSerial [--config FILE] [--version]";

fn main() -> eframe::Result {
    let mut config = config::default_path();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--config" | "-c" => config = args.next().map(std::path::PathBuf::from),
            "-V" | "--version" => {
                println!("sucklessSerial {VERSION}");
                return Ok(());
            }
            "-h" | "--help" => {
                println!("{USAGE}");
                return Ok(());
            }
            other => {
                eprintln!("unknown argument '{other}'\n{USAGE}");
                std::process::exit(2);
            }
        }
    }
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title(format!("sucklessSerial {VERSION}"))
            .with_inner_size([1360.0, 860.0])
            .with_min_inner_size([800.0, 480.0])
            // So the opacity setting can show the desktop through.
            .with_transparent(true)
            // Wayland matches the window to sucklessSerial.desktop by this.
            .with_app_id("sucklessSerial")
            .with_icon(eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon-256.png")).expect("bundled icon is a valid PNG")),
        ..Default::default()
    };
    eframe::run_native("sucklessSerial", options, Box::new(|cc| Ok(Box::new(app::App::new(cc.egui_ctx.clone(), config)))))
}

#[cfg(test)]
mod tests {
    #[test]
    fn bundled_icon_loads() {
        let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon-256.png")).unwrap();
        assert_eq!((icon.width, icon.height), (256, 256));
    }
}
