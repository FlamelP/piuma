//! Le GIF di WhatsApp sono brevi video muti: qui si leggono un fotogramma alla volta, e le .gif diventano mp4.

use std::path::{Path, PathBuf};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use eframe::egui::{self, ColorImage, TextureHandle};
use image::AnimationDecoder;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::AnyObject;
use objc2_av_foundation as av;
use objc2_core_media::{CMSampleBuffer, CMTime};
use objc2_core_video as cv;
use objc2_foundation::{NSDictionary, NSNumber, NSString, NSURL};

pub const BGRA: u32 = 0x4247_5241;
/// Lato più lungo a cui si riducono i fotogrammi.
const SIDE: f64 = 540.0;

type Slot = Arc<Mutex<Option<ColorImage>>>;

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
                match autoreleasepool(|_| once_through(&path, &shared.0, &shared.1, &repaint)) {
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

/// Un percorso vuoto farebbe cadere macOS, non dare un errore.
pub fn file_url(path: &Path) -> Result<Retained<NSURL>> {
    if path.as_os_str().is_empty() {
        bail!(t!("file mancante", "file missing"));
    }
    Ok(NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy())))
}

pub fn settings(pairs: &[(&NSString, &AnyObject)]) -> Retained<NSDictionary<NSString, AnyObject>> {
    let (keys, values): (Vec<_>, Vec<_>) = pairs.iter().copied().unzip();
    NSDictionary::from_slices(&keys, &values)
}

type Options = Retained<NSDictionary<NSString, AnyObject>>;

/// La traccia video, con la misura a cui ridurla e di quanto va raddrizzata: i telefoni registrano di lato e lo annotano.
pub fn frames(asset: &av::AVAsset, side: f64) -> Result<(Retained<av::AVAssetTrack>, (Options, u8))> {
    // SAFETY: l'archivio è vivo per tutta la chiamata.
    unsafe {
        #[allow(deprecated)]
        let tracks = asset.tracksWithMediaType(av::AVMediaTypeVideo.context(t!("video non disponibile", "video not available"))?);
        let track = tracks.firstObject().context(t!("il file non contiene un video", "the file has no video"))?;
        let (size, turn) = (track.naturalSize(), track.preferredTransform());
        let scale = (side / size.width.max(size.height)).min(1.0);
        let (width, height) = ((size.width * scale).max(2.0) as i32 / 2 * 2, (size.height * scale).max(2.0) as i32 / 2 * 2);
        let (format, w, h) = (NSNumber::new_u32(BGRA), NSNumber::new_i32(width), NSNumber::new_i32(height));
        let names = ["PixelFormatType", "Width", "Height"].map(NSString::from_str);
        let options = settings(&[(&names[0], &format), (&names[1], &w), (&names[2], &h)]);
        let turned = if turn.b > 0.5 { 3 } else if turn.b < -0.5 { 1 } else if turn.a < -0.5 { 2 } else { 0 };
        Ok((track, (options, turned)))
    }
}

/// Un giro completo del filmato; falso se non c'è niente da mostrare.
fn once_through(path: &Path, slot: &Slot, stop: &AtomicBool, repaint: &impl Fn()) -> Result<bool> {
    let url = file_url(path)?;
    // SAFETY: oggetti usati solo da questo thread e tenuti in vita dalle variabili locali.
    unsafe {
        let asset = av::AVURLAsset::URLAssetWithURL_options(&url, None);
        let (track, (options, turned)) = frames(&asset, SIDE)?;
        let output = av::AVAssetReaderTrackOutput::assetReaderTrackOutputWithTrack_outputSettings(&track, Some(&options));
        let reader = av::AVAssetReader::assetReaderWithAsset_error(&asset).map_err(|e| anyhow::anyhow!("{}", e.localizedDescription()))?;
        reader.addOutput(&output);
        if !reader.startReading() {
            bail!(t!("video non leggibile", "couldn't read the video"));
        }
        let start = Instant::now();
        let mut late = Duration::ZERO;
        let mut shown = 0;
        while let Some(sample) = output.copyNextSampleBuffer() {
            let Some(frame) = pixels(&sample) else { continue };
            let frame = crate::camera::upright(frame, turned);
            let due = Duration::try_from_secs_f64(sample.presentation_time_stamp().seconds()).unwrap_or_default() + late;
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
}

/// Primo fotogramma di un video, per l'anteprima.
pub fn still(path: &Path) -> Option<ColorImage> {
    let slot = Slot::default();
    let stop = AtomicBool::new(false);
    // Appena arriva il primo fotogramma ci si ferma.
    let _ = autoreleasepool(|_| once_through(path, &slot, &stop, &|| stop.store(true, Ordering::Relaxed)));
    slot.lock().unwrap_or_else(|p| p.into_inner()).take()
}

/// Legge musica e registrazioni con i lettori del Mac: mono, 16 bit.
pub fn read_sound(path: &Path, rate: u32) -> Result<Vec<i16>> {
    let url = file_url(path)?;
    // SAFETY: oggetti usati solo da questo thread; i byte si copiano in un vettore già grande abbastanza.
    autoreleasepool(|_| unsafe {
        let asset = av::AVURLAsset::URLAssetWithURL_options(&url, None);
        #[allow(deprecated)]
        let tracks = asset.tracksWithMediaType(av::AVMediaTypeAudio.context(t!("audio non disponibile", "audio not available"))?);
        let track = tracks.firstObject().context(t!("il file non contiene audio", "the file has no audio"))?;
        let names = ["AVFormatIDKey", "AVSampleRateKey", "AVNumberOfChannelsKey", "AVLinearPCMBitDepthKey", "AVLinearPCMIsFloatKey", "AVLinearPCMIsBigEndianKey", "AVLinearPCMIsNonInterleaved"]
            .map(NSString::from_str);
        // "lpcm"
        let values = [0x6C70_636D, rate, 1, 16, 0, 0, 0].map(NSNumber::new_u32);
        let pairs: Vec<(&NSString, &AnyObject)> = names.iter().zip(&values).map(|(k, v)| (&**k, &***v as &AnyObject)).collect();
        let output = av::AVAssetReaderTrackOutput::assetReaderTrackOutputWithTrack_outputSettings(&track, Some(&settings(&pairs)));
        let reader = av::AVAssetReader::assetReaderWithAsset_error(&asset).map_err(|e| anyhow::anyhow!("{}", e.localizedDescription()))?;
        reader.addOutput(&output);
        if !reader.startReading() {
            bail!(t!("audio non leggibile", "couldn't read the audio"));
        }
        let mut samples = Vec::new();
        while let Some(sample) = output.copyNextSampleBuffer() {
            let Some(data) = sample.data_buffer() else { continue };
            let start = samples.len();
            samples.resize(start + data.data_length() / 2, 0i16);
            let part = &mut samples[start..];
            if let Some(to) = NonNull::new(part.as_mut_ptr().cast()).filter(|_| !part.is_empty())
                && data.copy_data_bytes(0, part.len() * 2, to) != 0
            {
                bail!(t!("audio non leggibile", "couldn't read the audio"));
            }
            if samples.len() > crate::audio::LONGEST {
                break;
            }
        }
        if samples.is_empty() {
            bail!(t!("l'audio è vuoto", "the audio is empty"));
        }
        Ok(samples)
    })
}

fn pixels(sample: &CMSampleBuffer) -> Option<ColorImage> {
    // SAFETY: il campione è vivo per tutta la chiamata.
    picture(&*unsafe { sample.image_buffer() }?)
}

pub fn picture(buffer: &cv::CVPixelBuffer) -> Option<ColorImage> {
    // SAFETY: la memoria del fotogramma si legge solo mentre è bloccata, dentro i suoi confini.
    unsafe {
        let lock = cv::CVPixelBufferLockFlags::ReadOnly;
        if cv::CVPixelBufferLockBaseAddress(buffer, lock) != 0 {
            return None;
        }
        let (w, h, stride) = (cv::CVPixelBufferGetWidth(buffer), cv::CVPixelBufferGetHeight(buffer), cv::CVPixelBufferGetBytesPerRow(buffer));
        let base = cv::CVPixelBufferGetBaseAddress(buffer) as *const u8;
        let image = (!base.is_null() && stride >= w * 4).then(|| {
            let mut rgba = Vec::with_capacity(w * h * 4);
            for y in 0..h {
                let row = std::slice::from_raw_parts(base.add(y * stride), w * 4);
                rgba.extend(row.as_chunks::<4>().0.iter().flat_map(|&[b, g, r, _]| [r, g, b, 255]));
            }
            ColorImage::from_rgba_premultiplied([w, h], &rgba)
        });
        cv::CVPixelBufferUnlockBaseAddress(buffer, lock);
        image
    }
}

pub fn to_m4a(source: &Path, target: &Path) -> Result<()> {
    let done = std::process::Command::new("/usr/bin/afconvert").args(["-f", "m4af", "-d", "aac"]).arg(source).arg(target).status()?;
    if !done.success() {
        bail!(t!("file non convertito", "file not converted"));
    }
    Ok(())
}

/// Trasforma una .gif nel video muto che WhatsApp si aspetta.
pub fn gif_to_mp4(source: &Path, target: &Path) -> Result<()> {
    let file = std::io::BufReader::new(std::fs::File::open(source)?);
    let mut decoder = image::codecs::gif::GifDecoder::new(file)?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(256 * 1024 * 1024);
    image::ImageDecoder::set_limits(&mut decoder, limits)?;
    let _ = std::fs::remove_file(target);
    autoreleasepool(|_| encode(decoder.into_frames(), target))
}

fn encode(mut frames: image::Frames<'_>, target: &Path) -> Result<()> {
    let mut next = Some(frames.next().context(t!("GIF vuota", "empty GIF"))??);
    let first = next.as_ref().map(|f| f.buffer().dimensions()).unwrap_or_default();
    // Il formato video vuole lati pari.
    let (width, height) = (first.0.max(2) / 2 * 2, first.1.max(2) / 2 * 2);
    let url = file_url(target)?;
    // SAFETY: come sopra, tutto resta su questo thread; i fotogrammi si scrivono dentro i confini del buffer.
    unsafe {
        let missing = t!("questo Mac non può creare il video", "this Mac can't create the video");
        let writer = av::AVAssetWriter::assetWriterWithURL_fileType_error(&url, av::AVFileTypeMPEG4.context(missing)?)
            .map_err(|e| anyhow::anyhow!("{}", e.localizedDescription()))?;
        let (w, h) = (NSNumber::new_u32(width), NSNumber::new_u32(height));
        let options = settings(&[
            (av::AVVideoCodecKey.context(missing)?, av::AVVideoCodecTypeH264.context(missing)?),
            (av::AVVideoWidthKey.context(missing)?, &w),
            (av::AVVideoHeightKey.context(missing)?, &h),
        ]);
        let input = av::AVAssetWriterInput::assetWriterInputWithMediaType_outputSettings(av::AVMediaTypeVideo.context(missing)?, Some(&options));
        let adaptor = av::AVAssetWriterInputPixelBufferAdaptor::assetWriterInputPixelBufferAdaptorWithAssetWriterInput_sourcePixelBufferAttributes(&input, None);
        writer.addInput(&input);
        if !writer.startWriting() {
            bail!(missing);
        }
        writer.startSessionAtSourceTime(CMTime::new(0, 1000));
        let mut at = 0i64;
        let mut last = None;
        while let Some(frame) = next.take() {
            let (num, den) = frame.delay().numer_denom_ms();
            let buffer = fill(frame.buffer(), width, height)?;
            append(&writer, &input, &adaptor, &buffer, at)?;
            // Come i browser: i tempi troppo brevi valgono un decimo di secondo.
            let delay = i64::from(num / den.max(1));
            at += if delay < 20 { 100 } else { delay };
            last = Some(buffer);
            if at > 60_000 {
                break;
            }
            next = frames.next().transpose()?;
        }
        // L'ultimo fotogramma si ripete, altrimenti durerebbe un istante.
        if let Some(buffer) = last {
            append(&writer, &input, &adaptor, &buffer, at)?;
        }
        input.markAsFinished();
        #[allow(deprecated)]
        if !writer.finishWriting() {
            bail!(t!("GIF non convertita", "GIF not converted"));
        }
    }
    Ok(())
}

unsafe fn append(
    writer: &av::AVAssetWriter,
    input: &av::AVAssetWriterInput,
    adaptor: &av::AVAssetWriterInputPixelBufferAdaptor,
    buffer: &cv::CVPixelBuffer,
    at: i64,
) -> Result<()> {
    unsafe {
        for _ in 0..2000 {
            if input.isReadyForMoreMediaData() {
                if adaptor.appendPixelBuffer_withPresentationTime(buffer, CMTime::new(at, 1000)) {
                    return Ok(());
                }
                break;
            }
            if writer.status() != av::AVAssetWriterStatus::Writing {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    bail!(t!("GIF non convertita", "GIF not converted"))
}

pub unsafe fn fill(image: &image::RgbaImage, width: u32, height: u32) -> Result<objc2_core_foundation::CFRetained<cv::CVPixelBuffer>> {
    unsafe {
        let mut raw = std::ptr::null_mut();
        let code = cv::CVPixelBufferCreate(None, width as usize, height as usize, BGRA, None, NonNull::from(&mut raw));
        let buffer = NonNull::new(raw).filter(|_| code == 0).context(t!("memoria video non disponibile", "video memory not available"))?;
        let buffer = objc2_core_foundation::CFRetained::from_raw(buffer);
        let lock = cv::CVPixelBufferLockFlags(0);
        if cv::CVPixelBufferLockBaseAddress(&buffer, lock) != 0 {
            bail!(t!("memoria video non disponibile", "video memory not available"));
        }
        let (base, stride) = (cv::CVPixelBufferGetBaseAddress(&buffer) as *mut u8, cv::CVPixelBufferGetBytesPerRow(&buffer));
        for y in 0..height {
            let row = std::slice::from_raw_parts_mut(base.add(y as usize * stride), width as usize * 4);
            for (x, out) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let [r, g, b, a] = image.get_pixel(x as u32, y).0;
                // Le parti trasparenti diventano bianche.
                let over = |c: u8| ((c as u32 * a as u32 + 255 * (255 - a as u32)) / 255) as u8;
                *out = [over(b), over(g), over(r), 255];
            }
        }
        cv::CVPixelBufferUnlockBaseAddress(&buffer, lock);
        Ok(buffer)
    }
}

/// GIF finta per la dimostrazione: un sole che sale.
pub fn demo_gif(gif: &Path, mp4: &Path) -> Result<()> {
    let mut encoder = image::codecs::gif::GifEncoder::new(std::fs::File::create(gif)?);
    for step in 0..12 {
        let frame = image::RgbaImage::from_fn(320, 220, |x, y| {
            let (dx, dy) = (x as f32 - 160.0, y as f32 - (190.0 - step as f32 * 9.0));
            let sun = dx * dx + dy * dy < 1600.0;
            image::Rgba(if y > 170 { [28, 74, 92, 255] } else if sun { [250, 196, 72, 255] } else { [236, 120, 88, 255] })
        });
        encoder.encode_frame(image::Frame::from_parts(frame, 0, 0, image::Delay::from_numer_denom_ms(90, 1)))?;
    }
    drop(encoder);
    gif_to_mp4(gif, mp4)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn un_file_mancante_da_un_errore_e_non_ferma_niente() {
        assert!(read_sound(Path::new(""), 48_000).is_err());
        assert!(still(Path::new("")).is_none() && still(Path::new("/non/esiste.mp4")).is_none());
    }

    #[test]
    fn una_gif_diventa_un_video_e_si_rivede() {
        let base = std::env::temp_dir().join(format!("piuma-gif-{}", std::process::id()));
        let (gif, mp4) = (base.with_extension("gif"), base.with_extension("mp4"));
        {
            let mut encoder = image::codecs::gif::GifEncoder::new(std::fs::File::create(&gif).unwrap());
            for color in [[220, 20, 20, 255], [20, 20, 220, 255], [20, 200, 20, 255]] {
                let frame = image::RgbaImage::from_pixel(65, 49, image::Rgba(color));
                encoder.encode_frame(image::Frame::from_parts(frame, 0, 0, image::Delay::from_numer_denom_ms(50, 1))).unwrap();
            }
        }
        gif_to_mp4(&gif, &mp4).unwrap();
        let (sender, frames) = std::sync::mpsc::channel();
        let slot = Slot::default();
        let taken = slot.clone();
        let more = once_through(&mp4, &slot, &AtomicBool::new(false), &move || {
            let _ = sender.send(taken.lock().unwrap().take().unwrap());
        });
        assert!(more.unwrap());
        let frames: Vec<ColorImage> = frames.iter().collect();
        assert_eq!(frames.len(), 4);
        assert_eq!(frames[0].resolution(), [64, 48]);
        let [r, _, b, _] = frames[0].pixels()[100].to_array();
        assert!(r > 150 && b < 100, "il primo fotogramma è rosso");
        assert_eq!(still(&mp4).unwrap().resolution(), [64, 48]);
        let _ = (std::fs::remove_file(gif), std::fs::remove_file(mp4));
    }
}
