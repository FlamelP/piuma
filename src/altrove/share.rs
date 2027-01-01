//! Lo schermo in chiamata su Windows e Linux. Che cosa mostrare si sceglie nella finestra del sistema.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use image::RgbImage;

use crate::h264::{Encoder, RATE};

/// Uno schermo fermo non manda niente: l'ultima immagine si ripete, per chi è appena entrato o ne ha persa una.
const STILL: Duration = Duration::from_secs(1);

/// Dove il sistema lascia le immagini, e come si capisce che si è smesso.
#[derive(Clone)]
struct Feed {
    last: Arc<Mutex<Option<RgbImage>>>,
    stop: Arc<AtomicBool>,
    /// Quando è arrivata l'ultima: il sistema ne dà molte più di quante ne servano.
    at: Arc<Mutex<Option<Instant>>>,
    ended: Arc<dyn Fn() + Send + Sync>,
}

impl Feed {
    fn over(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    /// Le immagini in più si saltano prima ancora di copiarle.
    fn due(&self) -> bool {
        let mut at = self.at.lock().unwrap_or_else(|p| p.into_inner());
        let due = at.is_none_or(|at| at.elapsed() >= Duration::from_millis(900 / u64::from(RATE)));
        if due {
            *at = Some(Instant::now());
        }
        due
    }

    /// Un'immagine grezza, con quattro byte per punto e forse qualcosa in più alla fine di ogni riga.
    fn show(&self, (width, height): (u32, u32), stride: usize, data: &[u8], red_first: bool) {
        let Some(image) = rgb(width, height, stride, data, red_first) else { return };
        *self.last.lock().unwrap_or_else(|p| p.into_inner()) = Some(fit(image));
    }
}

fn rgb(width: u32, height: u32, stride: usize, data: &[u8], red_first: bool) -> Option<RgbImage> {
    let wide = width as usize * 4;
    let mut out = Vec::with_capacity(width as usize * height as usize * 3);
    for row in 0..height as usize {
        let line = data.get(row * stride..row * stride + wide)?;
        line.chunks_exact(4).for_each(|p| out.extend(if red_first { [p[0], p[1], p[2]] } else { [p[2], p[1], p[0]] }));
    }
    RgbImage::from_raw(width, height, out)
}

/// Al massimo 1920 per 1080, anche in verticale, con lati pari.
fn fit(image: RgbImage) -> RgbImage {
    let (w, h) = (f64::from(image.width()), f64::from(image.height()));
    let scale = (1920.0 / w.max(h)).min(1080.0 / w.min(h)).min(1.0);
    let side = |n: f64| ((n * scale) as u32 & !1).max(2);
    let size = (side(w), side(h));
    if size == image.dimensions() {
        image
    } else if scale < 1.0 {
        image::imageops::thumbnail(&image, size.0, size.1)
    } else {
        image::imageops::crop_imm(&image, 0, 0, size.0.min(image.width()), size.1.min(image.height())).to_image()
    }
}

/// Lo schermo condiviso. Smette quando questo valore sparisce.
pub struct Share {
    key: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
}

impl Share {
    /// Niente, se chi sceglie ci ripensa. `ended` si chiama se la condivisione si ferma dal sistema.
    pub async fn open(frames: async_channel::Sender<Vec<u8>>, ended: impl Fn() + Send + Sync + 'static) -> Result<Option<Self>> {
        let feed = Feed { last: Arc::default(), stop: Arc::default(), at: Arc::default(), ended: Arc::new(ended) };
        let share = Self { key: Arc::new(AtomicBool::new(true)), stop: feed.stop.clone() };
        if !system::start(feed.clone()).await.map_err(|e| anyhow!(tf!("Lo schermo non si può condividere: {e:#}", "The screen can't be shared: {e:#}")))? {
            return Ok(None);
        }
        let key = share.key.clone();
        std::thread::spawn(move || {
            if let Err(e) = send(&feed, &key, &frames) {
                eprintln!("schermo: {e:#}");
                (feed.ended)();
            }
        });
        Ok(Some(share))
    }

    /// La prossima immagine sarà completa.
    pub fn refresh(&self) {
        self.key.store(true, Ordering::Relaxed);
    }
}

impl Drop for Share {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// Comprime l'ultima immagine al ritmo della chiamata, finché non si smette.
fn send(feed: &Feed, key: &AtomicBool, frames: &async_channel::Sender<Vec<u8>>) -> Result<()> {
    let (mut shown, mut at): (Option<RgbImage>, Instant) = (None, Instant::now());
    let mut encoder: Option<Encoder> = None;
    while !feed.over() {
        let new = feed.last.lock().unwrap_or_else(|p| p.into_inner()).take();
        let fresh = new.is_some();
        shown = new.or(shown);
        if let Some(image) = shown.as_ref().filter(|_| fresh || key.load(Ordering::Relaxed) || at.elapsed() > STILL) {
            at = Instant::now();
            // Una finestra ridimensionata cambia misura, e il video riparte.
            let mut whole = key.swap(false, Ordering::Relaxed);
            if !encoder.as_ref().is_some_and(|e| e.fits(image)) {
                encoder = Some(Encoder::for_screen(image.width(), image.height())?);
                whole = true;
            }
            if let Some(encoder) = &mut encoder {
                let unit = encoder.encode(image, whole)?;
                // Saltata un'immagine, le successive non si capirebbero: si riparte da una completa.
                if unit.is_empty() && whole || !unit.is_empty() && frames.try_send(unit).is_err() {
                    key.store(true, Ordering::Relaxed);
                }
            }
        }
        std::thread::sleep(Duration::from_millis(1000 / u64::from(RATE)));
    }
    Ok(())
}

#[cfg(windows)]
mod system {
    use windows_capture::capture::{Context, GraphicsCaptureApiHandler};
    use windows_capture::frame::Frame;
    use windows_capture::graphics_capture_api::InternalCaptureControl;
    use windows_capture::graphics_capture_picker::{Error, GraphicsCapturePicker};
    use windows_capture::settings::{ColorFormat, CursorCaptureSettings, DirtyRegionSettings, DrawBorderSettings, MinimumUpdateIntervalSettings, SecondaryWindowSettings, Settings};

    use super::*;

    struct Watcher(Feed);

    impl GraphicsCaptureApiHandler for Watcher {
        type Flags = Feed;
        type Error = anyhow::Error;

        fn new(context: Context<Feed>) -> Result<Self> {
            Ok(Self(context.flags))
        }

        fn on_frame_arrived(&mut self, frame: &mut Frame, control: InternalCaptureControl) -> Result<()> {
            if self.0.over() {
                control.stop();
            } else if self.0.due() {
                let size = (frame.width(), frame.height());
                let mut buffer = frame.buffer()?;
                let stride = buffer.row_pitch() as usize;
                self.0.show(size, stride, buffer.as_raw_buffer(), false);
            }
            Ok(())
        }

        /// La finestra mostrata si è chiusa.
        fn on_closed(&mut self) -> Result<()> {
            (self.0.ended)();
            Ok(())
        }
    }

    /// La finestra di scelta e la cattura restano sullo stesso thread.
    pub async fn start(feed: Feed) -> Result<bool> {
        let (started, ready) = async_channel::bounded(1);
        std::thread::spawn(move || {
            let item = match GraphicsCapturePicker::pick_item() {
                Ok(Some(item)) => item,
                Ok(None) | Err(Error::Canceled) => return drop(started.send_blocking(Ok(false))),
                Err(e) => return drop(started.send_blocking(Err(anyhow!("{e}")))),
            };
            let settings = Settings::new(
                item,
                CursorCaptureSettings::Default,
                DrawBorderSettings::Default,
                SecondaryWindowSettings::Default,
                MinimumUpdateIntervalSettings::Default,
                DirtyRegionSettings::Default,
                ColorFormat::Bgra8,
                feed.clone(),
            );
            let control = match Watcher::start_free_threaded(settings) {
                Ok(control) => control,
                Err(e) => return drop(started.send_blocking(Err(anyhow!("{e}")))),
            };
            let _ = started.send_blocking(Ok(true));
            // Uno schermo fermo non manda immagini: a spegnere ci si pensa da qui.
            while !feed.over() && !control.is_finished() {
                std::thread::sleep(Duration::from_millis(200));
            }
            if let Err(e) = control.stop() {
                eprintln!("schermo: {e}");
            }
            if !feed.over() {
                (feed.ended)();
            }
        });
        ready.recv().await?
    }
}

#[cfg(target_os = "linux")]
mod system {
    use ashpd::desktop::PersistMode;
    use ashpd::desktop::ResponseError;
    use ashpd::desktop::screencast::{CursorMode, Screencast, SelectSourcesOptions, SourceType};

    use super::*;

    /// Chiede al sistema che cosa mostrare: la finestra di scelta è quella di GNOME, KDE e degli altri.
    pub async fn start(feed: Feed) -> Result<bool> {
        let proxy = Screencast::new().await?;
        let session = proxy.create_session(Default::default()).await?;
        let sources = SelectSourcesOptions::default().set_cursor_mode(CursorMode::EMBEDDED).set_sources(SourceType::MONITOR | SourceType::WINDOW).set_multiple(false).set_persist_mode(PersistMode::DoNot);
        proxy.select_sources(&session, sources).await?;
        let chosen = match proxy.start(&session, None, Default::default()).await?.response() {
            Ok(chosen) => chosen,
            Err(ashpd::Error::Response(ResponseError::Cancelled)) => return Ok(false),
            Err(e) => return Err(e.into()),
        };
        let Some(node) = chosen.streams().first().map(|s| s.pipe_wire_node_id()) else { return Ok(false) };
        let fd = proxy.open_pipe_wire_remote(&session, Default::default()).await?;
        let watched = feed.clone();
        std::thread::spawn(move || {
            let (seen, over) = (watched.clone(), watched.clone());
            let show = Box::new(move |size, stride, data: &[u8], red_first| {
                if seen.due() {
                    seen.show(size, stride, data, red_first);
                }
            });
            if let Err(e) = crate::pipewire::watch(node, fd, RATE, show, move || over.over()) {
                eprintln!("schermo: {e:#}");
            }
            if !watched.over() {
                (watched.ended)();
            }
        });
        // La sessione del sistema vale finché resta aperta: si chiude quando si smette.
        tokio::spawn(async move {
            while !feed.over() {
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
            let _ = session.close().await;
        });
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lo_schermo_sta_nella_misura() {
        let size = |w, h| fit(RgbImage::new(w, h)).dimensions();
        assert_eq!(size(3840, 2160), (1920, 1080));
        assert_eq!(size(1080, 1920), (1080, 1920));
        assert_eq!(size(801, 601), (800, 600));
        // Le righe possono finire con byte in più, e il rosso può stare primo o terzo.
        let data = [1, 2, 3, 0, 9, 9, 4, 5, 6, 0, 9, 9];
        assert_eq!(rgb(1, 2, 6, &data, true).unwrap().into_raw(), [1, 2, 3, 4, 5, 6]);
        assert_eq!(rgb(1, 2, 6, &data, false).unwrap().into_raw(), [3, 2, 1, 6, 5, 4]);
        assert!(rgb(1, 3, 6, &data, true).is_none());
    }

    /// Uno schermo fermo si ripete da solo, e a chi lo chiede arriva completo.
    #[test]
    fn lo_schermo_fermo_si_ripete() {
        let feed = Feed { last: Arc::new(Mutex::new(Some(RgbImage::new(640, 360)))), stop: Arc::default(), at: Arc::default(), ended: Arc::new(|| {}) };
        let (frames, received) = async_channel::bounded(8);
        let (key, sent) = (Arc::new(AtomicBool::new(true)), feed.clone());
        let wish = key.clone();
        let thread = std::thread::spawn(move || send(&sent, &wish, &frames));
        let whole = |unit: Vec<u8>| unit.windows(4).any(|w| w[..3] == [0, 0, 1] && w[3] & 31 == 7);
        assert!(whole(received.recv_blocking().unwrap()));
        key.store(true, Ordering::Relaxed);
        let start = Instant::now();
        assert!((0..3).any(|_| whole(received.recv_blocking().unwrap())) && start.elapsed() < STILL * 3);
        feed.stop.store(true, Ordering::Relaxed);
        thread.join().unwrap().unwrap();
    }
}
