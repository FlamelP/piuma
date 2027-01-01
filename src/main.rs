//! Piuma: tutte le chat in una finestra leggera. WhatsApp e Telegram.

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

#[macro_use]
mod lang;

mod actions;
mod api;
mod audio;
mod calls;
#[cfg_attr(not(target_os = "macos"), path = "altrove/camera.rs")]
mod camera;
mod clip;
mod demo;
mod devices;
#[path = "altrove/eco.rs"]
mod eco;
#[cfg_attr(not(target_os = "macos"), path = "altrove/film.rs")]
mod film;
mod frame;
#[cfg(any(test, not(target_os = "macos")))]
#[path = "altrove/h264.rs"]
#[cfg_attr(target_os = "macos", allow(dead_code))]
mod h264;
#[cfg(any(test, not(target_os = "macos")))]
#[path = "altrove/mp4.rs"]
mod mp4;
// Sul Mac queste due si compilano solo per provarle.
#[cfg(all(test, target_os = "macos"))]
#[path = "altrove/film.rs"]
#[allow(dead_code)]
mod film_altrove;
#[cfg(all(test, target_os = "macos"))]
#[path = "altrove/video.rs"]
#[allow(dead_code)]
mod video_altrove;
mod giphy;
mod hub;
mod mcp;
#[cfg_attr(not(target_os = "macos"), path = "altrove/notify.rs")]
mod notify;
mod orders;
mod permission;
mod preview;
mod pulse;
mod queue;
mod scribe;
#[cfg(target_os = "linux")]
#[path = "altrove/pipewire.rs"]
mod pipewire;
#[cfg_attr(not(target_os = "macos"), path = "altrove/share.rs")]
mod share;
mod sticker;
mod store;
mod system;
mod tacitus;
mod telegram;
mod ui;
mod update;
#[cfg_attr(not(target_os = "macos"), path = "altrove/video.rs")]
mod video;
mod whatsapp;
mod wire;

use anyhow::Result;
use eframe::egui;

use store::Store;

/// Sul Mac vuota apposta: così resta l'icona di Piuma.app e non quella della libreria.
fn icon() -> egui::IconData {
    if system::MAC { egui::IconData::default() } else { eframe::icon_data::from_png_bytes(include_bytes!("../docs/icon.png")).unwrap_or_default() }
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let value = |name: &str| args.iter().position(|a| a == name).and_then(|at| args.get(at + 1)).cloned();
    if args.iter().any(|arg| arg == "--mcp") {
        let dir = system::data_dir()?;
        let store = Store::open_shared(&dir.join("piuma.db"))?;
        lang::apply(store.setting(lang::SETTING).as_deref());
        return mcp::serve(&store, &dir);
    }
    // --demo [--scena nome] [--tema chiaro|scuro] [--lingua it|en] [--cattura file.png]
    let demo = args.iter().any(|arg| arg == "--demo");
    let (scene, theme, shot) = (value("--scena"), value("--tema"), value("--cattura"));
    let (store, dir) = if demo {
        let store = Store::in_memory()?;
        demo::fill(&store)?;
        (store, std::env::temp_dir())
    } else {
        let dir = system::data_dir()?;
        actions::sweep_once(&dir);
        (Store::open(&dir.join("piuma.db"))?, dir)
    };

    lang::apply(value("--lingua").or_else(|| store.setting(lang::SETTING)).as_deref());

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Piuma")
            .with_icon(icon())
            .with_app_id("piuma")
            .with_inner_size([1080.0, 720.0])
            .with_min_inner_size([680.0, 420.0]),
        ..Default::default()
    };
    let handle = runtime.handle().clone();
    eframe::run_native(
        "Piuma",
        options,
        Box::new(move |cc| {
            devices::load(&store);
            let hub = hub::Hub::new(store, dir, cc.egui_ctx.clone());
            permission::load(&hub);
            match theme.as_deref() {
                Some("chiaro") => cc.egui_ctx.set_theme(egui::Theme::Light),
                Some("scuro") => cc.egui_ctx.set_theme(egui::Theme::Dark),
                _ => {}
            }
            let mut app = ui::App::new(&cc.egui_ctx, hub.clone(), handle, demo);
            if !demo {
                notify::start(&hub);
                update::start(&hub);
                api::start(&hub);
            }
            if demo {
                demo::animate(&hub);
                let shot = shot.map(|path| ui::Shot { path: path.into(), frames: 0 });
                app.stage(scene.as_deref().unwrap_or_default(), shot);
            }
            Ok(Box::new(app))
        }),
    )
    .map_err(|e| anyhow::anyhow!(tf!("finestra non disponibile: {e}", "window not available: {e}")))?;
    runtime.shutdown_timeout(std::time::Duration::from_secs(3));
    Ok(())
}
