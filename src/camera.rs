//! Il video delle chiamate: la fotocamera diventa H.264 e l'H.264 degli altri diventa immagini.
//! Fanno tutto i componenti del Mac, che usano il chip e non il processore.

use std::ffi::c_void;
use std::ptr::{NonNull, null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, anyhow, bail};
use dispatch2::DispatchQueue;
use eframe::egui::ColorImage;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{AnyThread, DefinedClass, define_class, msg_send};
use objc2_av_foundation::{self as av, AVCaptureVideoDataOutputSampleBufferDelegate};
use objc2_core_foundation::{CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType};
use objc2_core_media as cm;
use objc2_core_video as cv;
use objc2_foundation::{NSNumber, NSString};
use objc2_video_toolbox as vt;

use crate::devices::{self, Device, Kind};
use crate::video::{BGRA, picture, settings};

const H264: u32 = 0x6176_6331;
/// Il ritmo che la libreria si aspetta da chi non ne dichiara un altro.
pub const RATE: i32 = 15;
/// Quanto può occupare al secondo il video della fotocamera.
const BITS: i32 = 700_000;
const START: [u8; 4] = [0, 0, 0, 1];

type Show = Box<dyn Fn(ColorImage) + Send + Sync>;

/// Dove escono i fotogrammi compressi.
struct Exit {
    frames: async_channel::Sender<Vec<u8>>,
    key: Arc<AtomicBool>,
}

pub struct Encoder {
    session: CFRetained<vt::VTCompressionSession>,
    exit: Box<Exit>,
    count: i64,
}

// SAFETY: la sessione si può usare da qualunque thread, uno alla volta: qui la protegge un Mutex.
unsafe impl Send for Encoder {}

impl Encoder {
    pub fn new(width: i32, height: i32, bits: i32, frames: async_channel::Sender<Vec<u8>>, key: Arc<AtomicBool>) -> Result<Self> {
        let exit = Box::new(Exit { frames, key });
        // SAFETY: `exit` sta fermo in memoria e vive più della sessione, che si chiude in `drop`.
        unsafe {
            let mut raw = null_mut();
            let refcon = (&raw const *exit).cast_mut().cast();
            let code = vt::VTCompressionSession::create(None, width, height, H264, None, None, None, Some(compressed), refcon, NonNull::from(&mut raw));
            let session = CFRetained::from_raw(NonNull::new(raw).filter(|_| code == 0).with_context(|| tf!("compressione video non disponibile ({code})", "video compression not available ({code})"))?);
            let number = |n: i32| CFNumber::new_i32(n);
            let options: [(&CFString, &CFType); 6] = [
                (vt::kVTCompressionPropertyKey_RealTime, CFBoolean::new(true)),
                (vt::kVTCompressionPropertyKey_ProfileLevel, vt::kVTProfileLevel_H264_ConstrainedBaseline_AutoLevel),
                (vt::kVTCompressionPropertyKey_AllowFrameReordering, CFBoolean::new(false)),
                (vt::kVTCompressionPropertyKey_AverageBitRate, &number(bits)),
                (vt::kVTCompressionPropertyKey_MaxKeyFrameInterval, &number(RATE * 4)),
                (vt::kVTCompressionPropertyKey_ExpectedFrameRate, &number(RATE)),
            ];
            for (name, value) in options {
                // Le indicazioni non accettate restano ai valori del Mac, tranne il formato.
                let code = vt::VTSessionSetProperty(&session, name, Some(value));
                if code != 0 && std::ptr::eq(name, vt::kVTCompressionPropertyKey_ProfileLevel) {
                    bail!(tf!("formato video non accettato ({code})", "video format not accepted ({code})"));
                }
            }
            Ok(Self { session, exit, count: 0 })
        }
    }

    pub fn encode(&mut self, image: &cv::CVPixelBuffer) {
        let key = self.exit.key.swap(false, Ordering::Relaxed);
        // SAFETY: l'immagine è viva per tutta la chiamata; la sessione la trattiene se le serve dopo.
        unsafe {
            let options = key.then(|| CFDictionary::<CFString, CFBoolean>::from_slices(&[vt::kVTEncodeFrameOptionKey_ForceKeyFrame], &[CFBoolean::new(true)]));
            let options = options.as_ref().map(|o| o.as_opaque());
            let (at, long) = (cm::CMTime::new(self.count, RATE), cm::CMTime::new(1, RATE));
            if self.session.encode_frame(image, at, long, options, null_mut(), null_mut()) != 0 {
                self.exit.key.store(true, Ordering::Relaxed);
            }
        }
        self.count += 1;
    }

    #[cfg(test)]
    fn finish(&self) {
        // SAFETY: aspetta soltanto i fotogrammi già consegnati.
        unsafe { self.session.complete_frames(cm::CMTime::new(self.count, RATE)) };
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // SAFETY: dopo questa chiamata `compressed` non viene più usata, e `exit` si può liberare.
        unsafe { self.session.invalidate() };
    }
}

unsafe extern "C-unwind" fn compressed(refcon: *mut c_void, _: *mut c_void, code: i32, _: vt::VTEncodeInfoFlags, sample: *mut cm::CMSampleBuffer) {
    // SAFETY: `refcon` è l'`Exit` della sessione ancora aperta; `sample` vale per la durata della chiamata.
    unsafe {
        let exit = &*refcon.cast::<Exit>();
        let Some(unit) = sample.as_ref().filter(|_| code == 0).and_then(|s| annex_b(s)) else { return };
        // Saltato un fotogramma, i successivi non si capirebbero: si riparte da uno completo.
        if exit.frames.try_send(unit).is_err() {
            exit.key.store(true, Ordering::Relaxed);
        }
    }
}

/// Dal formato del Mac (lunghezza e dati) a quello delle chiamate (codice di inizio e dati).
unsafe fn annex_b(sample: &cm::CMSampleBuffer) -> Option<Vec<u8>> {
    // SAFETY: si copiano i byte dentro i confini dichiarati dal buffer.
    unsafe {
        let block = sample.data_buffer()?;
        let mut data = vec![0u8; block.data_length()];
        if data.is_empty() || block.copy_data_bytes(0, data.len(), NonNull::new(data.as_mut_ptr().cast())?) != 0 {
            return None;
        }
        let mut parts = Vec::new();
        let mut rest = data.as_slice();
        while let Some((size, more)) = rest.split_first_chunk::<4>() {
            let size = u32::from_be_bytes(*size) as usize;
            if size == 0 || size > more.len() {
                return None;
            }
            parts.push(&more[..size]);
            rest = &more[size..];
        }
        let mut unit = Vec::with_capacity(data.len() + 64);
        if parts.iter().any(|p| p[0] & 31 == 5) {
            let format = sample.format_description()?;
            for index in 0..2 {
                let (mut at, mut size) = (null(), 0);
                if cm::CMVideoFormatDescriptionGetH264ParameterSetAtIndex(&format, index, &mut at, &mut size, null_mut(), null_mut()) != 0 || at.is_null() {
                    return None;
                }
                unit.extend(START);
                unit.extend(std::slice::from_raw_parts(at, size));
            }
        }
        for part in parts {
            unit.extend(START);
            unit.extend(part);
        }
        Some(unit)
    }
}

/// Le parti di un fotogramma, senza i codici di inizio.
fn nals(unit: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut at = 0;
    while at + 3 <= unit.len() {
        if unit[at..at + 3] == [0, 0, 1] {
            starts.push(at);
            at += 3;
        } else {
            at += 1;
        }
    }
    let ends = starts.iter().skip(1).copied().chain([unit.len()]);
    let trim = |mut part: &'_ [u8]| -> usize {
        while let [head @ .., 0] = part {
            part = head;
        }
        part.len()
    };
    starts
        .iter()
        .zip(ends)
        .map(|(start, end)| {
            let part = &unit[start + 3..end];
            &part[..trim(part)]
        })
        .filter(|part| !part.is_empty())
        .collect()
}

type Slot = Mutex<Option<ColorImage>>;

struct Open {
    session: CFRetained<vt::VTDecompressionSession>,
    format: CFRetained<cm::CMFormatDescription>,
}

impl Drop for Open {
    fn drop(&mut self) {
        // SAFETY: dopo questa chiamata `decompressed` non viene più usata.
        unsafe { self.session.invalidate() };
    }
}

/// Gli oggetti temporanei di macOS si liberano subito, non alla fine della chiamata.
pub fn pool<T>(work: impl FnOnce() -> T) -> T {
    objc2::rc::autoreleasepool(|_| work())
}

/// Legge il video di una persona.
pub struct Decoder {
    // Prima di `slot`: la sessione si chiude quando il posto dove scrive esiste ancora.
    open: Option<Open>,
    slot: Box<Slot>,
    sets: (Vec<u8>, Vec<u8>),
}

impl Decoder {
    pub fn new() -> Self {
        Self { open: None, slot: Box::default(), sets: Default::default() }
    }

    /// Un errore vuol dire che serve un fotogramma completo per ripartire.
    pub fn decode(&mut self, unit: &[u8]) -> Result<Option<ColorImage>> {
        let mut data = Vec::with_capacity(unit.len() + 16);
        let mut sets = self.sets.clone();
        for nal in nals(unit) {
            match nal[0] & 31 {
                7 => sets.0 = nal.to_vec(),
                8 => sets.1 = nal.to_vec(),
                1 | 5 | 6 => {
                    data.extend((nal.len() as u32).to_be_bytes());
                    data.extend(nal);
                }
                _ => {}
            }
        }
        if sets != self.sets && !sets.0.is_empty() && !sets.1.is_empty() {
            self.open = None;
            self.open = Some(self.start(&sets)?);
            self.sets = sets;
        }
        if data.is_empty() {
            return Ok(None);
        }
        let open = self.open.as_ref().context(t!("manca l'inizio del video", "the start of the video is missing"))?;
        // SAFETY: i dati si copiano nel buffer del Mac; senza opzioni la decodifica finisce prima di tornare.
        unsafe {
            let mut raw = null_mut();
            let now = 1; // kCMBlockBufferAssureMemoryNowFlag
            let code = cm::CMBlockBuffer::create_with_memory_block(None, null_mut(), data.len(), None, null(), 0, data.len(), now, NonNull::from(&mut raw));
            let block = CFRetained::from_raw(NonNull::new(raw).filter(|_| code == 0).context(t!("memoria video non disponibile", "video memory not available"))?);
            if cm::CMBlockBuffer::replace_data_bytes(NonNull::from(&data[0]).cast(), &block, 0, data.len()) != 0 {
                bail!(t!("memoria video non disponibile", "video memory not available"));
            }
            let (mut raw, size) = (null_mut(), data.len());
            let code = cm::CMSampleBuffer::create_ready(None, Some(&block), Some(&open.format), 1, 0, null(), 1, &size, NonNull::from(&mut raw));
            let sample = CFRetained::from_raw(NonNull::new(raw).filter(|_| code == 0).context(t!("fotogramma non valido", "invalid frame"))?);
            let code = open.session.decode_frame(&sample, vt::VTDecodeFrameFlags(0), null_mut(), null_mut());
            if code != 0 {
                // Dopo un errore serio la sessione non si riprende: si rifà al prossimo inizio.
                (self.open, self.sets) = (None, Default::default());
                bail!(tf!("fotogramma non leggibile ({code})", "couldn't read the frame ({code})"));
            }
        }
        Ok(self.slot.lock().unwrap_or_else(|p| p.into_inner()).take())
    }

    fn start(&self, sets: &(Vec<u8>, Vec<u8>)) -> Result<Open> {
        // SAFETY: gli array vivono fino alla fine della chiamata; `slot` vive più della sessione.
        unsafe {
            let mut parts = [NonNull::from(&sets.0[0]), NonNull::from(&sets.1[0])];
            let mut sizes = [sets.0.len(), sets.1.len()];
            let mut raw = null();
            let code = cm::CMVideoFormatDescriptionCreateFromH264ParameterSets(None, 2, NonNull::from(&mut parts[0]), NonNull::from(&mut sizes[0]), 4, NonNull::from(&mut raw));
            let format = CFRetained::from_raw(NonNull::new(raw.cast_mut()).filter(|_| code == 0).with_context(|| tf!("video non riconosciuto ({code})", "video not recognised ({code})"))?);
            let wanted = CFDictionary::<CFString, CFNumber>::from_slices(&[cv::kCVPixelBufferPixelFormatTypeKey], &[&CFNumber::new_i32(BGRA as i32)]);
            let exit = vt::VTDecompressionOutputCallbackRecord {
                decompressionOutputCallback: Some(decompressed),
                decompressionOutputRefCon: (&raw const *self.slot).cast_mut().cast(),
            };
            let mut raw = null_mut();
            let code = vt::VTDecompressionSession::create(None, &format, None, Some(wanted.as_opaque()), &exit, NonNull::from(&mut raw));
            let session = CFRetained::from_raw(NonNull::new(raw).filter(|_| code == 0).with_context(|| tf!("video non leggibile ({code})", "couldn't read the video ({code})"))?);
            Ok(Open { session, format })
        }
    }
}

unsafe extern "C-unwind" fn decompressed(refcon: *mut c_void, _: *mut c_void, code: i32, _: vt::VTDecodeInfoFlags, image: *mut cv::CVImageBuffer, _: cm::CMTime, _: cm::CMTime) {
    // SAFETY: `refcon` è lo `Slot` del Decoder ancora vivo; `image` vale per la durata della chiamata.
    unsafe {
        if let Some(image) = image.as_ref().filter(|_| code == 0) {
            *(*refcon.cast::<Slot>()).lock().unwrap_or_else(|p| p.into_inner()) = picture(image);
        }
    }
}

pub use crate::frame::upright;

struct Eye {
    encoder: Mutex<Option<Encoder>>,
    frames: async_channel::Sender<Vec<u8>>,
    key: Arc<AtomicBool>,
    show: Show,
    last: Mutex<f64>,
}

define_class!(
    // SAFETY: NSObject non pone vincoli a chi lo estende, e la classe non implementa Drop.
    #[unsafe(super(NSObject))]
    #[ivars = Eye]
    struct Watcher;

    unsafe impl NSObjectProtocol for Watcher {}

    unsafe impl AVCaptureVideoDataOutputSampleBufferDelegate for Watcher {
        #[unsafe(method(captureOutput:didOutputSampleBuffer:fromConnection:))]
        unsafe fn seen(&self, _output: &av::AVCaptureOutput, sample: &cm::CMSampleBuffer, _connection: &av::AVCaptureConnection) {
            self.ivars().seen(sample);
        }
    }
);

impl Eye {
    fn seen(&self, sample: &cm::CMSampleBuffer) {
        // SAFETY: il campione vale per la durata della chiamata.
        let (now, image) = unsafe { (sample.presentation_time_stamp().seconds(), sample.image_buffer()) };
        let Some(image) = image else { return };
        {
            // La fotocamera ne fa trenta al secondo: ne bastano quindici.
            let mut last = self.last.lock().unwrap_or_else(|p| p.into_inner());
            if now - *last < 0.9 / f64::from(RATE) {
                return;
            }
            *last = now;
        }
        let mut encoder = self.encoder.lock().unwrap_or_else(|p| p.into_inner());
        if encoder.is_none() {
            let (width, height) = (cv::CVPixelBufferGetWidth(&image) as i32, cv::CVPixelBufferGetHeight(&image) as i32);
            match Encoder::new(width, height, BITS, self.frames.clone(), self.key.clone()) {
                Ok(new) => *encoder = Some(new),
                Err(e) => return eprintln!("video: {e:#}"),
            }
        }
        if let Some(encoder) = encoder.as_mut() {
            encoder.encode(&image);
        }
        drop(encoder);
        if let Some(image) = picture(&image) {
            (self.show)(image);
        }
    }
}

/// La sessione e chi la guarda, che nessun altro tiene in vita.
struct Session(Retained<av::AVCaptureSession>, #[expect(dead_code, reason = "va solo tenuto in vita")] Retained<Watcher>);
// SAFETY: avvio e arresto di AVCaptureSession sono ammessi da qualunque thread.
unsafe impl Send for Session {}

impl Session {
    fn stop(self) {
        // SAFETY: arresta soltanto la fotocamera aperta da noi.
        unsafe { self.0.stopRunning() };
    }
}

#[cfg(test)]
pub static PRETEND: AtomicBool = AtomicBool::new(false);

/// La fotocamera accesa. Si spegne quando questo valore sparisce.
pub struct Camera {
    session: Option<Session>,
    key: Arc<AtomicBool>,
    frames: async_channel::Sender<Vec<u8>>,
}

impl Camera {
    pub async fn open(frames: async_channel::Sender<Vec<u8>>, show: impl Fn(ColorImage) + Send + Sync + 'static) -> Result<Self> {
        #[cfg(test)]
        if PRETEND.load(Ordering::Relaxed) {
            return Ok(Self::pretend(frames));
        }
        crate::permission::ask(Kind::Camera).await?;
        // L'avvio può durare qualche decimo di secondo.
        tokio::task::spawn_blocking(move || autoreleasepool(|_| Self::start(frames, Box::new(show)))).await?
    }

    /// Nelle prove: un video inventato, metà rosso e metà blu, compresso come quello vero.
    #[cfg(test)]
    fn pretend(frames: async_channel::Sender<Vec<u8>>) -> Self {
        let key = Arc::new(AtomicBool::new(true));
        let (wish, out) = (key.clone(), frames.clone());
        std::thread::spawn(move || {
            let mut encoder = Encoder::new(320, 240, BITS, out, wish.clone()).unwrap();
            // Finisce quando la fotocamera si spegne.
            for step in 0u32.. {
                if Arc::strong_count(&wish) <= 2 {
                    return;
                }
                let image = image::RgbaImage::from_fn(320, 240, |x, _| image::Rgba(if x < 160 { [220, 30, 30, 255] } else { [20, 20, 120 + (step % 60) as u8, 255] }));
                // SAFETY: crea un'immagine nuova, copiata dalla nostra.
                encoder.encode(&unsafe { crate::video::fill(&image, 320, 240) }.unwrap());
                std::thread::sleep(std::time::Duration::from_millis(66));
            }
        });
        Self { session: None, key, frames }
    }

    fn start(frames: async_channel::Sender<Vec<u8>>, show: Show) -> Result<Self> {
        let key = Arc::new(AtomicBool::new(true));
        // SAFETY: oggetti creati e collegati qui; la sessione trattiene ingresso e uscita, l'uscita la coda.
        unsafe {
            let chosen = devices::chosen(Kind::Camera).and_then(|d| av::AVCaptureDevice::deviceWithUniqueID(&NSString::from_str(&d.id)));
            let device = match chosen {
                Some(device) => device,
                None => av::AVCaptureDevice::defaultDeviceWithMediaType(av::AVMediaTypeVideo.context(t!("video non disponibile", "video not available"))?).context(t!("Nessuna fotocamera trovata", "No camera found"))?,
            };
            let input = av::AVCaptureDeviceInput::deviceInputWithDevice_error(&device).map_err(|e| anyhow!(tf!("Fotocamera non disponibile: {}", "Camera not available: {}", e.localizedDescription())))?;
            let session = av::AVCaptureSession::new();
            session.setSessionPreset(av::AVCaptureSessionPreset640x480);
            let output = av::AVCaptureVideoDataOutput::new();
            let (name, format) = (NSString::from_str("PixelFormatType"), NSNumber::new_u32(BGRA));
            output.setVideoSettings(Some(&settings(&[(&name, &format)])));
            output.setAlwaysDiscardsLateVideoFrames(true);
            let eye = Eye { encoder: Mutex::new(None), frames: frames.clone(), key: key.clone(), show, last: Mutex::new(0.0) };
            let watcher = Watcher::alloc().set_ivars(eye);
            let watcher: Retained<Watcher> = msg_send![super(watcher), init];
            let queue = DispatchQueue::new("local.piuma.fotocamera", None);
            output.setSampleBufferDelegate_queue(Some(ProtocolObject::from_ref(&*watcher)), Some(&queue));
            if !session.canAddInput(&input) || !session.canAddOutput(&output) {
                bail!(t!("Fotocamera non disponibile", "Camera not available"));
            }
            session.addInput(&input);
            session.addOutput(&output);
            session.startRunning();
            Ok(Self { session: Some(Session(session, watcher)), key, frames })
        }
    }

    /// Il prossimo fotogramma sarà completo: serve a chi si è appena collegato o ne ha perso uno.
    pub fn refresh(&self) {
        self.key.store(true, Ordering::Relaxed);
    }

    /// Dove escono i suoi fotogrammi: chi la sostituisce continua da lì.
    pub fn frames(&self) -> async_channel::Sender<Vec<u8>> {
        self.frames.clone()
    }
}

impl Drop for Camera {
    fn drop(&mut self) {
        if let Some(session) = self.session.take() {
            std::thread::spawn(move || autoreleasepool(|_| session.stop()));
        }
    }
}

/// Le fotocamere collegate. Per elencarle non serve il permesso.
pub fn list() -> Vec<Device> {
    // SAFETY: legge soltanto; l'elenco è una copia.
    autoreleasepool(|_| unsafe {
        let Some(media) = av::AVMediaTypeVideo else { return Vec::new() };
        // La ricerca più nuova vuole i tipi uno per uno, e cambiano a ogni macOS.
        #[expect(deprecated)]
        let all = av::AVCaptureDevice::devicesWithMediaType(media);
        all.iter().map(|d| Device { id: d.uniqueID().to_string(), name: d.localizedName().to_string() }).collect()
    })
}

#[cfg(test)]
mod tests {
    use eframe::egui::Color32;

    use super::*;

    #[test]
    fn separa_le_parti_del_fotogramma() {
        assert_eq!(nals(&[0, 0, 0, 1, 0x67, 1, 2, 0, 0, 1, 0x68, 3, 0, 0, 0, 1, 0x65, 9]), [&[0x67, 1, 2][..], &[0x68, 3], &[0x65, 9]]);
        assert!(nals(&[1, 2, 3]).is_empty() && nals(&[]).is_empty());
    }

    #[test]
    fn raddrizza_i_telefoni_girati() {
        let [a, b, c, d, e, f] = [1, 2, 3, 4, 5, 6].map(Color32::from_gray);
        let image = ColorImage::new([3, 2], vec![a, b, c, d, e, f]);
        let right = upright(image.clone(), 3);
        assert_eq!((right.resolution(), right.pixels()), ([2, 3], &[d, a, e, b, f, c][..]));
        assert_eq!(upright(image.clone(), 2).pixels(), [f, e, d, c, b, a]);
        assert_eq!(upright(upright(image.clone(), 1), 3).pixels(), image.pixels());
    }

    /// Andata e ritorno: ciò che si comprime si deve rivedere, e senza inizio si chiede di ripartire.
    #[test]
    fn il_video_va_e_torna() {
        let (frames, received) = async_channel::bounded(32);
        let mut encoder = Encoder::new(320, 240, BITS, frames, Arc::new(AtomicBool::new(true))).unwrap();
        for step in 0..10u8 {
            let image = image::RgbaImage::from_fn(320, 240, |x, _| image::Rgba(if x < 160 { [220, 30, 30, 255] } else { [20, 20, 120 + step, 255] }));
            // SAFETY: crea un'immagine nuova, copiata dalla nostra.
            encoder.encode(&unsafe { crate::video::fill(&image, 320, 240) }.unwrap());
        }
        encoder.finish();
        let units: Vec<Vec<u8>> = std::iter::from_fn(|| received.try_recv().ok()).collect();
        assert_eq!(units.len(), 10);
        let kinds: Vec<u8> = nals(&units[0]).iter().map(|n| n[0] & 31).collect();
        assert!(kinds.starts_with(&[7, 8]) && kinds.contains(&5), "{kinds:?}");
        // 66 è il profilo Baseline, quello dei telefoni.
        assert_eq!(nals(&units[0])[0][1], 66);

        assert!(Decoder::new().decode(&units[1]).is_err(), "a metà video serve un fotogramma completo");
        let mut decoder = Decoder::new();
        let last = units.iter().map(|u| decoder.decode(u).unwrap().expect("un'immagine per fotogramma")).last().unwrap();
        assert_eq!(last.resolution(), [320, 240]);
        let (left, right) = (last.pixels()[120 * 320 + 40], last.pixels()[120 * 320 + 280]);
        assert!(left.r() > 180 && left.b() < 80 && right.b() > 90 && right.r() < 70, "{left:?} {right:?}");
    }
}
