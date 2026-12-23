//! Piuma: tutte le chat in una finestra leggera. WhatsApp e Telegram.

#[macro_use]
mod lang;

mod actions;
mod audio;
mod calls;
mod camera;
mod demo;
mod film;
mod giphy;
mod hub;
mod mcp;
mod notify;
mod preview;
mod scribe;
mod store;
mod telegram;
mod ui;
mod video;
mod whatsapp;

use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::PathBuf;

use anyhow::{Context, Result};
use eframe::egui;

use store::Store;

/// Cartella dei dati, accessibile solo all'utente: contiene le chat e le chiavi di accesso.
fn data_dir() -> Result<PathBuf> {
    let home = std::env::var_os("HOME").context(t!("cartella utente non trovata", "home folder not found"))?;
    let dir = PathBuf::from(home).join("Library/Application Support/Piuma");
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    Ok(dir)
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let value = |name: &str| args.iter().position(|a| a == name).and_then(|at| args.get(at + 1)).cloned();
    if args.iter().any(|arg| arg == "--mcp") {
        let dir = data_dir()?;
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
        let dir = data_dir()?;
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
            // Vuota apposta: così resta l'icona di Piuma.app e non quella della libreria.
            .with_icon(egui::IconData::default())
            .with_inner_size([1080.0, 720.0])
            .with_min_inner_size([680.0, 420.0]),
        ..Default::default()
    };
    let handle = runtime.handle().clone();
    eframe::run_native(
        "Piuma",
        options,
        Box::new(move |cc| {
            let hub = hub::Hub::new(store, dir, cc.egui_ctx.clone());
            match theme.as_deref() {
                Some("chiaro") => cc.egui_ctx.set_theme(egui::Theme::Light),
                Some("scuro") => cc.egui_ctx.set_theme(egui::Theme::Dark),
                _ => {}
            }
            let mut app = ui::App::new(&cc.egui_ctx, hub.clone(), handle, demo);
            if !demo {
                notify::start(&hub);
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
