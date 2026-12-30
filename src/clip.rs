//! Immagini in movimento nella conversazione: le GIF, che WhatsApp manda come brevi video muti, e gli adesivi animati.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use eframe::egui::{self, ColorImage, TextureHandle};
use image::{AnimationDecoder, ImageDecoder};

/// Lato più lungo a cui si riducono i fotogrammi.
pub const SIDE: u32 = 540;
/// Un'immagine animata ricevuta non deve poter esaurire la memoria.
const WIDEST: u32 = 2048;

type Slot = Arc<Mutex<Option<ColorImage>>>;

/// Un filmato in ciclo. In memoria c'è un fotogramma solo; se nessuno lo guarda, si ferma.
pub struct Clip {
    slot: Slot,
    stop: Arc<AtomicBool>,
    texture: Option<TextureHandle>,
    /// Disegnata in questo giro: se resta falso, si butta.
    pub used: bool,
}

impl Clip {
    pub fn start(path: PathBuf, repaint: impl Fn() + Send + 'static) -> Self {
        let slot = Slot::default();
        let stop = Arc::new(AtomicBool::new(false));
        let shared = (slot.clone(), stop.clone());
        std::thread::spawn(move || {
            while !shared.1.load(Ordering::Relaxed) {
                match once_through(&path, &shared.0, &shared.1, &repaint) {
                    Ok(true) => {}
                    Ok(false) => break,
                    Err(e) => {
                        eprintln!("gif: {e:#}");
                        break;
                    }
                }
            }
        });
        Self { slot, stop, texture: None, used: true }
    }

    pub fn texture(&mut self, ctx: &egui::Context, moving: bool) -> Option<TextureHandle> {
        self.used = true;
        if (moving || self.texture.is_none())
            && let Some(frame) = self.slot.lock().unwrap_or_else(|p| p.into_inner()).take()
        {
            match &mut self.texture {
                Some(texture) => texture.set(frame, egui::TextureOptions::LINEAR),
                None => self.texture = Some(ctx.load_texture("gif", frame, egui::TextureOptions::LINEAR)),
            }
        }
        self.texture.clone()
    }
}

impl Drop for Clip {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn extension(path: &Path) -> String {
    path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default()
}

/// Passa in rassegna i fotogrammi con il loro momento, finché `see` ne vuole.
pub fn walk(path: &Path, side: u32, see: &mut dyn FnMut(Duration, ColorImage) -> bool) -> Result<()> {
    let open = || -> Result<_> { Ok(std::io::BufReader::new(std::fs::File::open(path)?)) };
    match extension(path).as_str() {
        "webp" => {
            let decoder = image::codecs::webp::WebPDecoder::new(open()?)?;
            narrow(&decoder)?;
            if decoder.has_animation() {
                return pages(decoder.into_frames(), side, see);
            }
            let image = image::DynamicImage::from_decoder(decoder)?.thumbnail(side, side).to_rgba8();
            see(Duration::ZERO, colors(&image));
            Ok(())
        }
        "gif" => {
            let decoder = image::codecs::gif::GifDecoder::new(open()?)?;
            narrow(&decoder)?;
            pages(decoder.into_frames(), side, see)
        }
        _ => crate::video::walk(path, side, see),
    }
}

/// Se è un'immagine animata, senza leggerla tutta.
pub fn is_animated(path: &Path) -> bool {
    let Ok(file) = std::fs::File::open(path) else { return false };
    let file = std::io::BufReader::new(file);
    match extension(path).as_str() {
        "webp" => image::codecs::webp::WebPDecoder::new(file).is_ok_and(|d| d.has_animation()),
        "gif" => image::codecs::gif::GifDecoder::new(file).is_ok_and(|d| d.into_frames().take(2).filter(Result::is_ok).count() == 2),
        _ => false,
    }
}

fn narrow(decoder: &impl ImageDecoder) -> Result<()> {
    let (w, h) = decoder.dimensions();
    if w > WIDEST || h > WIDEST {
        bail!(t!("immagine troppo grande", "the image is too large"));
    }
    Ok(())
}

fn colors(image: &image::RgbaImage) -> ColorImage {
    ColorImage::from_rgba_unmultiplied([image.width() as usize, image.height() as usize], image.as_raw())
}

fn pages(frames: image::Frames<'_>, side: u32, see: &mut dyn FnMut(Duration, ColorImage) -> bool) -> Result<()> {
    let (mut at, mut last, mut count) = (Duration::ZERO, None, 0);
    for frame in frames {
        let frame = frame.context(t!("immagine non leggibile", "couldn't read the image"))?;
        let delay = Duration::from(frame.delay());
        let image = image::DynamicImage::ImageRgba8(frame.into_buffer());
        let image = colors(&if image.width().max(image.height()) > side { image.thumbnail(side, side) } else { image }.to_rgba8());
        last = Some(image.clone());
        count += 1;
        if !see(at, image) {
            return Ok(());
        }
        // Come i browser: i tempi troppo brevi valgono un decimo di secondo.
        at += if delay < Duration::from_millis(20) { Duration::from_millis(100) } else { delay };
    }
    // L'ultimo fotogramma si ripete, altrimenti durerebbe un istante.
    if let Some(image) = last.filter(|_| count > 1) {
        see(at, image);
    }
    Ok(())
}

/// Un giro completo; falso se non c'è niente che si muove, o se si è smesso prima.
fn once_through(path: &Path, slot: &Slot, stop: &AtomicBool, repaint: &impl Fn()) -> Result<bool> {
    let start = Instant::now();
    let mut late = Duration::ZERO;
    let mut shown = 0;
    walk(path, SIDE, &mut |at, frame| {
        let due = at + late;
        loop {
            if stop.load(Ordering::Relaxed) {
                return false;
            }
            let waiting = slot.lock().unwrap_or_else(|p| p.into_inner()).is_some();
            let left = due.saturating_sub(start.elapsed());
            if !waiting && left.is_zero() {
                break;
            }
            // Con la finestra nascosta nessuno prende il fotogramma: si aspetta senza lavorare.
            std::thread::sleep(if waiting { Duration::from_millis(15) } else { left.min(Duration::from_millis(100)) });
        }
        late += start.elapsed().saturating_sub(due);
        *slot.lock().unwrap_or_else(|p| p.into_inner()) = Some(frame);
        shown += 1;
        repaint();
        true
    })?;
    Ok(shown > 1 && !stop.load(Ordering::Relaxed))
}

/// Primo fotogramma, per l'anteprima.
pub fn still(path: &Path) -> Option<ColorImage> {
    let mut first = None;
    let _ = walk(path, SIDE, &mut |_, frame| {
        first = Some(frame);
        false
    });
    first
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn un_giro_mostra_ogni_fotogramma_e_poi_ricomincia() {
        let gif = std::env::temp_dir().join(format!("piuma-giro-{}.gif", std::process::id()));
        {
            let mut encoder = image::codecs::gif::GifEncoder::new(std::fs::File::create(&gif).unwrap());
            for color in [[220, 20, 20, 255], [20, 20, 220, 255], [20, 200, 20, 255]] {
                let frame = image::RgbaImage::from_pixel(65, 49, image::Rgba(color));
                encoder.encode_frame(image::Frame::from_parts(frame, 0, 0, image::Delay::from_numer_denom_ms(50, 1))).unwrap();
            }
        }
        let (sender, frames) = std::sync::mpsc::channel();
        let slot = Slot::default();
        let taken = slot.clone();
        let more = once_through(&gif, &slot, &AtomicBool::new(false), &move || {
            let _ = sender.send(taken.lock().unwrap().take().unwrap());
        });
        assert!(more.unwrap(), "si muove: ricomincia");
        assert_eq!(frames.iter().count(), 4, "l'ultimo si ripete per durare quanto deve");
        assert!(is_animated(&gif));
        assert!(!once_through(&gif, &slot, &AtomicBool::new(true), &|| {}).unwrap(), "fermato");
        assert_eq!(still(&gif).unwrap().resolution(), [65, 49]);
        let _ = std::fs::remove_file(gif);
    }

    #[test]
    fn un_file_mancante_non_ferma_niente() {
        for path in ["", "/non/esiste.mp4", "/non/esiste.webp"] {
            assert!(still(Path::new(path)).is_none());
            assert!(!is_animated(Path::new(path)));
        }
    }
}
