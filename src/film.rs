//! Il lettore dei video dentro Piuma: macOS decodifica e suona, qui si prende solo il fotogramma del momento.

use std::path::Path;

use anyhow::{Context, Result, bail};
use eframe::egui::{self, TextureHandle};
use objc2::rc::Retained;
use objc2::{AnyThread, MainThreadMarker};
use objc2_av_foundation as av;
use objc2_core_media::CMTime;
use objc2_foundation::NSString;

use crate::devices::{self, Kind};

/// Lato più lungo dei fotogrammi: oltre, su una finestra non si vede la differenza.
const SIDE: f64 = 1280.0;

pub struct Film {
    pub path: String,
    player: Retained<av::AVPlayer>,
    item: Retained<av::AVPlayerItem>,
    output: Retained<av::AVPlayerItemVideoOutput>,
    turned: u8,
    texture: Option<TextureHandle>,
    pub playing: bool,
    pub muted: bool,
}

/// I formati che macOS sa riprodurre.
pub fn is_film(path: &str) -> bool {
    let extension = Path::new(path).extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    matches!(extension.as_str(), "mp4" | "mov" | "m4v")
}

/// macOS legge tutti i formati dei telefoni.
pub fn readable(_path: &Path) -> bool {
    true
}

impl Film {
    pub fn open(path: &str) -> Result<Self> {
        let main = MainThreadMarker::new().context(t!("il video si apre solo dalla finestra", "videos open only from the window"))?;
        let url = crate::video::file_url(Path::new(path))?;
        // SAFETY: tutto resta sul thread della finestra; gli oggetti vivono quanto la struttura.
        unsafe {
            let asset = av::AVURLAsset::URLAssetWithURL_options(&url, None);
            let (options, turned) = crate::video::frames(&asset, SIDE)?.1;
            let item = av::AVPlayerItem::playerItemWithAsset(&asset, main);
            let output = av::AVPlayerItemVideoOutput::initWithPixelBufferAttributes(av::AVPlayerItemVideoOutput::alloc(), Some(&options));
            item.addOutput(&output);
            let player = av::AVPlayer::playerWithPlayerItem(Some(&item), main);
            // Un dispositivo scollegato fermerebbe il video: in quel caso si usa quello del sistema.
            if let Some(speaker) = devices::mac_number(Kind::Speaker).and_then(|_| devices::mac_name(Kind::Speaker)) {
                player.setAudioOutputDeviceUniqueID(Some(&NSString::from_str(&speaker)));
            }
            player.play();
            Ok(Self { path: path.into(), player, item, output, turned, texture: None, playing: true, muted: false })
        }
    }

    /// Il fotogramma di adesso. Errore se macOS non sa leggere il video.
    pub fn frame(&mut self, ctx: &egui::Context) -> Result<Option<TextureHandle>> {
        // SAFETY: come in `open`.
        unsafe {
            if self.item.status() == av::AVPlayerItemStatus::Failed {
                bail!(t!("video non leggibile", "couldn't read the video"));
            }
            let now = self.player.currentTime();
            if self.output.hasNewPixelBufferForItemTime(now)
                && let Some(buffer) = self.output.copyPixelBufferForItemTime_itemTimeForDisplay(now, std::ptr::null_mut())
                && let Some(image) = crate::video::picture(&buffer)
            {
                let image = crate::camera::upright(image, self.turned);
                match &mut self.texture {
                    Some(texture) => texture.set(image, egui::TextureOptions::LINEAR),
                    None => self.texture = Some(ctx.load_texture("video", image, egui::TextureOptions::LINEAR)),
                }
            }
        }
        if self.playing && self.length() > 0.0 && self.at() >= self.length() - 0.05 {
            self.playing = false;
        }
        Ok(self.texture.clone())
    }

    pub fn at(&self) -> f64 {
        // SAFETY: come in `open`.
        let at = unsafe { self.player.currentTime().seconds() };
        if at.is_finite() { at.max(0.0) } else { 0.0 }
    }

    /// Zero finché macOS non l'ha letta.
    pub fn length(&self) -> f64 {
        // SAFETY: come in `open`.
        let length = unsafe { self.item.duration().seconds() };
        if length.is_finite() { length.max(0.0) } else { 0.0 }
    }

    pub fn toggle(&mut self) {
        if !self.playing && self.length() > 0.0 && self.at() >= self.length() - 0.1 {
            self.seek(0.0);
        }
        self.playing = !self.playing;
        // SAFETY: come in `open`.
        unsafe { if self.playing { self.player.play() } else { self.player.pause() } }
    }

    pub fn seek(&mut self, seconds: f64) {
        // SAFETY: come in `open`.
        unsafe {
            let near = CMTime::with_seconds(0.05, 600);
            self.player.seekToTime_toleranceBefore_toleranceAfter(CMTime::with_seconds(seconds.clamp(0.0, self.length()), 600), near, near);
        }
    }

    pub fn mute(&mut self) {
        self.muted = !self.muted;
        // SAFETY: come in `open`.
        unsafe { self.player.setMuted(self.muted) }
    }
}

impl Drop for Film {
    fn drop(&mut self) {
        // SAFETY: come in `open`.
        unsafe { self.player.pause() }
    }
}
