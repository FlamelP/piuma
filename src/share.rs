//! Lo schermo in chiamata, sul Mac. Che cosa mostrare si sceglie nella finestra di macOS: Piuma vede solo quello.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use dispatch2::DispatchQueue;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{AnyThread, DefinedClass, available, define_class, msg_send};
use objc2_core_foundation::CFRetained;
use objc2_core_media as cm;
use objc2_core_video as cv;
use objc2_foundation::NSError;
use objc2_screen_capture_kit as sc;
use objc2_screen_capture_kit::{SCContentSharingPickerObserver, SCStreamDelegate, SCStreamOutput};

use crate::camera::{Encoder, RATE};
use crate::video::BGRA;

/// Abbastanza perché il testo si legga, senza riempire la rete.
const BITS: i32 = 1_800_000;
/// Uno schermo fermo non manda niente: l'ultima immagine si ripete, per chi è appena entrato o ne ha persa una.
const STILL: Duration = Duration::from_secs(1);

type Ended = Box<dyn Fn() + Send + Sync>;

/// Quello che si è scelto di mostrare.
struct Choice(Retained<sc::SCContentFilter>);
// SAFETY: un filtro non cambia più dopo che la finestra di scelta lo ha creato.
unsafe impl Send for Choice {}

define_class!(
    // SAFETY: NSObject non pone vincoli a chi lo estende, e la classe non implementa Drop.
    #[unsafe(super(NSObject))]
    #[ivars = async_channel::Sender<Result<Option<Choice>>>]
    struct Chooser;

    unsafe impl NSObjectProtocol for Chooser {}

    unsafe impl SCContentSharingPickerObserver for Chooser {
        #[unsafe(method(contentSharingPicker:didCancelForStream:))]
        unsafe fn cancelled(&self, _picker: &sc::SCContentSharingPicker, _stream: Option<&sc::SCStream>) {
            let _ = self.ivars().try_send(Ok(None));
        }

        #[unsafe(method(contentSharingPicker:didUpdateWithFilter:forStream:))]
        unsafe fn chosen(&self, _picker: &sc::SCContentSharingPicker, filter: &sc::SCContentFilter, _stream: Option<&sc::SCStream>) {
            let _ = self.ivars().try_send(Ok(Some(Choice(objc2::Message::retain(filter)))));
        }

        #[unsafe(method(contentSharingPickerStartDidFailWithError:))]
        unsafe fn failed(&self, error: &NSError) {
            let _ = self.ivars().try_send(Err(trouble(error)));
        }
    }
);

fn trouble(error: &NSError) -> anyhow::Error {
    anyhow!(tf!("Lo schermo non si può condividere: {}", "The screen can't be shared: {}", error.localizedDescription()))
}

/// Chi aspetta la scelta, da portare sul thread principale.
struct Waiting(Retained<Chooser>);
// SAFETY: fuori dal thread principale si tiene soltanto in vita.
unsafe impl Send for Waiting {}

/// La finestra di scelta resta attiva finché si condivide: macOS lo vuole per mostrare che cosa si sta mostrando.
struct Picker(Waiting);

impl Picker {
    fn open(answer: async_channel::Sender<Result<Option<Choice>>>) -> Self {
        let chooser = Chooser::alloc().set_ivars(answer);
        // SAFETY: inizializzazione semplice di NSObject.
        let chooser: Retained<Chooser> = unsafe { msg_send![super(chooser), init] };
        let this = Self(Waiting(chooser));
        this.on_main(|picker, chooser| {
            // SAFETY: sul thread principale, con un osservatore che vive quanto `Picker`.
            unsafe {
                type Mode = sc::SCContentSharingPickerMode;
                let setup = sc::SCContentSharingPickerConfiguration::new();
                setup.setAllowedPickerModes(Mode::SingleDisplay | Mode::SingleWindow | Mode::SingleApplication);
                setup.setAllowsChangingSelectedContent(false);
                picker.setDefaultConfiguration(&setup);
                picker.addObserver(ProtocolObject::from_ref(chooser));
                picker.setActive(true);
                picker.present();
            }
        });
        this
    }

    fn on_main(&self, work: impl FnOnce(&sc::SCContentSharingPicker, &Chooser) + Send + 'static) {
        let waiting = Waiting(self.0.0.clone());
        DispatchQueue::main().exec_async(move || {
            let waiting = waiting;
            // SAFETY: è sempre lo stesso oggetto, e qui si è sul thread principale.
            let picker = unsafe { sc::SCContentSharingPicker::sharedPicker() };
            work(&picker, &waiting.0);
        });
    }
}

impl Drop for Picker {
    fn drop(&mut self) {
        self.on_main(|picker, chooser| {
            // SAFETY: togliere chi non c'è più non fa niente.
            unsafe {
                picker.removeObserver(ProtocolObject::from_ref(chooser));
                picker.setActive(false);
            }
        });
    }
}

/// Un'immagine dello schermo, non ancora compressa.
struct Shot(CFRetained<cv::CVImageBuffer>);
// SAFETY: l'immagine si legge soltanto, e il conteggio dei riferimenti vale tra thread.
unsafe impl Send for Shot {}

struct Eye {
    last: Arc<Mutex<Option<Shot>>>,
    ended: Ended,
}

define_class!(
    // SAFETY: come sopra.
    #[unsafe(super(NSObject))]
    #[ivars = Eye]
    struct Watcher;

    unsafe impl NSObjectProtocol for Watcher {}

    unsafe impl SCStreamOutput for Watcher {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        unsafe fn seen(&self, _stream: &sc::SCStream, sample: &cm::CMSampleBuffer, _kind: sc::SCStreamOutputType) {
            // SAFETY: il campione vale per la durata della chiamata; l'immagine si trattiene.
            if let Some(image) = unsafe { sample.image_buffer() } {
                *self.ivars().last.lock().unwrap_or_else(|p| p.into_inner()) = Some(Shot(image));
            }
        }
    }

    unsafe impl SCStreamDelegate for Watcher {
        #[unsafe(method(stream:didStopWithError:))]
        unsafe fn stopped(&self, _stream: &sc::SCStream, _error: &NSError) {
            (self.ivars().ended)();
        }
    }
);

struct Session(Retained<sc::SCStream>, #[expect(dead_code, reason = "va solo tenuto in vita")] Retained<Watcher>, #[expect(dead_code, reason = "si chiude con la condivisione")] Picker);
// SAFETY: avvio e arresto di SCStream sono ammessi da qualunque thread.
unsafe impl Send for Session {}

#[cfg(test)]
pub static PRETEND: AtomicBool = AtomicBool::new(false);

/// Lo schermo condiviso. Smette quando questo valore sparisce.
pub struct Share {
    session: Option<Session>,
    key: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
}

impl Share {
    /// Niente, se chi sceglie ci ripensa. `ended` si chiama se la condivisione si ferma dai comandi di macOS.
    pub async fn open(frames: async_channel::Sender<Vec<u8>>, ended: impl Fn() + Send + Sync + 'static) -> Result<Option<Self>> {
        #[cfg(test)]
        if PRETEND.load(Ordering::Relaxed) {
            return Ok(Some(Self::pretend(frames)));
        }
        if !available!(macos = 14.0) {
            bail!(t!("Per condividere lo schermo serve macOS 14 o più recente", "Sharing the screen needs macOS 14 or later"));
        }
        let (answer, chosen) = async_channel::bounded(1);
        let picker = Picker::open(answer);
        let Some(choice) = chosen.recv().await?? else { return Ok(None) };
        let (started, ready) = async_channel::bounded(1);
        let share = autoreleasepool(|_| Self::start(choice, picker, frames, Box::new(ended), started))?;
        ready.recv().await.context(t!("Lo schermo non si può condividere", "The screen can't be shared"))??;
        Ok(Some(share))
    }

    fn start(choice: Choice, picker: Picker, frames: async_channel::Sender<Vec<u8>>, ended: Ended, started: async_channel::Sender<Result<()>>) -> Result<Self> {
        let last: Arc<Mutex<Option<Shot>>> = Arc::default();
        // SAFETY: oggetti creati e collegati qui; chi osserva vive quanto la condivisione.
        unsafe {
            let (area, scale) = (choice.0.contentRect().size, f64::from(choice.0.pointPixelScale()));
            let (width, height) = fit(area.width * scale, area.height * scale);
            let setup = sc::SCStreamConfiguration::new();
            setup.setWidth(width);
            setup.setHeight(height);
            setup.setPixelFormat(BGRA);
            setup.setShowsCursor(true);
            setup.setMinimumFrameInterval(cm::CMTime::new(1, RATE));
            let watcher = Watcher::alloc().set_ivars(Eye { last: last.clone(), ended });
            let watcher: Retained<Watcher> = msg_send![super(watcher), init];
            let stream = sc::SCStream::initWithFilter_configuration_delegate(sc::SCStream::alloc(), &choice.0, &setup, Some(ProtocolObject::from_ref(&*watcher)));
            let queue = DispatchQueue::new("local.piuma.schermo", None);
            stream.addStreamOutput_type_sampleHandlerQueue_error(ProtocolObject::from_ref(&*watcher), sc::SCStreamOutputType::Screen, Some(&queue)).map_err(|e| trouble(&e))?;
            let done = block2::RcBlock::new(move |error: *mut NSError| {
                let _ = started.try_send(error.as_ref().map_or(Ok(()), |e| Err(trouble(e))));
            });
            stream.startCaptureWithCompletionHandler(Some(&done));
            let (key, stop) = Self::send(last, width as i32, height as i32, frames)?;
            Ok(Self { session: Some(Session(stream, watcher, picker)), key, stop })
        }
    }

    /// Comprime l'ultima immagine al ritmo della chiamata, finché non si smette.
    fn send(last: Arc<Mutex<Option<Shot>>>, width: i32, height: i32, frames: async_channel::Sender<Vec<u8>>) -> Result<(Arc<AtomicBool>, Arc<AtomicBool>)> {
        let (key, stop) = (Arc::new(AtomicBool::new(true)), Arc::new(AtomicBool::new(false)));
        let mut encoder = Encoder::new(width, height, BITS, frames, key.clone())?;
        let (wish, done) = (key.clone(), stop.clone());
        std::thread::spawn(move || {
            let (mut shown, mut at): (Option<Shot>, Instant) = (None, Instant::now());
            while !done.load(Ordering::Relaxed) {
                let new = last.lock().unwrap_or_else(|p| p.into_inner()).take();
                let fresh = new.is_some();
                shown = new.or(shown);
                if let Some(shot) = shown.as_ref().filter(|_| fresh || wish.load(Ordering::Relaxed) || at.elapsed() > STILL) {
                    autoreleasepool(|_| encoder.encode(&shot.0));
                    at = Instant::now();
                }
                std::thread::sleep(Duration::from_millis(1000 / RATE as u64));
            }
        });
        Ok((key, stop))
    }

    /// Nelle prove: una pagina inventata, grande come uno schermo vero, con una riga che si muove.
    #[cfg(test)]
    fn pretend(frames: async_channel::Sender<Vec<u8>>) -> Self {
        let last: Arc<Mutex<Option<Shot>>> = Arc::default();
        let (key, stop) = Self::send(last.clone(), 1280, 720, frames).unwrap();
        let done = stop.clone();
        std::thread::spawn(move || {
            for step in 0u32.. {
                if done.load(Ordering::Relaxed) {
                    return;
                }
                // Dopo dieci immagini lo schermo resta fermo: chi entra dopo deve vederlo lo stesso.
                if step < 10 {
                    let page = image::RgbaImage::from_fn(1280, 720, |x, y| image::Rgba(if y / 8 == step { [0, 0, 0, 255] } else if (x / 6 + y / 9 * 7) % 5 == 0 { [20, 90, 40, 255] } else { [30, 200, 60, 255] }));
                    // SAFETY: crea un'immagine nuova, copiata dalla nostra.
                    *last.lock().unwrap() = Some(Shot(unsafe { crate::video::fill(&page, 1280, 720) }.unwrap()));
                }
                std::thread::sleep(Duration::from_millis(66));
            }
        });
        Self { session: None, key, stop }
    }

    /// La prossima immagine sarà completa.
    pub fn refresh(&self) {
        self.key.store(true, Ordering::Relaxed);
    }
}

impl Drop for Share {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(session) = self.session.take() {
            // SAFETY: ferma soltanto la condivisione aperta da noi.
            unsafe { session.0.stopCaptureWithCompletionHandler(None) };
        }
    }
}

/// Al massimo 1920 per 1080, anche in verticale, con lati pari.
fn fit(width: f64, height: f64) -> (usize, usize) {
    let (long, short) = (width.max(height).max(1.0), width.min(height).max(1.0));
    let scale = (1920.0 / long).min(1080.0 / short).min(1.0);
    let side = |n: f64| ((n * scale) as usize & !1).max(2);
    (side(width), side(height))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lo_schermo_sta_nella_misura() {
        assert_eq!(fit(3840.0, 2160.0), (1920, 1080));
        assert_eq!(fit(1080.0, 1920.0), (1080, 1920));
        assert_eq!(fit(801.0, 601.0), (800, 600));
        assert_eq!(fit(5120.0, 1440.0), (1920, 540));
    }
}
