//! La fotocamera su Windows e Linux: qui si apre e si guarda, il video lo comprime `h264`.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use eframe::egui::ColorImage;
use nokhwa::pixel_format::FormatDecoder;
use nokhwa::utils::{ApiBackend, CameraFormat, CameraIndex, FrameFormat, RequestedFormat, RequestedFormatType};

use crate::devices::{self, Device, Kind};
pub use crate::frame::upright;
pub use crate::h264::Decoder;
use crate::h264::{Encoder, Layout, RATE, fit, seen, shown};

pub fn pool<T>(work: impl FnOnce() -> T) -> T {
    work()
}

/// Dal più comodo al meno comodo.
const FORMATS: [(FrameFormat, Layout); 6] = [
    (FrameFormat::YUYV, Layout::Yuyv),
    (FrameFormat::NV12, Layout::Nv12),
    (FrameFormat::MJPEG, Layout::Jpeg),
    (FrameFormat::RAWRGB, Layout::Rgb),
    (FrameFormat::RAWBGR, Layout::Bgr),
    (FrameFormat::GRAY, Layout::Gray),
];

/// La fotocamera accesa. Si spegne quando questo valore sparisce.
pub struct Camera {
    stop: Arc<AtomicBool>,
    key: Arc<AtomicBool>,
    frames: async_channel::Sender<Vec<u8>>,
}

impl Camera {
    pub async fn open(frames: async_channel::Sender<Vec<u8>>, show: impl Fn(ColorImage) + Send + Sync + 'static) -> Result<Self> {
        crate::permission::ask(Kind::Camera).await?;
        let camera = Self { stop: Arc::default(), key: Arc::new(AtomicBool::new(true)), frames: frames.clone() };
        let (stop, key) = (camera.stop.clone(), camera.key.clone());
        let (started, ready) = async_channel::bounded(1);
        // La fotocamera resta sul thread che l'ha aperta: Windows lo richiede.
        std::thread::spawn(move || {
            let mut source = match start() {
                Ok(source) => source,
                Err(e) => return drop(started.send_blocking(Err(e))),
            };
            let _ = started.send_blocking(Ok(()));
            if let Err(e) = watch(&mut source, &stop, &key, &frames, &show) {
                eprintln!("fotocamera: {e:#}");
            }
            let _ = source.stop_stream();
        });
        ready.recv().await.context(t!("Fotocamera non disponibile", "Camera not available"))??;
        Ok(camera)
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
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// Windows dà a ogni fotocamera un codice. Linux solo un numero che cambia, e più voci per la stessa: lì conta il nome.
fn id(about: &nokhwa::utils::CameraInfo) -> String {
    if cfg!(windows) && !about.misc().is_empty() { about.misc() } else { about.human_name() }
}

pub fn list() -> Vec<Device> {
    let found = nokhwa::query(ApiBackend::Auto).unwrap_or_default();
    found.iter().map(|about| Device { id: id(about), name: about.human_name() }).collect()
}

/// Accende la fotocamera scelta, o la prima che risponde: su Linux alcune voci dell'elenco non danno immagini.
fn start() -> Result<nokhwa::Camera> {
    let missing = || anyhow!(t!("Nessuna fotocamera trovata", "No camera found"));
    let mut failed = None;
    let mut found = nokhwa::query(ApiBackend::Auto).map_err(|e| anyhow!(tf!("Fotocamera non disponibile: {e}", "Camera not available: {e}")))?;
    if let Some(chosen) = devices::chosen(Kind::Camera) {
        found.sort_by_key(|about| id(about) != chosen.id);
    }
    for about in found {
        match turn_on(about.index().clone()) {
            Ok(camera) => return Ok(camera),
            Err(e) => failed = failed.or(Some(e)),
        }
    }
    Err(failed.unwrap_or_else(missing))
}

/// Serve solo a dire a nokhwa quali formati accettiamo: la conversione la fa `h264::seen`.
#[derive(Clone, Default)]
struct Any;

impl FormatDecoder for Any {
    type Output = image::Rgb<u8>;
    const FORMATS: &'static [FrameFormat] =
        &[FrameFormat::YUYV, FrameFormat::NV12, FrameFormat::MJPEG, FrameFormat::RAWRGB, FrameFormat::RAWBGR, FrameFormat::GRAY];

    fn write_output(_: FrameFormat, _: nokhwa::utils::Resolution, _: &[u8]) -> Result<Vec<u8>, nokhwa::NokhwaError> {
        Err(nokhwa::NokhwaError::NotImplementedError("conversione".into()))
    }

    fn write_output_buffer(_: FrameFormat, _: nokhwa::utils::Resolution, _: &[u8], _: &mut [u8]) -> Result<(), nokhwa::NokhwaError> {
        Err(nokhwa::NokhwaError::NotImplementedError("conversione".into()))
    }
}

fn turn_on(index: CameraIndex) -> Result<nokhwa::Camera> {
    let refused = |e: nokhwa::NokhwaError| anyhow!(tf!("Fotocamera non disponibile: {e}", "Camera not available: {e}"));
    let mut camera = nokhwa::Camera::new(index, RequestedFormat::new::<Any>(RequestedFormatType::None)).map_err(refused)?;
    let formats = camera.compatible_camera_formats().unwrap_or_default();
    if let Some(best) = formats.into_iter().filter(|f| layout(f.format()).is_some()).min_by_key(worth) {
        camera.set_camera_format(best).map_err(refused)?;
    }
    camera.open_stream().map_err(refused)?;
    Ok(camera)
}

fn layout(format: FrameFormat) -> Option<Layout> {
    FORMATS.iter().find(|(f, _)| *f == format).map(|(_, l)| *l)
}

/// Più basso è meglio: prima vicino a 640 per 480, poi almeno quindici immagini al secondo, poi il formato più comodo.
fn worth(format: &CameraFormat) -> (u32, u32, usize) {
    let size = format.width().abs_diff(640) + format.height().abs_diff(480);
    let rate = if format.frame_rate() >= RATE { format.frame_rate().abs_diff(30) } else { 1000 };
    (size, rate, FORMATS.iter().position(|(f, _)| *f == format.format()).unwrap_or(FORMATS.len()))
}

fn watch(source: &mut nokhwa::Camera, stop: &AtomicBool, key: &AtomicBool, frames: &async_channel::Sender<Vec<u8>>, show: &impl Fn(ColorImage)) -> Result<()> {
    let (mut encoder, mut last, mut failures) = (None::<Encoder>, None::<Instant>, 0);
    while !stop.load(Ordering::Relaxed) {
        let format = source.camera_format();
        let kind = layout(format.format()).context(t!("La fotocamera usa un formato che Piuma non conosce", "The camera uses a format Piuma doesn't know"))?;
        let data = match source.frame_raw() {
            Ok(data) => data,
            Err(e) => {
                failures += 1;
                if failures > 30 {
                    return Err(anyhow!("{e}"));
                }
                std::thread::sleep(Duration::from_millis(50));
                continue;
            }
        };
        failures = 0;
        // Le fotocamere ne fanno trenta al secondo: ne bastano quindici.
        if last.is_some_and(|at| at.elapsed().as_secs_f32() < 0.9 / RATE as f32) {
            continue;
        }
        let Some(image) = seen(kind, format.width() as usize, format.height() as usize, &data).map(fit) else { continue };
        last = Some(Instant::now());
        if encoder.as_ref().is_none_or(|e| !e.fits(&image)) {
            encoder = Some(Encoder::new(image.width(), image.height())?);
            key.store(true, Ordering::Relaxed);
        }
        if let Some(encoder) = &mut encoder {
            let whole = key.swap(false, Ordering::Relaxed);
            let unit = encoder.encode(&image, whole)?;
            // Se la rete è piena il fotogramma si perde: il prossimo deve bastare a sé stesso.
            if !unit.is_empty() && frames.try_send(unit).is_err() {
                key.store(true, Ordering::Relaxed);
            }
        }
        show(shown(&image));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Da avviare solo dove c'è una fotocamera, anche finta: `cargo test fotocamera_vera -- --ignored`.
    #[ignore]
    #[tokio::test(flavor = "multi_thread")]
    async fn fotocamera_vera() {
        let (frames, received) = async_channel::bounded(64);
        let (seen, images) = async_channel::unbounded();
        let camera = Camera::open(frames, move |i| drop(seen.try_send(i))).await.unwrap();
        tokio::time::sleep(Duration::from_secs(3)).await;
        camera.refresh();
        drop(camera);
        let mut decoder = Decoder::new();
        let units: Vec<_> = std::iter::from_fn(|| received.try_recv().ok()).collect();
        let read = units.iter().filter_map(|u| decoder.decode(u).unwrap()).count();
        let shown: Vec<_> = std::iter::from_fn(|| images.try_recv().ok()).collect();
        println!("FOTOCAMERA {} viste, {} compresse, {read} rilette, {:?}", shown.len(), units.len(), shown.last().map(|i| i.resolution()));
        assert!(shown.len() > 15 && read > 10);
        let last = shown.last().unwrap();
        assert!(last.pixels().iter().any(|p| *p != last.pixels()[0]), "l'immagine non è vuota");
    }
}
