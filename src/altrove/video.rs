//! Anteprime, GIF e musica su Windows e Linux. Gli MP4 li legge Piuma; per gli altri formati serve `ffmpeg`, se è installato.

use std::io::Read;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use eframe::egui::ColorImage;

const PACE: u32 = 20;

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

fn frames(path: &Path, side: u32) -> Result<Frames> {
    if let Ok(mut film) = crate::mp4::Pictures::open(path, side) {
        return Ok(Box::new(move || {
            let (at, image) = film.next(|_| true).ok()??;
            let image = crate::frame::upright(crate::h264::shown(&image?), film.turned);
            Some((Duration::try_from_secs_f64(at).ok()?, image))
        }));
    }
    let shape = format!("fps={PACE},scale='min({side},iw)':'min({side},ih)':force_original_aspect_ratio=decrease");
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

/// Passa in rassegna i fotogrammi con il loro momento, finché `see` ne vuole.
pub fn walk(path: &Path, side: u32, see: &mut dyn FnMut(Duration, ColorImage) -> bool) -> Result<()> {
    let mut frames = frames(path, side)?;
    while let Some((at, frame)) = frames() {
        if !see(at, frame) {
            break;
        }
    }
    Ok(())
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
        assert_eq!(next_frame(&mut data).unwrap().pixels()[0], eframe::egui::Color32::from_rgb(7, 8, 9));
        assert!(next_frame(&mut data).is_none());
        assert!(next_frame(&mut &b"P6\n99999 1\n255\n"[..]).is_none());
    }
}
