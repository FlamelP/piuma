//! Anteprime, GIF e musica su Windows e Linux. Gli MP4 li legge Piuma; per gli altri formati serve `ffmpeg`, se è installato.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use eframe::egui::{self, ColorImage, TextureHandle};

/// Lato più lungo a cui si riducono i fotogrammi.
const SIDE: u32 = 540;
const PACE: u32 = 20;

type Slot = Arc<Mutex<Option<ColorImage>>>;

/// Legge solo il file indicato: un video ricevuto non deve far aprire altro, tanto meno la rete.
fn ffmpeg(source: &Path) -> Result<Command> {
    if !source.is_absolute() {
        bail!(t!("file mancante", "file missing"));
    }
    let program = crate::system::find("ffmpeg").context(t!("serve ffmpeg per questo file", "this file needs ffmpeg"))?;
    let mut command = crate::system::command(program);
    let mut input = std::ffi::OsString::from("file:");
    input.push(source);
    command.args(["-nostdin", "-hide_banner", "-loglevel", "error", "-protocol_whitelist", "file,pipe", "-i"]).arg(input);
    command.stdin(Stdio::null()).stderr(Stdio::null());
    Ok(command)
}

/// Una GIF in movimento. In memoria c'è un fotogramma solo; se nessuno lo guarda, si ferma.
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

/// Chiude il programma anche se si smette prima della fine.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Un'immagine PPM: "P6 larghezza altezza 255" e poi i colori.
fn next_frame(source: &mut impl Read) -> Option<ColorImage> {
    let (mut fields, mut word) = (Vec::new(), String::new());
    while fields.len() < 4 {
        let mut byte = [0];
        source.read_exact(&mut byte).ok()?;
        if !byte[0].is_ascii_whitespace() {
            word.push(byte[0] as char);
        } else if !word.is_empty() {
            fields.push(std::mem::take(&mut word));
        }
        if word.len() > 8 {
            return None;
        }
    }
    let side = |text: &String| text.parse::<usize>().ok().filter(|n| (1..=4096).contains(n));
    let (w, h) = (side(&fields[1])?, side(&fields[2])?);
    if fields[0] != "P6" || fields[3] != "255" {
        return None;
    }
    let mut data = vec![0; w * h * 3];
    source.read_exact(&mut data).ok()?;
    Some(ColorImage::from_rgb([w, h], &data))
}

/// I fotogrammi di un filmato con il loro momento.
type Frames = Box<dyn FnMut() -> Option<(Duration, ColorImage)>>;

fn frames(path: &Path) -> Result<Frames> {
    if let Ok(mut film) = crate::mp4::Pictures::open(path, SIDE) {
        return Ok(Box::new(move || {
            let (at, image) = film.next(|_| true).ok()??;
            let image = crate::frame::upright(crate::h264::shown(&image?), film.turned);
            Some((Duration::try_from_secs_f64(at).ok()?, image))
        }));
    }
    let shape = format!("fps={PACE},scale='min({SIDE},iw)':'min({SIDE},ih)':force_original_aspect_ratio=decrease");
    let child = ffmpeg(path)?.args(["-an", "-vf", &shape, "-f", "image2pipe", "-c:v", "ppm", "pipe:1"]).stdout(Stdio::piped()).spawn()?;
    let mut child = Running(child);
    let mut output = std::io::BufReader::new(child.0.stdout.take().context(t!("video non leggibile", "couldn't read the video"))?);
    let mut count = 0u32;
    Ok(Box::new(move || {
        // Il programma vive quanto chi legge.
        let _alive = &child;
        count += 1;
        next_frame(&mut output).map(|image| (Duration::from_secs((count - 1).into()) / PACE, image))
    }))
}

/// Un giro completo del filmato; falso se non c'è niente da mostrare.
fn once_through(path: &Path, slot: &Slot, stop: &AtomicBool, repaint: &impl Fn()) -> Result<bool> {
    let mut frames = frames(path)?;
    let start = Instant::now();
    let mut late = Duration::ZERO;
    let mut shown = 0u32;
    while let Some((at, frame)) = frames() {
        let due = at + late;
        loop {
            if stop.load(Ordering::Relaxed) {
                return Ok(false);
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
    }
    Ok(shown > 1)
}

/// Primo fotogramma di un video, per l'anteprima.
pub fn still(path: &Path) -> Option<ColorImage> {
    let slot = Slot::default();
    let stop = AtomicBool::new(false);
    let _ = once_through(path, &slot, &stop, &|| stop.store(true, Ordering::Relaxed));
    slot.lock().unwrap_or_else(|p| p.into_inner()).take()
}

/// Legge musica e registrazioni: mono, 16 bit.
pub fn read_sound(path: &Path, rate: u32) -> Result<Vec<i16>> {
    if let Ok(mut sound) = crate::mp4::Sound::open(path) {
        let (mut heard, mut out) = (Vec::new(), Vec::new());
        let mut pace = crate::mp4::Pace::new(sound.rate, rate);
        while out.len() < crate::audio::LONGEST && sound.next(&mut heard)? {
            let mut ready = Vec::new();
            pace.push(&heard, &mut ready);
            out.extend(ready.iter().map(|s| (s.clamp(-1.0, 1.0) * 32767.0) as i16));
            heard.clear();
        }
        return Ok(out);
    }
    let child = ffmpeg(path)?.args(["-vn", "-ac", "1", "-ar", &rate.to_string(), "-f", "s16le", "pipe:1"]).stdout(Stdio::piped()).spawn()?;
    let mut child = Running(child);
    let mut bytes = Vec::new();
    let limit = crate::audio::LONGEST as u64 * 2;
    child.0.stdout.take().context(t!("audio non leggibile", "couldn't read the audio"))?.take(limit).read_to_end(&mut bytes)?;
    if bytes.len() < 2 {
        bail!(t!("il file non contiene audio", "the file has no audio"));
    }
    Ok(bytes.as_chunks::<2>().0.iter().map(|b| i16::from_le_bytes(*b)).collect())
}

fn convert(source: &Path, target: &Path, options: &[&str]) -> Result<()> {
    let _ = std::fs::remove_file(target);
    let done = ffmpeg(source)?.args(options).arg(target).stdout(Stdio::null()).status()?;
    if !done.success() {
        bail!(t!("file non convertito", "file not converted"));
    }
    Ok(())
}

/// Trasforma una .gif nel video muto che WhatsApp si aspetta.
pub fn gif_to_mp4(source: &Path, target: &Path) -> Result<()> {
    convert(source, target, &["-an", "-vf", "scale=trunc(iw/2)*2:trunc(ih/2)*2", "-pix_fmt", "yuv420p", "-movflags", "+faststart", "-f", "mp4"])
}

pub fn to_m4a(source: &Path, target: &Path) -> Result<()> {
    convert(source, target, &["-vn", "-c:a", "aac", "-f", "ipod"])
}

pub fn demo_gif(gif: &Path, mp4: &Path) -> Result<()> {
    let frames = (0..12u8).map(|n| {
        let picture = image::RgbaImage::from_fn(320, 200, |x, _| image::Rgba([60 + n * 10, 110, 150u8.saturating_add((x / 8) as u8), 255]));
        image::Frame::new(picture)
    });
    image::codecs::gif::GifEncoder::new(std::fs::File::create(gif)?).encode_frames(frames)?;
    gif_to_mp4(gif, mp4)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legge_i_fotogrammi_uno_alla_volta() {
        let mut data: &[u8] = b"P6\n2 1\n255\n\x01\x02\x03\x04\x05\x06P6\n1 1\n255\n\x07\x08\x09";
        assert_eq!(next_frame(&mut data).unwrap().resolution(), [2, 1]);
        assert_eq!(next_frame(&mut data).unwrap().pixels()[0], egui::Color32::from_rgb(7, 8, 9));
        assert!(next_frame(&mut data).is_none());
        assert!(next_frame(&mut &b"P6\n99999 1\n255\n"[..]).is_none());
    }
}
