//! Immagini a schermo: si rimpiccioliscono in un thread a parte e restano in memoria solo le ultime viste.

use std::collections::HashMap;
use std::sync::mpsc;

use eframe::egui::{self, ColorImage, TextureHandle, TextureOptions};

/// Memoria per le immagini a schermo: oltre, si scartano le meno recenti.
const BUDGET: usize = 40 * 1024 * 1024;

enum Entry {
    Loading,
    Ready(TextureHandle),
    Broken,
}

pub struct Pictures {
    entries: HashMap<String, (Entry, u64)>,
    sender: mpsc::Sender<(String, Option<ColorImage>)>,
    receiver: mpsc::Receiver<(String, Option<ColorImage>)>,
    tick: u64,
}

impl Default for Pictures {
    fn default() -> Self {
        let (sender, receiver) = mpsc::channel();
        Self { entries: HashMap::new(), sender, receiver, tick: 0 }
    }
}

impl Pictures {
    /// Da chiamare a ogni disegno: raccoglie le immagini pronte e scarta le meno recenti.
    pub fn collect(&mut self, ctx: &egui::Context) {
        self.tick += 1;
        while let Ok((path, image)) = self.receiver.try_recv() {
            let entry = match image {
                Some(image) => Entry::Ready(ctx.load_texture(&path, image, TextureOptions::LINEAR)),
                None => Entry::Broken,
            };
            self.entries.insert(path, (entry, self.tick));
        }
        let size = |entry: &Entry| if let Entry::Ready(t) = entry { t.byte_size() } else { 0 };
        let mut total: usize = self.entries.values().map(|(entry, _)| size(entry)).sum();
        while total > BUDGET || self.entries.len() > 400 {
            // Quelle dell'ultimo disegno restano, anche se sono tante.
            let old = self.entries.iter().filter(|(_, (e, used))| *used + 1 < self.tick && !matches!(e, Entry::Loading));
            let Some(oldest) = old.min_by_key(|(_, (_, used))| *used).map(|(k, _)| k.clone()) else { break };
            total -= self.entries.remove(&oldest).map_or(0, |(entry, _)| size(&entry));
        }
    }

    /// Il file è cambiato: la prossima volta si rilegge.
    pub fn forget(&mut self, path: &str) {
        self.entries.retain(|key, _| key.split_once(' ').is_none_or(|(_, of)| of != path));
    }

    /// `Ok(None)` mentre carica, `Err` se il file non è un'immagine leggibile.
    pub fn get(&mut self, ctx: &egui::Context, path: &str, side: u32) -> Result<Option<TextureHandle>, ()> {
        let file = path.to_string();
        self.load(ctx, format!("{side} {path}"), move || decode(&file, side))
    }

    pub fn load(&mut self, ctx: &egui::Context, key: String, read: impl FnOnce() -> Option<ColorImage> + Send + 'static) -> Result<Option<TextureHandle>, ()> {
        if let Some((entry, used)) = self.entries.get_mut(&key) {
            *used = self.tick;
            return match entry {
                Entry::Ready(texture) => Ok(Some(texture.clone())),
                Entry::Loading => Ok(None),
                Entry::Broken => Err(()),
            };
        }
        self.entries.insert(key.clone(), (Entry::Loading, self.tick));
        let (sender, ctx) = (self.sender.clone(), ctx.clone());
        std::thread::spawn(move || {
            let _ = sender.send((key, read()));
            ctx.request_repaint();
        });
        Ok(None)
    }
}

/// Miniature arrivate dentro un messaggio.
pub fn from_memory(bytes: &[u8]) -> Option<ColorImage> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format().ok()?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(16 * 1024 * 1024);
    reader.limits(limits);
    let image = reader.decode().ok()?.thumbnail(480, 480).to_rgba8();
    Some(ColorImage::from_rgba_unmultiplied([image.width() as usize, image.height() as usize], image.as_raw()))
}

pub fn decode(path: &str, side: u32) -> Option<ColorImage> {
    // Di un video si mostra il primo fotogramma.
    if [".mp4", ".mov", ".m4v"].iter().any(|e| path.ends_with(e)) {
        return crate::clip::still(std::path::Path::new(path));
    }
    let mut reader = image::ImageReader::open(path).ok()?.with_guessed_format().ok()?;
    // Un'immagine ricevuta non deve poter esaurire la memoria.
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(256 * 1024 * 1024);
    reader.limits(limits);
    let image = reader.decode().ok()?.thumbnail(side, side).to_rgba8();
    let size = [image.width() as usize, image.height() as usize];
    Some(ColorImage::from_rgba_unmultiplied(size, image.as_raw()))
}
