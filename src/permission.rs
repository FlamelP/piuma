//! Il permesso di usare microfono e fotocamera, da chiedere prima di aprirli.
//! Il Mac lo chiede con una sua finestra. Windows e Linux non la mostrano alle app come questa: lo chiede Piuma, una volta sola,
//! e poi guarda se il sistema blocca comunque il dispositivo.

use std::sync::{Arc, Mutex, OnceLock};

use anyhow::Result;
use eframe::egui;

use crate::devices::Kind;
use crate::hub::Hub;

/// La domanda di Piuma, in attesa di risposta.
static QUESTION: Mutex<Option<(Kind, async_channel::Sender<bool>)>> = Mutex::new(None);
static HOME: OnceLock<Arc<Hub>> = OnceLock::new();

pub fn load(hub: &Arc<Hub>) {
    let _ = HOME.set(hub.clone());
}

fn key(kind: Kind) -> &'static str {
    if kind == Kind::Camera { "allow camera" } else { "allow microphone" }
}

/// Vero se la persona ha già detto di sì a Piuma. Il Mac se lo ricorda da sé.
#[cfg(not(target_os = "macos"))]
fn agreed(kind: Kind) -> bool {
    HOME.get().is_none_or(|hub| hub.store.setting(key(kind)).is_some())
}

/// Mostra la domanda di Piuma, davanti a tutto: può servire per rispondere a una chiamata con la finestra ridotta a icona.
pub fn pose(kind: Kind) -> async_channel::Receiver<bool> {
    let (tell, answer) = async_channel::bounded(1);
    // Una domanda rimasta aperta vale come un no: chi la aspettava non resta appeso.
    *QUESTION.lock().unwrap_or_else(|p| p.into_inner()) = Some((kind, tell));
    if let Some(ctx) = HOME.get().map(|hub| &hub.ctx) {
        for wish in [egui::ViewportCommand::Visible(true), egui::ViewportCommand::Minimized(false), egui::ViewportCommand::Focus] {
            ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, wish);
        }
        ctx.request_repaint_of(egui::ViewportId::ROOT);
    }
    answer
}

pub fn question() -> Option<Kind> {
    QUESTION.lock().unwrap_or_else(|p| p.into_inner()).as_ref().map(|(kind, _)| *kind)
}

/// Il sì si ricorda; dopo un no si richiede la volta seguente.
pub fn reply(yes: bool) {
    let Some((kind, tell)) = QUESTION.lock().unwrap_or_else(|p| p.into_inner()).take() else { return };
    if yes && let Some(hub) = HOME.get() {
        let _ = hub.store.set_setting(key(kind), "1");
    }
    let _ = tell.try_send(yes);
}

/// Manca il permesso: la finestra spiega dove darlo.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Blocked(pub Kind);

impl std::error::Error for Blocked {}

impl std::fmt::Display for Blocked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self.0 {
            Kind::Camera => t!("La fotocamera è bloccata", "The camera is blocked"),
            _ => t!("Il microfono è bloccato", "The microphone is blocked"),
        })
    }
}

impl Blocked {
    /// Come sbloccarlo, su questo sistema.
    pub fn advice(self) -> &'static str {
        let camera = self.0 == Kind::Camera;
        if cfg!(target_os = "macos") {
            if camera {
                t!("Nelle Impostazioni di Sistema, in Privacy e sicurezza, Fotocamera, accendi Piuma. Poi riprova.", "In System Settings, under Privacy & Security, Camera, turn Piuma on. Then try again.")
            } else {
                t!("Nelle Impostazioni di Sistema, in Privacy e sicurezza, Microfono, accendi Piuma. Poi riprova.", "In System Settings, under Privacy & Security, Microphone, turn Piuma on. Then try again.")
            }
        } else if cfg!(windows) {
            if camera {
                t!("Nelle impostazioni di Windows, in Privacy e sicurezza, Fotocamera, consenti l'accesso alle app desktop. Poi riprova.", "In Windows settings, under Privacy & security, Camera, let desktop apps access your camera. Then try again.")
            } else {
                t!("Nelle impostazioni di Windows, in Privacy e sicurezza, Microfono, consenti l'accesso alle app desktop. Poi riprova.", "In Windows settings, under Privacy & security, Microphone, let desktop apps access your microphone. Then try again.")
            }
        } else {
            t!("Il tuo utente non può usare la fotocamera. Di solito basta aggiungerlo al gruppo video, uscire e rientrare.", "Your user can't use the camera. Usually it's enough to add it to the video group, then log out and back in.")
        }
    }

    /// Su Linux non c'è una pagina uguale per tutti.
    pub fn has_settings() -> bool {
        cfg!(any(target_os = "macos", windows))
    }

    pub fn open_settings(self) {
        let camera = self.0 == Kind::Camera;
        crate::system::open_settings(match (cfg!(windows), camera) {
            (true, true) => "ms-settings:privacy-webcam",
            (true, false) => "ms-settings:privacy-microphone",
            (false, true) => "x-apple.systempreferences:com.apple.preference.security?Privacy_Camera",
            (false, false) => "x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone",
        });
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    Allowed,
    /// Non l'ha ancora chiesto nessuno.
    Unknown,
    #[cfg_attr(all(not(target_os = "macos"), not(windows), not(target_os = "linux")), expect(dead_code))]
    Blocked,
}

/// Aspetta la risposta, se è la prima volta.
pub async fn ask(kind: Kind) -> Result<()> {
    // Nelle prove non c'è nessuno a cui chiedere.
    if cfg!(test) {
        return Ok(());
    }
    if state(kind) == State::Unknown {
        let _ = request(kind).recv().await;
    }
    match state(kind) {
        State::Allowed => Ok(()),
        State::Blocked => Err(Blocked(kind).into()),
        State::Unknown => Err(anyhow::anyhow!(refused(kind))),
    }
}

/// Dopo un "non ora".
pub fn refused(kind: Kind) -> &'static str {
    if kind == Kind::Camera {
        t!("Senza il tuo consenso la fotocamera resta spenta. Riprova quando vuoi.", "The camera stays off without your permission. Try again whenever you like.")
    } else {
        t!("Senza il tuo consenso il microfono resta spento. Riprova quando vuoi.", "The microphone stays off without your permission. Try again whenever you like.")
    }
}

#[cfg(target_os = "macos")]
fn media(kind: Kind) -> Option<&'static objc2_av_foundation::AVMediaType> {
    use objc2_av_foundation as av;
    // SAFETY: sono nomi fissi del sistema.
    unsafe { if kind == Kind::Camera { av::AVMediaTypeVideo } else { av::AVMediaTypeAudio } }
}

#[cfg(target_os = "macos")]
pub fn state(kind: Kind) -> State {
    use objc2_av_foundation::{AVAuthorizationStatus as Status, AVCaptureDevice};
    // Per ascoltare non serve nessun permesso.
    let Some(media) = media(kind).filter(|_| kind != Kind::Speaker) else { return State::Allowed };
    // SAFETY: guarda soltanto.
    match unsafe { AVCaptureDevice::authorizationStatusForMediaType(media) } {
        Status::Authorized => State::Allowed,
        Status::NotDetermined => State::Unknown,
        _ => State::Blocked,
    }
}

/// Fa comparire la domanda del Mac. La risposta arriva quando la persona sceglie.
#[cfg(target_os = "macos")]
pub fn request(kind: Kind) -> async_channel::Receiver<bool> {
    let (tell, answer) = async_channel::bounded(1);
    if let Some(media) = media(kind) {
        let done = block2::RcBlock::new(move |ok: objc2::runtime::Bool| {
            let _ = tell.try_send(ok.as_bool());
        });
        // SAFETY: chiede solo il permesso; la risposta arriva una volta, da un thread qualunque.
        unsafe { objc2_av_foundation::AVCaptureDevice::requestAccessForMediaType_completionHandler(media, &done) };
    }
    answer
}

#[cfg(not(target_os = "macos"))]
pub fn request(kind: Kind) -> async_channel::Receiver<bool> {
    pose(kind)
}

/// Tre interruttori: per tutto il computer, per l'utente e per le app desktop. Ne basta uno spento.
#[cfg(windows)]
pub fn state(kind: Kind) -> State {
    use windows_registry::{CURRENT_USER, LOCAL_MACHINE};
    let name = match kind {
        Kind::Speaker => return State::Allowed,
        Kind::Microphone => "microphone",
        Kind::Camera => "webcam",
    };
    let store = format!(r"Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\{name}");
    let places = [(LOCAL_MACHINE, store.clone()), (CURRENT_USER, store.clone()), (CURRENT_USER, format!(r"{store}\NonPackaged"))];
    let off = |(root, path): &(&windows_registry::Key, String)| root.open(path).and_then(|k| k.get_string("Value")).is_ok_and(|v| v.eq_ignore_ascii_case("deny"));
    if places.iter().any(off) {
        State::Blocked
    } else if agreed(kind) {
        State::Allowed
    } else {
        State::Unknown
    }
}

/// Bloccata solo se le fotocamere ci sono e non se ne può aprire nessuna. Il microfono Linux non lo limita.
#[cfg(target_os = "linux")]
pub fn state(kind: Kind) -> State {
    if kind == Kind::Speaker {
        return State::Allowed;
    }
    let videos = std::fs::read_dir("/dev").into_iter().flatten().flatten().filter(|f| f.file_name().to_string_lossy().starts_with("video"));
    let refused: Vec<bool> = videos
        .map(|f| std::fs::OpenOptions::new().read(true).write(true).open(f.path()).is_err_and(|e| e.kind() == std::io::ErrorKind::PermissionDenied))
        .collect();
    if kind == Kind::Camera && !refused.is_empty() && refused.iter().all(|r| *r) {
        State::Blocked
    } else if agreed(kind) {
        State::Allowed
    } else {
        State::Unknown
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn il_permesso_mancante_si_riconosce_dopo_altri_messaggi() {
        let error = anyhow::Error::from(Blocked(Kind::Camera)).context("altro");
        assert_eq!(error.downcast_ref::<Blocked>(), Some(&Blocked(Kind::Camera)));
    }

    #[test]
    fn per_ascoltare_non_serve_un_permesso() {
        assert_eq!(state(Kind::Speaker), State::Allowed);
    }

    #[test]
    fn la_domanda_di_piuma_aspetta_una_risposta() {
        let first = pose(Kind::Microphone);
        let second = pose(Kind::Camera);
        // La seconda prende il posto della prima, che non resta ad aspettare.
        assert!(first.try_recv().is_err() && first.is_closed());
        assert_eq!(question(), Some(Kind::Camera));
        reply(true);
        assert_eq!((second.try_recv(), question()), (Ok(true), None));
    }
}
