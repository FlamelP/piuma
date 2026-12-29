//! Il permesso di usare microfono e fotocamera, da chiedere prima di aprirli.
//! Il Mac lo chiede con una sua finestra. Windows non la mostra alle app come questa: si può solo guardare se le ha bloccate.
//! Linux non limita il microfono, e per la fotocamera guarda i gruppi dell'utente.

use anyhow::Result;

use crate::devices::Kind;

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
    #[cfg_attr(not(target_os = "macos"), expect(dead_code, reason = "solo il Mac lo chiede"))]
    Unknown,
    #[cfg_attr(all(not(target_os = "macos"), not(windows), not(target_os = "linux")), expect(dead_code))]
    Blocked,
}

/// Aspetta la risposta, se è la prima volta.
pub async fn ask(kind: Kind) -> Result<()> {
    let yes = match state(kind) {
        State::Allowed => true,
        State::Blocked => false,
        State::Unknown => request(kind).recv().await.unwrap_or(false),
    };
    if yes { Ok(()) } else { Err(Blocked(kind).into()) }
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
    let (tell, answer) = async_channel::bounded(1);
    let _ = tell.try_send(state(kind) == State::Allowed);
    answer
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
    if places.iter().any(off) { State::Blocked } else { State::Allowed }
}

/// Bloccata solo se le fotocamere ci sono e non se ne può aprire nessuna.
#[cfg(target_os = "linux")]
pub fn state(kind: Kind) -> State {
    if kind != Kind::Camera {
        return State::Allowed;
    }
    let videos = std::fs::read_dir("/dev").into_iter().flatten().flatten().filter(|f| f.file_name().to_string_lossy().starts_with("video"));
    let refused: Vec<bool> = videos
        .map(|f| std::fs::OpenOptions::new().read(true).write(true).open(f.path()).is_err_and(|e| e.kind() == std::io::ErrorKind::PermissionDenied))
        .collect();
    if !refused.is_empty() && refused.iter().all(|r| *r) { State::Blocked } else { State::Allowed }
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
}
