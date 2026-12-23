//! Su Windows e Linux i video si aprono con il lettore del sistema.

use std::path::Path;

use anyhow::{Result, bail};
use eframe::egui::{self, TextureHandle};

pub struct Film {
    pub path: String,
    pub playing: bool,
    pub muted: bool,
}

pub fn is_film(path: &str) -> bool {
    let extension = Path::new(path).extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    matches!(extension.as_str(), "mp4" | "mov" | "m4v")
}

impl Film {
    pub fn open(_path: &str) -> Result<Self> {
        bail!("si apre con il lettore del sistema");
    }

    pub fn frame(&mut self, _ctx: &egui::Context) -> Result<Option<TextureHandle>> {
        Ok(None)
    }

    pub fn at(&self) -> f64 {
        0.0
    }

    pub fn length(&self) -> f64 {
        0.0
    }

    pub fn toggle(&mut self) {}

    pub fn seek(&mut self, _seconds: f64) {}

    pub fn mute(&mut self) {}
}
