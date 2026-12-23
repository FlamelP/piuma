//! Il lettore dei video dentro Piuma su Windows e Linux. Un thread legge e suona; la finestra prende il fotogramma del momento.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use eframe::egui::{self, ColorImage, TextureHandle};

use crate::mp4::{Pace, Pictures, Sound};

/// Lato più lungo dei fotogrammi: oltre, su una finestra non si vede la differenza.
const SIDE: u32 = 1280;

pub struct Film {
    pub path: String,
    shared: Arc<Shared>,
    texture: Option<TextureHandle>,
    pub playing: bool,
    pub muted: bool,
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    stop: AtomicBool,
}

#[derive(Default)]
struct State {
    playing: bool,
    muted: bool,
    at: f64,
    length: f64,
    /// Dove saltare, finché il fotogramma di arrivo non è pronto.
    jump: Option<f64>,
    landing: bool,
    image: Option<ColorImage>,
    failed: bool,
    sound: VecDeque<f32>,
    sound_over: bool,
    /// Il tempo lo segna la scheda audio, se sta suonando.
    ticking: bool,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }
}

pub fn is_film(path: &str) -> bool {
    let extension = Path::new(path).extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    matches!(extension.as_str(), "mp4" | "mov" | "m4v")
}

/// Vero se Piuma sa mostrare questo video.
pub fn readable(path: &Path) -> bool {
    Pictures::open(path, 64).is_ok_and(|mut p| matches!(p.next(|_| true), Ok(Some((_, Some(_))))))
}

impl Film {
    pub fn open(path: &str) -> Result<Self> {
        let shared = Arc::new(Shared::default());
        shared.state().playing = true;
        let (mine, source) = (shared.clone(), PathBuf::from(path));
        std::thread::spawn(move || {
            let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(&source, &mine)));
            if let Err(e) = done.unwrap_or_else(|_| Err(anyhow::anyhow!("panic"))) {
                eprintln!("video: {e:#}");
                mine.state().failed = true;
            }
        });
        Ok(Self { path: path.into(), shared, texture: None, playing: true, muted: false })
    }

    /// Il fotogramma di adesso. Errore se il video non si può leggere.
    pub fn frame(&mut self, ctx: &egui::Context) -> Result<Option<TextureHandle>> {
        let mut state = self.shared.state();
        if state.failed {
            bail!(t!("video non leggibile", "couldn't read the video"));
        }
        self.playing = state.playing;
        if state.landing || state.jump.is_some() {
            ctx.request_repaint_after(Duration::from_millis(16));
        }
        let image = state.image.take();
        drop(state);
        if let Some(image) = image {
            match &mut self.texture {
                Some(texture) => texture.set(image, egui::TextureOptions::LINEAR),
                None => self.texture = Some(ctx.load_texture("video", image, egui::TextureOptions::LINEAR)),
            }
        }
        Ok(self.texture.clone())
    }

    pub fn at(&self) -> f64 {
        let state = self.shared.state();
        state.jump.unwrap_or(state.at)
    }

    /// Zero finché non si è letta.
    pub fn length(&self) -> f64 {
        self.shared.state().length
    }

    pub fn toggle(&mut self) {
        if !self.playing && self.length() > 0.0 && self.at() >= self.length() - 0.1 {
            self.seek(0.0);
        }
        self.playing = !self.playing;
        self.shared.state().playing = self.playing;
    }

    pub fn seek(&mut self, seconds: f64) {
        let mut state = self.shared.state();
        let end = (state.length - 0.1).max(0.0);
        state.jump = Some(seconds.clamp(0.0, end));
    }

    pub fn mute(&mut self) {
        self.muted = !self.muted;
        self.shared.state().muted = self.muted;
    }
}

impl Drop for Film {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
    }
}

/// Apre l'uscita audio; il tempo del film avanza con i campioni che escono davvero.
fn speaker(shared: &Arc<Shared>) -> Result<(cpal::Stream, u32)> {
    let Some(device) = cpal::default_host().default_output_device() else { bail!(t!("nessuna uscita audio", "no audio output")) };
    let rate = device.default_output_config()?.sample_rate();
    let (mine, broken) = (shared.clone(), shared.clone());
    let stream = crate::audio::speak(
        &device,
        move |out| {
            let mut state = mine.state();
            let running = state.playing && state.jump.is_none() && !state.landing;
            for sample in out {
                *sample = 0.0;
                if !running {
                    continue;
                }
                if let Some(next) = state.sound.pop_front() {
                    *sample = if state.muted { 0.0 } else { next };
                } else if !state.sound_over {
                    // Il suono è in ritardo: si aspetta, così resta insieme alle immagini.
                    continue;
                }
                state.at += 1.0 / f64::from(rate);
            }
        },
        move |e| {
            eprintln!("audio: {e}");
            broken.state().ticking = false;
        },
    )?;
    stream.play()?;
    Ok((stream, rate))
}

fn run(path: &Path, shared: &Arc<Shared>) -> Result<()> {
    let mut film = Pictures::open(path, SIDE)?;
    let mut sound = Sound::open(path).ok();
    let length = film.length.max(sound.as_ref().map_or(0.0, |s| s.length));
    // Senza altoparlanti il video si guarda lo stesso, muto.
    let output = sound.is_some().then(|| speaker(shared).inspect_err(|e| eprintln!("audio: {e:#}")).ok()).flatten();
    let rate = output.as_ref().map_or(48_000, |(_, rate)| *rate);
    let new_pace = |s: &Option<Sound>| Pace::new(s.as_ref().map_or(rate, |s| s.rate), rate);
    let mut pace = new_pace(&sound);
    {
        let mut state = shared.state();
        (state.length, state.ticking, state.sound_over, state.landing) = (length, output.is_some(), output.is_none(), true);
    }
    let (mut pending, mut over) = (None, false);
    let (mut target, mut turn, mut shown) = (0.0, Instant::now(), Instant::now());
    while !shared.stop.load(Ordering::Relaxed) {
        let jump = {
            let mut state = shared.state();
            let jump = state.jump.take();
            if let Some(to) = jump {
                state.sound.clear();
                (state.at, state.landing, state.sound_over) = (to, true, output.is_none());
            }
            jump
        };
        if let Some(to) = jump {
            film.seek(to)?;
            if let Some(sound) = &mut sound {
                sound.seek(to);
            }
            pace = new_pace(&sound);
            (pending, over, target) = (None, false, to);
        }

        // Mezzo secondo di suono pronto basta a non interrompersi.
        if output.is_some() && let Some(sound) = &mut sound {
            while { let state = shared.state(); !state.sound_over && state.sound.len() < rate as usize / 2 } {
                let (mut heard, mut ready) = (Vec::new(), Vec::new());
                let more = sound.next(&mut heard).unwrap_or(false);
                pace.push(&heard, &mut ready);
                let mut state = shared.state();
                state.sound.extend(ready);
                state.sound_over = !more;
            }
        }

        let (at, landing, playing) = {
            let mut state = shared.state();
            let passed = turn.elapsed().as_secs_f64();
            turn = Instant::now();
            if state.playing && !state.landing && !state.ticking {
                state.at += passed;
            }
            (state.at, state.landing, state.playing)
        };

        if pending.is_none() && !over {
            // Se si resta indietro si saltano fotogrammi, ma ogni tanto uno si mostra.
            let slow = shown.elapsed() > Duration::from_millis(300);
            pending = film.next(|time| if landing { time >= target - 0.02 } else { slow || time >= at - 0.1 })?;
            over = pending.is_none();
        }
        match pending.take() {
            Some((_, None)) => continue,
            Some((time, Some(image))) if landing || time <= at => {
                let image = crate::frame::upright(crate::h264::shown(&image), film.turned);
                let mut state = shared.state();
                // Se intanto si è chiesto un altro punto, questo fotogramma non serve più.
                if state.jump.is_none() {
                    (state.image, state.landing) = (Some(image), false);
                }
                shown = Instant::now();
                continue;
            }
            later => pending = later,
        }
        if over {
            let mut state = shared.state();
            state.landing = false;
            if at >= length - 0.02 && state.jump.is_none() {
                (state.playing, state.at) = (false, length);
            }
        }
        std::thread::sleep(Duration::from_millis(if playing { 5 } else { 30 }));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait(film: &mut Film, ctx: &egui::Context, what: &str, done: impl Fn(&Film, bool) -> bool) {
        let start = Instant::now();
        loop {
            let shown = film.frame(ctx).unwrap().is_some();
            if done(film, shown) {
                return;
            }
            assert!(start.elapsed() < Duration::from_secs(8), "{what}: {} di {}", film.at(), film.length());
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn il_film_scorre_salta_e_finisce() {
        // Muto, perché la prova non si senta e non dipenda dagli altoparlanti.
        let Some(path) = crate::mp4::tests::sample("film", &["-an"]) else { return };
        assert!(readable(&path));
        let ctx = egui::Context::default();
        let mut film = Film::open(path.to_str().unwrap()).unwrap();
        wait(&mut film, &ctx, "inizio", |f, shown| shown && f.at() > 0.3);
        assert!((film.length() - 3.0).abs() < 0.05);
        film.toggle();
        let paused = film.at();
        std::thread::sleep(Duration::from_millis(150));
        assert!((film.at() - paused).abs() < 0.06, "in pausa sta fermo");
        film.seek(2.0);
        wait(&mut film, &ctx, "salto", |f, _| { let s = f.shared.state(); s.jump.is_none() && !s.landing });
        assert!((film.at() - 2.0).abs() < 0.05);
        film.toggle();
        wait(&mut film, &ctx, "fine", |f, _| !f.playing);
        assert!((film.at() - film.length()).abs() < 0.05);
        std::fs::remove_file(path).unwrap();
        let mut missing = Film::open("/non/esiste.mp4").unwrap();
        std::thread::sleep(Duration::from_millis(200));
        assert!(missing.frame(&ctx).is_err());
    }
}
