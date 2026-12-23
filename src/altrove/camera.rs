//! Su Windows e Linux si chiama solo a voce: le videochiamate usano la fotocamera e i codificatori del Mac.

use anyhow::{Result, bail};
use eframe::egui::ColorImage;

pub struct Decoder;

impl Decoder {
    pub fn new() -> Self {
        Self
    }

    pub fn decode(&mut self, _unit: &[u8]) -> Result<Option<ColorImage>> {
        Ok(None)
    }
}

pub fn pool<T>(work: impl FnOnce() -> T) -> T {
    work()
}

pub fn upright(image: ColorImage, _turned: u8) -> ColorImage {
    image
}

pub struct Camera;

impl Camera {
    pub async fn open(_frames: async_channel::Sender<Vec<u8>>, _show: impl Fn(ColorImage) + Send + Sync + 'static) -> Result<Self> {
        bail!(t!("Su questo sistema si chiama solo a voce", "On this system calls are voice only"));
    }

    pub fn refresh(&self) {}
}
