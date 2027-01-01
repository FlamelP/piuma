//! Chiamate e videochiamate, a due e di gruppo: una alla volta, con microfono, altoparlante e fotocamera del Mac.
//! Qui c'è ciò che serve a tutte, e come si chiama su WhatsApp; per Tacitus vedi `tacitus::calls`.
//! Sul Mac l'eco si toglie con lo stesso componente usato da FaceTime; altrove con quello di WebRTC (`eco`).

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, mpsc};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
#[cfg(target_os = "macos")]
use coreaudio::audio_unit::audio_format::LinearPcmFlags;
#[cfg(target_os = "macos")]
use coreaudio::audio_unit::render_callback::{Args, data::Interleaved};
#[cfg(target_os = "macos")]
use coreaudio::audio_unit::{AudioUnit, Element, IOType, SampleFormat, Scope, StreamFormat};
use eframe::egui::ColorImage;
use whatsapp_rust::Client;
use whatsapp_rust::types::call::{CallAction, IncomingCall, VideoState};
use whatsapp_rust::voip::{CallEvent, CallHandle, CallLinkMedia, KeyframeUrgency, VideoFrame, VideoUpgradeToken};

use crate::audio::{self, resample};
use crate::camera::{self, Camera};
use crate::devices::{self, Kind};
use crate::hub::{Hub, Notice};
use crate::notify;
use crate::permission;
use crate::wire::Wire;

pub const RATE: u32 = 16_000;
/// WhatsApp vuole blocchi da 60 millesimi di secondo esatti.
const FRAME: usize = 960;
/// Oltre questo ritardo è meglio saltare un pezzo che sentirsi in differita.
const LATE: usize = RATE as usize * 2 / 5;
pub const UNANSWERED: Duration = Duration::from_secs(60);
/// Le immagini della propria fotocamera e, nelle chiamate a due, quelle dell'altra persona.
pub const ME: &str = "io";
pub const OTHER: &str = "altro";

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Stage {
    /// Ci stanno chiamando.
    Incoming,
    /// Si è risposto o l'altro ha risposto: l'audio sta per partire.
    Connecting,
    Calling,
    Ringing,
    Talking,
}

/// Quello che la finestra deve sapere della chiamata.
#[derive(Clone, Debug)]
pub struct Call {
    pub account: String,
    pub chat: String,
    pub name: String,
    pub stage: Stage,
    /// Nella chiamata passa anche il video.
    pub video: bool,
    pub camera: bool,
    /// Gli altri vedono il mio schermo.
    pub sharing: bool,
    /// L'altra persona chiede di passare al video.
    pub asked: bool,
    /// Si entra con un link: gli altri arrivano quando lo ricevono.
    pub link: bool,
    /// Quante persone ci sono, nelle chiamate di gruppo.
    pub people: usize,
    pub muted: bool,
    /// Parla e ascolta un agente, al posto di microfono e altoparlante: vedi `wire`.
    pub agent: bool,
    pub since: Option<Instant>,
    number: u64,
    id: String,
}

#[derive(Default)]
struct Line {
    call: Option<Call>,
    offer: Option<Box<IncomingCall>>,
    handle: Option<CallHandle>,
    camera: Option<Camera>,
    /// Si sta già accettando, e si aspetta un permesso.
    answering: bool,
    /// Per dire all'audio che i dispositivi sono cambiati.
    tune: Option<mpsc::Sender<()>>,
    request: Option<VideoUpgradeToken>,
}

#[derive(Default)]
pub struct Calls {
    line: Mutex<Line>,
    count: AtomicU64,
    /// Ultima immagine di ciascuno, da mostrare; niente vuol dire che ha spento il video.
    pictures: Mutex<HashMap<String, Option<ColorImage>>>,
    /// Chi si vuole sentire più forte o più piano. Vale finché Piuma resta aperta.
    volumes: Mutex<HashMap<String, f32>>,
    pub wire: Wire,
    /// Perché l'ultima chiamata non è riuscita, per chi l'ha chiesta da fuori.
    trouble: Mutex<Option<String>>,
}

impl Call {
    pub fn number(&self) -> u64 {
        self.number
    }

    /// WhatsApp ha preso in carico la chiamata.
    pub fn placed(&self) -> bool {
        !self.id.is_empty()
    }
}

impl Calls {
    pub fn volume(&self, person: &str) -> f32 {
        self.volumes.lock().unwrap_or_else(|p| p.into_inner()).get(person).copied().unwrap_or(1.0)
    }

    pub fn set_volume(&self, person: &str, volume: f32) {
        self.volumes.lock().unwrap_or_else(|p| p.into_inner()).insert(person.into(), volume);
    }

    pub fn trouble(&self) -> MutexGuard<'_, Option<String>> {
        self.trouble.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// L'agente può parlare: la chiamata è aperta e tocca a lui.
    pub fn agent_on(&self) -> bool {
        self.current().is_some_and(|c| c.agent)
    }

    /// Passa la parola all'agente, o la ridà alla persona.
    pub fn hand(&self, agent: bool) {
        if let Some(call) = &mut self.line().call {
            call.agent = agent;
        }
        self.wire.hush();
        self.retune();
    }

    fn line(&self) -> MutexGuard<'_, Line> {
        self.line.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn pictures(&self) -> MutexGuard<'_, HashMap<String, Option<ColorImage>>> {
        self.pictures.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Le immagini arrivate dall'ultima volta.
    pub fn take_pictures(&self) -> HashMap<String, Option<ColorImage>> {
        std::mem::take(&mut self.pictures())
    }

    pub fn show(&self, number: u64, who: &str, image: Option<ColorImage>) {
        // Un'immagine arrivata in ritardo non deve finire nella chiamata dopo.
        if self.current().is_some_and(|c| c.number == number && (who != ME || c.camera || image.is_none())) {
            self.pictures().insert(who.into(), image);
        }
    }

    pub fn current(&self) -> Option<Call> {
        self.line().call.clone()
    }

    /// Occupa la linea, se è libera.
    pub fn open(&self, account: &str, chat: &str, name: &str, stage: Stage, id: &str, video: bool) -> Option<u64> {
        let mut line = self.line();
        if line.call.is_some() {
            return None;
        }
        let number = self.count.fetch_add(1, Ordering::Relaxed) + 1;
        self.pictures().clear();
        self.wire.clear();
        let (account, chat, name, id) = (account.into(), chat.into(), name.into(), id.into());
        *line = Line { call: Some(Call { account, chat, name, stage, video, camera: false, sharing: false, asked: false, link: false, people: 0, muted: false, agent: false, since: None, number, id }), ..Line::default() };
        Some(number)
    }

    /// Per la dimostrazione: una videochiamata già avviata.
    pub fn pose(&self, number: u64, people: usize) {
        self.change(number, |c| (c.camera, c.people, c.since) = (true, people, Some(Instant::now())));
    }

    #[cfg(test)]
    pub fn hang(&self, call: &Call) {
        self.close(call.number);
    }

    /// Riapre l'audio della chiamata con i dispositivi scelti adesso.
    pub fn retune(&self) {
        if let Some(tune) = &self.line().tune {
            let _ = tune.send(());
        }
    }

    /// Cambia la chiamata solo se è ancora quella.
    pub fn change(&self, number: u64, change: impl FnOnce(&mut Call)) -> bool {
        match &mut self.line().call {
            Some(call) if call.number == number => {
                change(call);
                true
            }
            _ => false,
        }
    }

    pub fn close(&self, number: u64) -> bool {
        let mut line = self.line();
        let ours = line.call.as_ref().is_some_and(|c| c.number == number);
        if ours {
            *line = Line::default();
        }
        ours
    }

    /// Il servizio ha preso in carico la chiamata, con questo numero.
    pub fn place(&self, number: u64, id: &str) {
        self.change(number, |c| c.id = id.into());
    }

    /// Da qui la chiamata sente quando cambiano i dispositivi.
    pub fn tie(&self, number: u64, sound: &Sound) {
        let mut line = self.line();
        if line.call.as_ref().is_some_and(|c| c.number == number) {
            line.tune = Some(sound.tune.clone());
        }
    }

    /// Finita da fuori: ha risposto un altro dispositivo, o chi chiamava ha riagganciato.
    fn close_id(&self, account: &str, id: &str) -> Option<Call> {
        let mut line = self.line();
        line.call.as_ref().filter(|c| c.account == account && c.id == id)?;
        std::mem::take(&mut *line).call
    }
}

/// Segnali di chiamata in arrivo da WhatsApp.
pub fn signal(hub: &Arc<Hub>, account: &str, chat: &str, incoming: &IncomingCall) {
    match &incoming.action {
        CallAction::Offer { call_id, is_video, group_jid, .. } if !incoming.offline && !incoming.call_ended => {
            // In un gruppo la chiamata è del gruppo, non di chi l'ha iniziata.
            let group = group_jid.as_ref().map(|g| g.to_non_ad().to_string());
            let chat = group.as_deref().unwrap_or(chat);
            let name = title(hub, account, chat);
            // Con la linea occupata si avvisa e basta.
            let Some(number) = hub.calls.open(account, chat, &name, Stage::Incoming, call_id, *is_video) else {
                return hub.notify(Notice::Call { from: name });
            };
            hub.calls.line().offer = Some(Box::new(incoming.clone()));
            hub.surface();
            notify::call(hub, &name, true);
            ring(hub.clone(), number);
        }
        CallAction::PreAccept { call_id, .. } => {
            let number = hub.calls.current().filter(|c| c.id == *call_id && c.stage == Stage::Calling).map(|c| c.number);
            if number.is_some_and(|n| hub.calls.change(n, |c| c.stage = Stage::Ringing)) {
                hub.changed();
            }
        }
        // Per le chiamate già aperte ci pensa `follow`, che sa anche perché sono finite.
        CallAction::Terminate { call_id, .. } if hub.calls.current().is_some_and(|c| c.stage == Stage::Incoming) => {
            ended_elsewhere(hub, account, call_id);
        }
        _ => {}
    }
}

pub fn ended_elsewhere(hub: &Hub, account: &str, id: &str) {
    if hub.calls.close_id(account, id).is_some() {
        notify::call_over();
        hub.changed();
    }
}

pub fn title(hub: &Hub, account: &str, chat: &str) -> String {
    hub.store.chat(account, chat).map_or_else(|| hub.store.name(account, chat), |c| c.title)
}

/// Suona finché non si risponde.
pub fn ring(hub: Arc<Hub>, number: u64) {
    std::thread::spawn(move || {
        let start = Instant::now();
        let waiting = || hub.calls.current().is_some_and(|c| c.number == number && c.stage == Stage::Incoming);
        while waiting() && start.elapsed() < UNANSWERED {
            if hub.store.setting("notify_sound").as_deref() != Some("0") {
                #[cfg(target_os = "macos")]
                let _ = std::process::Command::new("/usr/bin/afplay").arg("/System/Library/Sounds/Submarine.aiff").status();
                #[cfg(not(target_os = "macos"))]
                let _ = audio::chime();
            }
            std::thread::sleep(Duration::from_millis(1200));
        }
        if waiting() && hub.calls.close(number) {
            notify::call_over();
            hub.changed();
        }
    });
}

/// Accende la fotocamera e ne mostra l'immagine anche qui.
pub async fn film(hub: &Arc<Hub>, number: u64, frames: async_channel::Sender<Vec<u8>>) -> Result<Camera> {
    let shared = hub.clone();
    let camera = Camera::open(frames, move |image| {
        shared.calls.show(number, ME, Some(image));
        shared.ctx.request_repaint();
    })
    .await?;
    hub.calls.change(number, |c| c.camera = true);
    Ok(camera)
}

/// Dove arriva il video degli altri: ogni persona ha il suo lettore.
fn screen(hub: &Arc<Hub>, account: &str, number: u64) -> async_channel::Sender<VideoFrame> {
    let (shared, known, account) = (hub.clone(), hub.clone(), account.to_string());
    show_all(
        hub,
        number,
        move |frame: VideoFrame| (frame.sender.as_ref().map_or_else(|| OTHER.to_string(), |s| person(&known, &account, s)), frame.data, frame.orientation),
        move |_| {
            if let Some(handle) = shared.calls.line().handle.clone() {
                handle.request_peer_keyframe(KeyframeUrgency::Immediate);
            }
        },
    )
}

/// `read` dice di chi è un fotogramma, che cosa contiene e com'è girato; senza niente dentro, il video è spento.
/// `ask` chiede a quella persona un'immagine completa.
pub fn show_all<F: Send + 'static>(
    hub: &Arc<Hub>,
    number: u64,
    read: impl Fn(F) -> (String, Vec<u8>, u8) + Send + 'static,
    ask: impl Fn(&str) + Send + 'static,
) -> async_channel::Sender<F> {
    let (sink, frames) = async_channel::bounded::<F>(64);
    let hub = hub.clone();
    std::thread::spawn(move || {
        let mut decoders: HashMap<String, camera::Decoder> = HashMap::new();
        let mut asked: Option<Instant> = None;
        while let Ok(frame) = frames.recv_blocking() {
            let (who, data, turn) = read(frame);
            if data.is_empty() {
                decoders.remove(&who);
                hub.calls.show(number, &who, None);
                hub.ctx.request_repaint();
                continue;
            }
            let decoder = decoders.entry(who.clone()).or_insert_with(camera::Decoder::new);
            match camera::pool(|| decoder.decode(&data)) {
                Ok(Some(image)) => {
                    hub.calls.show(number, &who, Some(camera::upright(image, turn)));
                    hub.ctx.request_repaint();
                }
                Ok(None) => {}
                // Manca l'inizio: lo si richiede, ma non a ogni fotogramma.
                Err(_) if asked.is_none_or(|at| at.elapsed() > Duration::from_secs(1)) => {
                    asked = Some(Instant::now());
                    ask(&who);
                }
                Err(_) => {}
            }
        }
    });
    sink
}

fn person(hub: &Hub, account: &str, who: &whatsapp_rust::Jid) -> String {
    hub.store.canonical(account, &who.to_non_ad().to_string())
}

/// Aggiunge audio e, se serve, video, e fa partire la chiamata. I tre modi di chiamare hanno tipi diversi ma le stesse funzioni.
macro_rules! launch {
    ($call:expr, $sound:expr, $video:expr) => {{
        let call = $call.audio($sound.microphone.clone(), $sound.speaker.clone());
        match $video {
            Some((source, sink)) => call.video(source, sink).start().await,
            None => call.start().await,
        }
    }};
}

/// Il rifiuto più comune, detto in modo che si capisca che cosa fare.
fn explain(error: &str) -> String {
    if error.contains("error 427") {
        return t!("WhatsApp non ha ancora attivato le chiamate di gruppo dai computer per questo account. Prova \"Chiama con un link\", oppure parti dal telefono", "WhatsApp hasn't turned on group calls from computers for this account yet. Try \"Call with a link\", or start from your phone").into();
    }
    if error.contains("no resolvable devices") || error.contains("no known LID") {
        return t!("WhatsApp non ha dato i dispositivi di questa persona. Mandale un messaggio, poi richiama", "WhatsApp didn't share this person's devices. Send them a message, then call again").into();
    }
    if error.contains("463") {
        return t!("WhatsApp non accetta ancora chiamate da qui verso questa persona. Mandale un messaggio o aspetta che ti scriva, poi richiama", "WhatsApp doesn't accept calls from here to this person yet. Send them a message or wait for one, then call again").into();
    }
    error.into()
}

pub async fn dial(hub: &Arc<Hub>, client: &Client, account: &str, chat: &str, video: bool, link: bool, agent: bool) -> Result<()> {
    let to = chat.parse().map_err(|_| anyhow!(t!("indirizzo non valido", "invalid address")))?;
    // Prima di far squillare: la risposta alla domanda del Mac può richiedere tempo.
    if !agent {
        permission::ask(Kind::Microphone).await?;
    }
    if video {
        permission::ask(Kind::Camera).await?;
    }
    let name = title(hub, account, chat);
    let number = hub.calls.open(account, chat, &name, Stage::Calling, "", video).context(t!("C'è già una chiamata in corso", "There's already a call in progress"))?;
    hub.calls.change(number, |c| (c.link, c.agent) = (link, agent));
    hub.changed();
    let started = async {
        let (frames, source) = async_channel::bounded(8);
        let camera = if video { Some(film(hub, number, frames).await?) } else { None };
        let sound = Sound::open(hub).await?;
        let ends = video.then(|| (source, screen(hub, account, number)));
        let voip = client.voip();
        let handle = if link {
            let media = if video { CallLinkMedia::Video } else { CallLinkMedia::Audio };
            let made = voip.create_call_link(media).await.map_err(|e| anyhow!(tf!("Link non creato: {}", "Link not created: {}", explain(&e.to_string()))))?;
            // Chi sceglie "Chiama con un link" chiede anche di mandarlo.
            hub.act(account, crate::actions::Action::Text { chat: chat.into(), text: made.url(), quote: None, mentions: Vec::new(), card: None });
            launch!(voip.call_link(&made.token, media), sound, ends)
        } else if chat.ends_with("@g.us") {
            launch!(voip.group_call_by_id(&to), sound, ends)
        } else {
            launch!(voip.call(&to), sound, ends)
        };
        anyhow::Ok((handle.map_err(|e| anyhow!(tf!("Chiamata non partita: {}", "Call not started: {}", explain(&e.to_string()))))?, sound, camera))
    }
    .await;
    connect(hub, account, number, started).await
}

pub async fn answer(hub: &Arc<Hub>, client: &Client, with_camera: bool, agent: bool) -> Result<()> {
    {
        // Mentre il Mac chiede il permesso si può premere di nuovo: vale la prima volta.
        let mut line = hub.calls.line();
        if std::mem::replace(&mut line.answering, true) {
            return Ok(());
        }
    }
    // Prima di accettare: chi chiama sente squillare finché non si può parlare davvero.
    // Senza microfono la chiamata resta lì, ancora da accettare; senza fotocamera si risponde a voce.
    let ready = async {
        if !agent {
            permission::ask(Kind::Microphone).await?;
        }
        let film = with_camera && hub.calls.current().is_some_and(|c| c.video);
        anyhow::Ok(film && permission::ask(Kind::Camera).await.inspect_err(|e| hub.complain(e)).is_ok())
    }
    .await;
    hub.calls.line().answering = false;
    let with_camera: bool = ready?;
    let (number, offer, account, video) = {
        let mut line = hub.calls.line();
        let offer = line.offer.take().context(t!("La chiamata è già finita", "The call is already over"))?;
        let call = line.call.as_mut().context(t!("La chiamata è già finita", "The call is already over"))?;
        (call.stage, call.agent) = (Stage::Connecting, agent);
        (call.number, offer, call.account.clone(), call.video)
    };
    notify::call_over();
    hub.changed();
    let started = async {
        let (frames, source) = async_channel::bounded(8);
        let camera = if video && with_camera {
            // Senza fotocamera si risponde lo stesso, a voce.
            film(hub, number, frames).await.inspect_err(|e| hub.complain(e)).ok()
        } else {
            None
        };
        let sound = Sound::open(hub).await?;
        let ends = video.then(|| (source, screen(hub, &account, number)));
        let voip = client.voip();
        let handle = launch!(voip.accept(&offer), sound, ends);
        anyhow::Ok((handle.map_err(|e| anyhow!(tf!("Non riesco a rispondere: {e}", "Couldn't answer: {e}")))?, sound, camera))
    }
    .await;
    connect(hub, &account, number, started).await
}

async fn connect(hub: &Arc<Hub>, account: &str, number: u64, started: Result<(CallHandle, Sound, Option<Camera>)>) -> Result<()> {
    let (handle, sound, camera) = match started {
        Ok(started) => started,
        Err(e) => {
            hub.calls.close(number);
            hub.changed();
            return Err(e);
        }
    };
    let dark = camera.is_none();
    let state = {
        let mut line = hub.calls.line();
        match &mut line.call {
            Some(call) if call.number == number => {
                call.id = handle.call_id().into();
                let state = (call.muted, call.video);
                (line.handle, line.camera, line.tune) = (Some(handle.clone()), camera, Some(sound.tune.clone()));
                Some(state)
            }
            _ => None,
        }
    };
    if let Some((_, true)) = state
        && dark
    {
        // Gli altri sanno che da qui non arriverà un'immagine.
        let _ = handle.stop_video().await;
    }
    match state.map(|s| s.0) {
        // Si è riagganciato mentre stava partendo.
        None => {
            handle.terminate().await;
            return Ok(());
        }
        Some(true) => drop(handle.set_muted(true).await),
        Some(false) => {}
    }
    follow(hub, account, number, handle, sound).await
}

/// Segue la chiamata fino alla fine. `sound` tiene aperto il microfono: finisce con la funzione.
async fn follow(hub: &Arc<Hub>, account: &str, number: u64, handle: CallHandle, sound: Sound) -> Result<()> {
    let mut events = handle.take_events();
    let mut opus: HashMap<String, audio::Decoder> = HashMap::new();
    let mut trouble = None;
    let deadline = tokio::time::sleep(UNANSWERED);
    tokio::pin!(deadline);
    loop {
        let event = tokio::select! {
            () = handle.wait_ended() => break,
            () = &mut deadline, if hub.calls.current().is_some_and(|c| c.number == number && c.since.is_none() && !c.link) => {
                handle.terminate().await;
                trouble = Some(t!("Nessuna risposta", "No answer").to_string());
                break;
            }
            event = async {
                match &mut events {
                    Some(events) => events.recv().await.ok(),
                    None => std::future::pending().await,
                }
            } => event,
        };
        match event {
            None => events = None,
            Some(CallEvent::MediaConnected) => {
                hub.calls.change(number, |c| (c.stage, c.since) = (Stage::Talking, Some(Instant::now())));
                hub.changed();
            }
            // Alcuni telefoni parlano in Opus, che la libreria non decodifica: un lettore per ciascuno.
            Some(CallEvent::ForeignAudio(packet)) => hear(&mut opus, &sound, OTHER.into(), &packet, 1.0),
            Some(CallEvent::ForeignGroupAudio(frame)) => {
                let who = frame.device.as_ref().or(frame.sender.as_ref()).map(ToString::to_string).unwrap_or_default();
                hear(&mut opus, &sound, who, &frame.data, 1.0);
            }
            Some(CallEvent::VideoKeyframeNeeded) => {
                if let Some(camera) = &hub.calls.line().camera {
                    camera.refresh();
                }
            }
            Some(CallEvent::PeerVideoStateChanged { source, state, upgrade_token, .. }) => match state {
                VideoState::UpgradeRequest | VideoState::UpgradeRequestV2 => {
                    let mut line = hub.calls.line();
                    if let Some(call) = line.call.as_mut().filter(|c| c.number == number) {
                        call.asked = true;
                        line.request = upgrade_token;
                    }
                    drop(line);
                    hub.changed();
                }
                VideoState::UpgradeCancel | VideoState::UpgradeCancelByTimeout => {
                    let mut line = hub.calls.line();
                    line.request = None;
                    if let Some(call) = &mut line.call {
                        call.asked = false;
                    }
                    drop(line);
                    hub.changed();
                }
                VideoState::UpgradeReject | VideoState::UpgradeRejectByTimeout => {
                    dark_again(hub, number);
                    hub.calls.change(number, |c| c.video = false);
                    hub.notify(Notice::Done(t!("Non ha accettato il video: la chiamata continua a voce", "They didn't accept video: the call continues with voice").into()));
                }
                VideoState::Disabled | VideoState::Stopped | VideoState::Paused => {
                    let who = if hub.calls.current().is_some_and(|c| c.chat.ends_with("@g.us")) { person(hub, account, &source) } else { OTHER.into() };
                    hub.calls.show(number, &who, None);
                    hub.changed();
                }
                _ => {}
            },
            Some(CallEvent::GroupUpdated(update)) => {
                let people = update.participants.iter().filter(|p| p.is_connected()).count();
                hub.calls.change(number, |c| c.people = people);
                hub.changed();
            }
            // Il motivo lo dice WhatsApp, per esempio che non accetta la chiamata: senza, non si capisce che cosa fare.
            Some(CallEvent::MediaSetupFailed(reason)) => {
                handle.terminate().await;
                trouble = Some(tf!("Chiamata non riuscita: {}", "Call failed: {}", explain(&reason)));
                break;
            }
            Some(CallEvent::RelayAllocateFailed(_) | CallEvent::RelayAllocateTimedOut | CallEvent::RelayReconnectTimedOut) => {
                handle.terminate().await;
                trouble = Some(t!("La chiamata è caduta: il collegamento non riesce", "The call dropped: couldn't connect").to_string());
                break;
            }
            Some(_) => {}
        }
    }
    let ours = hub.calls.close(number);
    hub.changed();
    match trouble {
        Some(text) if ours => bail!(text),
        _ => Ok(()),
    }
}

/// `volume` è quanto si vuole sentire questa persona: 1 è com'è arrivata.
pub fn hear(readers: &mut HashMap<String, audio::Decoder>, sound: &Sound, who: String, packet: &[u8], volume: f32) {
    if !readers.contains_key(&who) {
        let Ok(new) = audio::Decoder::new() else { return };
        readers.insert(who.clone(), new);
    }
    let mut heard = Vec::new();
    if readers.get_mut(&who).is_some_and(|d| d.decode(packet, &mut heard).is_ok()) {
        let voice = resample(&heard, 48_000, RATE).iter().map(|s| ((s * volume).clamp(-1.0, 1.0) * 32767.0) as i16).collect();
        let _ = sound.others.try_send((who, voice));
    }
}

/// Spegne la fotocamera di qua e toglie la sua immagine.
pub fn dark_again(hub: &Hub, number: u64) {
    if hub.calls.change(number, |c| c.camera = false) {
        drop(hub.calls.line().camera.take());
        hub.calls.show(number, ME, None);
        hub.changed();
    }
}

/// Accende o spegne la fotocamera a chiamata aperta. In una chiamata a voce, chiede di passare al video.
pub async fn look(hub: &Arc<Hub>, on: bool) -> Result<()> {
    let (handle, call, request) = {
        let mut line = hub.calls.line();
        let handle = line.handle.clone().context(t!("La chiamata non è ancora collegata", "The call isn't connected yet"))?;
        let request = if on { line.request.take() } else { None };
        (handle, line.call.clone().context(t!("La chiamata è già finita", "The call is already over"))?, request)
    };
    if !on {
        dark_again(hub, call.number);
        return handle.stop_video().await.map_err(|e| anyhow!(tf!("Fotocamera spenta, ma gli altri non lo sanno: {e}", "Camera off, but the others don't know: {e}")));
    }
    let (frames, source) = async_channel::bounded(8);
    let camera = film(hub, call.number, frames).await?;
    let sink = screen(hub, &call.account, call.number);
    let done = match request {
        Some(request) => handle.accept_video(request, source, sink).await,
        None if call.video => handle.resume_video(source, sink).await,
        None => handle.start_video(source, sink).await,
    };
    if let Err(e) = done {
        drop(camera);
        dark_again(hub, call.number);
        bail!(tf!("Video non partito: {e}", "Video not started: {e}"));
    }
    let mut line = hub.calls.line();
    // Se nel frattempo si è riagganciato, la fotocamera si spegne qui.
    if let Some(open) = line.call.as_mut().filter(|c| c.number == call.number) {
        (open.video, open.asked) = (true, false);
        line.camera = Some(camera);
    }
    drop(line);
    hub.changed();
    Ok(())
}

/// Passa alla fotocamera scelta adesso, senza che gli altri vedano il video fermarsi.
pub async fn change_camera(hub: &Arc<Hub>) -> Result<()> {
    let (number, frames, handle) = {
        let mut line = hub.calls.line();
        let Some(number) = line.call.as_ref().map(|c| c.number) else { return Ok(()) };
        // Quella di prima si spegne qui.
        let Some(old) = line.camera.take() else { return Ok(()) };
        (number, old.frames(), line.handle.clone())
    };
    match film(hub, number, frames).await {
        Ok(camera) => {
            let mut line = hub.calls.line();
            // Se nel frattempo si è riagganciato, quella nuova si spegne qui.
            if line.call.as_ref().is_some_and(|c| c.number == number) {
                line.camera = Some(camera);
            }
            Ok(())
        }
        Err(e) => {
            dark_again(hub, number);
            if let Some(handle) = handle {
                let _ = handle.stop_video().await;
            }
            Err(e)
        }
    }
}

/// Riaggancia o rifiuta.
pub async fn hang_up(hub: &Arc<Hub>, client: &Client) -> Result<()> {
    let line = std::mem::take(&mut *hub.calls.line());
    notify::call_over();
    hub.changed();
    if let Some(handle) = line.handle {
        handle.terminate().await;
    } else if let Some(offer) = line.offer {
        client.voip().reject(&offer).await.map_err(|e| anyhow!(tf!("Rifiuto non inviato: {e}", "Decline not sent: {e}")))?;
    }
    Ok(())
}

pub async fn mute(hub: &Arc<Hub>, on: bool) -> Result<()> {
    let handle = {
        let mut line = hub.calls.line();
        if let Some(call) = &mut line.call {
            call.muted = on;
        }
        line.handle.clone()
    };
    hub.changed();
    if let Some(handle) = handle
        && let Err(e) = handle.set_muted(on).await
        && !on
    {
        // Se il microfono è rimasto chiuso, la finestra lo deve dire.
        if let Some(call) = &mut hub.calls.line().call {
            call.muted = true;
        }
        hub.changed();
        bail!(tf!("Il microfono è ancora spento: {e}", "The microphone is still off: {e}"));
    }
    Ok(())
}

/// Microfono e altoparlante, aperti finché esiste.
pub struct Sound {
    pub microphone: async_channel::Receiver<Vec<i16>>,
    speaker: async_channel::Sender<Vec<i16>>,
    /// Le voci che la libreria non mescola da sola, con il nome di chi parla.
    others: async_channel::Sender<(String, Vec<i16>)>,
    /// Un messaggio riapre l'audio; quando spariscono tutte le copie, si chiude.
    tune: mpsc::Sender<()>,
}

impl Sound {
    pub async fn open(hub: &Arc<Hub>) -> Result<Self> {
        let (voice, microphone) = async_channel::bounded(16);
        let (speaker, heard) = async_channel::bounded(64);
        let (others, apart) = async_channel::bounded(64);
        let (tune, wishes) = mpsc::channel::<()>();
        let (ready, opened) = tokio::sync::oneshot::channel();
        let hub = hub.clone();
        // Il componente audio resta sul filo che lo ha creato.
        std::thread::spawn(move || {
            let open = || {
                if hub.calls.agent_on() {
                    return Ok(speak_for(&hub, &voice, &heard, &apart));
                }
                let unit = turn_on(&voice, &heard, &apart, true);
                let trouble = match &unit {
                    Err(e) => Some(format!("{e:#}")),
                    Ok(unit) => unit.silent(),
                };
                let Some(trouble) = trouble else { return unit };
                // Meglio parlare con i dispositivi del sistema che non parlare.
                if devices::chosen(Kind::Microphone).or(devices::chosen(Kind::Speaker)).is_some()
                    && let Ok(system) = turn_on(&voice, &heard, &apart, false)
                    && (unit.is_err() || system.silent().is_none())
                {
                    hub.notify(Notice::Failed(tf!("Uso l'audio del sistema: quello scelto non risponde ({trouble})", "Using the system's audio: the chosen one isn't responding ({trouble})")));
                    return Ok(system);
                }
                if unit.is_ok() {
                    hub.notify(Notice::Failed(tf!(
                        "{trouble}. Tu senti gli altri, ma loro non sentono te: collega un microfono o delle cuffie, Piuma li usa subito.",
                        "{trouble}. You can hear the others, but they can't hear you: connect a microphone or headset and Piuma will use it right away."
                    )));
                }
                unit
            };
            let mut used = devices::in_use();
            let mut unit = match open() {
                Ok(unit) => Some(unit),
                Err(e) => return drop(ready.send(Err(e))),
            };
            if ready.send(Ok(())).is_err() {
                return;
            }
            loop {
                match wishes.recv_timeout(Duration::from_secs(3)) {
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    // Cuffie collegate o staccate: si continua con quello che c'è.
                    Err(mpsc::RecvTimeoutError::Timeout) if matches!(unit, Some(Unit::Agent(_))) || devices::in_use() == used => continue,
                    _ => {}
                }
                if let Some(mut old) = unit.take() {
                    let _ = old.stop();
                }
                used = devices::in_use();
                unit = open().inspect_err(|e| hub.notify(Notice::Failed(format!("{e:#}")))).ok();
            }
            if let Some(mut unit) = unit {
                let _ = unit.stop();
            }
        });
        opened.await.context(t!("audio non avviato", "audio not started"))??;
        Ok(Self { microphone, speaker, others, tune })
    }
}

/// kAudioOutputUnitProperty_CurrentDevice: quale dispositivo usa ciascun lato.
#[cfg(target_os = "macos")]
const CURRENT_DEVICE: u32 = 2000;

#[cfg(target_os = "macos")]
fn together(voice: async_channel::Sender<Vec<i16>>, heard: async_channel::Receiver<Vec<i16>>, apart: async_channel::Receiver<(String, Vec<i16>)>, chosen: bool) -> Result<AudioUnit> {
    let explain = |e: coreaudio::Error| anyhow!(tf!("Audio del Mac non disponibile: {e}", "Mac audio not available: {e}"));
    let mut unit = AudioUnit::new_uninitialized(IOType::VoiceProcessingIO).map_err(explain)?;
    for (kind, side) in [(Kind::Speaker, Element::Output), (Kind::Microphone, Element::Input)] {
        if let Some(number) = devices::mac_number(kind).filter(|_| chosen) {
            unit.set_property(CURRENT_DEVICE, Scope::Global, side, Some(&number)).map_err(explain)?;
        }
    }
    let format = StreamFormat {
        sample_rate: RATE.into(),
        sample_format: SampleFormat::F32,
        flags: LinearPcmFlags::IS_FLOAT | LinearPcmFlags::IS_PACKED,
        channels: 1,
    };
    unit.set_stream_format(format, Scope::Output, Element::Input).map_err(explain)?;
    unit.set_stream_format(format, Scope::Input, Element::Output).map_err(explain)?;

    let mut frame = Vec::with_capacity(FRAME);
    unit.set_input_callback(move |args: Args<Interleaved<f32>>| {
        for sample in args.data.buffer.iter() {
            frame.push((sample.clamp(-1.0, 1.0) * 32767.0) as i16);
            if frame.len() == FRAME {
                let _ = voice.try_send(std::mem::replace(&mut frame, Vec::with_capacity(FRAME)));
            }
        }
        Ok(())
    })
    .map_err(explain)?;

    let mut playout = Playout::default();
    let mut voices: HashMap<String, Playout> = HashMap::new();
    unit.set_render_callback(move |args: Args<Interleaved<f32>>| {
        while let Ok(more) = heard.try_recv() {
            playout.push(&more);
        }
        while let Ok((who, more)) = apart.try_recv() {
            voices.entry(who).or_default().push(&more);
        }
        args.data.buffer.fill(0.0);
        for voice in voices.values_mut().chain([&mut playout]) {
            voice.add(args.data.buffer);
        }
        Ok(())
    })
    .map_err(explain)?;
    unit.initialize().map_err(explain)?;
    Ok(unit)
}

/// L'audio aperto di una chiamata.
enum Unit {
    /// Il componente del Mac, che toglie l'eco da sé ma vuole per forza un microfono.
    #[cfg(target_os = "macos")]
    Together(AudioUnit),
    /// Ingresso e uscita separati, ciascuno alla sua frequenza. Senza ingresso si ascolta soltanto, e si sa perché.
    Separate { input: Result<cpal::Stream>, output: cpal::Stream },
    /// Nessun dispositivo: parla e ascolta un agente, finché il segno resta acceso.
    Agent(Arc<AtomicBool>),
}

impl Unit {
    fn start(&mut self) -> Result<()> {
        use cpal::traits::StreamTrait;
        match self {
            #[cfg(target_os = "macos")]
            Unit::Together(unit) => unit.start()?,
            Unit::Separate { input, output } => {
                if let Ok(stream) = input
                    && let Err(e) = stream.play()
                {
                    *input = Err(e.into());
                }
                output.play()?;
            }
            Unit::Agent(_) => {}
        }
        Ok(())
    }

    fn stop(&mut self) -> Result<()> {
        use cpal::traits::StreamTrait;
        match self {
            #[cfg(target_os = "macos")]
            Unit::Together(unit) => unit.stop()?,
            Unit::Separate { input, output } => {
                if let Ok(input) = input {
                    input.pause()?;
                }
                output.pause()?;
            }
            Unit::Agent(on) => on.store(false, Ordering::Relaxed),
        }
        Ok(())
    }

    /// Perché gli altri non sentono niente, se è così.
    fn silent(&self) -> Option<String> {
        match self {
            Unit::Separate { input: Err(e), .. } => Some(format!("{e:#}")),
            _ => None,
        }
    }
}

/// Scambia l'audio con l'agente un blocco alla volta, al ritmo di una voce vera.
fn speak_for(hub: &Arc<Hub>, voice: &async_channel::Sender<Vec<i16>>, heard: &async_channel::Receiver<Vec<i16>>, apart: &Voices) -> Unit {
    let on = Arc::new(AtomicBool::new(true));
    let (hub, voice, heard, apart, going) = (hub.clone(), voice.clone(), heard.clone(), apart.clone(), on.clone());
    std::thread::spawn(move || {
        let beat = Duration::from_millis(FRAME as u64 * 1000 / u64::from(RATE));
        let mut playout = Playout::default();
        let mut voices: HashMap<String, Playout> = HashMap::new();
        let mut due = Instant::now();
        while going.load(Ordering::Relaxed) && !voice.is_closed() {
            due += beat;
            std::thread::sleep(due.saturating_duration_since(Instant::now()));
            // Dopo una sospensione non si recupera il tempo perso.
            if due.elapsed() > Duration::from_secs(1) {
                due = Instant::now();
            }
            // Con il microfono spento l'agente tace, ma non perde ciò che stava dicendo.
            // E finché nessuno ha risposto non c'è chi lo senta.
            let speaks = hub.calls.current().is_some_and(|c| c.stage == Stage::Talking && !c.muted);
            let _ = voice.try_send(if speaks { hub.calls.wire.next(FRAME) } else { vec![0; FRAME] });
            while let Ok(more) = heard.try_recv() {
                playout.push(&more);
            }
            while let Ok((who, more)) = apart.try_recv() {
                voices.entry(who).or_default().push(&more);
            }
            let mut out = [0.0; FRAME];
            for voice in voices.values_mut().chain([&mut playout]) {
                voice.add(&mut out);
            }
            hub.calls.wire.hear(&out.map(|s| (s * 32767.0) as i16));
        }
    });
    Unit::Agent(on)
}

type Voices = async_channel::Receiver<(String, Vec<i16>)>;

/// Apre e avvia l'audio con i dispositivi scelti, o con quelli del sistema.
fn turn_on(voice: &async_channel::Sender<Vec<i16>>, heard: &async_channel::Receiver<Vec<i16>>, apart: &Voices, chosen: bool) -> Result<Unit> {
    #[cfg(target_os = "macos")]
    if devices::microphone().is_ok() {
        let unit = together(voice.clone(), heard.clone(), apart.clone(), chosen).map(Unit::Together);
        match unit.and_then(|mut unit| unit.start().map(|()| unit)) {
            Ok(unit) => return Ok(unit),
            // Succede con certi dispositivi: si va avanti con il nostro filtro dell'eco.
            Err(e) => eprintln!("audio: {e:#}"),
        }
    }
    let (microphone, speaker) = if chosen {
        (devices::microphone(), devices::speaker()?)
    } else {
        use cpal::traits::HostTrait;
        let host = cpal::default_host();
        (
            host.default_input_device().context(t!("Nessun microfono trovato", "No microphone found")),
            host.default_output_device().context(t!("Nessuna uscita audio", "No audio output"))?,
        )
    };
    let mut unit = separate(voice.clone(), heard.clone(), apart.clone(), microphone, speaker)?;
    unit.start().map_err(|e| anyhow!(tf!("Altoparlante non disponibile: {e}", "Speaker not available: {e}")))?;
    Ok(unit)
}

/// Quello che si sente e quello che si dice passano da due strade separate; l'eco lo toglie Piuma.
fn separate(voice: async_channel::Sender<Vec<i16>>, heard: async_channel::Receiver<Vec<i16>>, apart: Voices, microphone: Result<cpal::Device>, speaker: cpal::Device) -> Result<Unit> {
    use cpal::traits::DeviceTrait;
    let (played, playing) = async_channel::bounded::<Vec<f32>>(64);
    let quiet = voice.clone();
    let input = microphone.and_then(|microphone| {
        let mut narrow = Narrow::new(microphone.default_input_config()?.sample_rate());
        let mut frame = Vec::with_capacity(FRAME);
        let mut eco = crate::eco::Eco::new();
        let (input, _) = audio::listen(&microphone, move |samples| {
            while let Ok(part) = playing.try_recv() {
                eco.played(&part);
            }
            for sample in samples {
                narrow.push(*sample, |sample| {
                    eco.heard(sample, |sample| {
                        frame.push((sample.clamp(-1.0, 1.0) * 32767.0) as i16);
                        if frame.len() == FRAME {
                            let _ = voice.try_send(std::mem::replace(&mut frame, Vec::with_capacity(FRAME)));
                        }
                    });
                });
            }
        })?;
        Ok(input)
    });
    // Senza microfono si manda silenzio, al ritmo di quello che si ascolta: la chiamata resta viva.
    let (mute, mut owed) = (input.is_err(), 0);

    let mut playout = Playout::default();
    let mut voices: HashMap<String, Playout> = HashMap::new();
    let step = f64::from(RATE) / f64::from(speaker.default_output_config()?.sample_rate());
    let (mut at, mut before, mut after) = (1.0f64, 0.0f32, 0.0f32);
    let output = audio::speak(
        &speaker,
        move |out| {
            while let Ok(more) = heard.try_recv() {
                playout.push(&more);
            }
            while let Ok((who, more)) = apart.try_recv() {
                voices.entry(who).or_default().push(&more);
            }
            let mut heard_here = Vec::with_capacity((out.len() as f64 * step) as usize + 2);
            for sample in out {
                while at >= 1.0 {
                    let mut next = [0.0];
                    for voice in voices.values_mut().chain([&mut playout]) {
                        voice.add(&mut next);
                    }
                    (before, after) = (after, next[0]);
                    heard_here.push(after);
                    at -= 1.0;
                }
                *sample = before + (after - before) * at as f32;
                at += step;
            }
            if mute {
                owed += heard_here.len();
                while owed >= FRAME {
                    owed -= FRAME;
                    let _ = quiet.try_send(vec![0; FRAME]);
                }
            }
            // Il microfono deve sapere che cosa sta uscendo, per toglierlo.
            let _ = played.try_send(heard_here);
        },
        |e| eprintln!("audio: {e}"),
    )?;
    Ok(Unit::Separate { input, output })
}

/// Porta il microfono a 16 kHz facendo la media, senza perdere il filo tra un blocco e l'altro.
struct Narrow {
    step: f64,
    at: f64,
    sum: f32,
    count: f32,
    last: f32,
}

impl Narrow {
    fn new(rate: u32) -> Self {
        Self { step: f64::from(RATE) / f64::from(rate.max(1)), at: 0.0, sum: 0.0, count: 0.0, last: 0.0 }
    }

    fn push(&mut self, sample: f32, mut out: impl FnMut(f32)) {
        (self.sum, self.count) = (self.sum + sample, self.count + 1.0);
        self.at += self.step;
        while self.at >= 1.0 {
            self.at -= 1.0;
            if self.count > 0.0 {
                self.last = self.sum / self.count;
                (self.sum, self.count) = (0.0, 0.0);
            }
            out(self.last);
        }
    }
}

/// La voce arriva a scatti: se ne tiene un po' da parte, senza accumulare ritardo.
#[derive(Default)]
struct Playout {
    waiting: VecDeque<i16>,
    playing: bool,
}

impl Playout {
    fn push(&mut self, more: &[i16]) {
        self.waiting.extend(more);
        if self.waiting.len() > LATE {
            let extra = self.waiting.len() - LATE / 2;
            self.waiting.drain(..extra);
        }
    }

    /// Si somma a ciò che c'è già: in un gruppo si parla anche in due.
    fn add(&mut self, out: &mut [f32]) {
        self.playing |= self.waiting.len() >= FRAME * 2;
        for sample in out {
            let next = if self.playing { self.waiting.pop_front() } else { None };
            self.playing &= next.is_some();
            *sample = (*sample + next.map_or(0.0, |s| f32::from(s) / 32768.0)).clamp(-1.0, 1.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn il_microfono_arriva_a_sedici_kilohertz() {
        for rate in [48_000, 44_100, 16_000, 8_000] {
            let mut narrow = Narrow::new(rate);
            let mut got = Vec::new();
            (0..rate).for_each(|_| narrow.push(0.5, |s| got.push(s)));
            assert!(got.len().abs_diff(RATE as usize) <= 1, "{rate}: {}", got.len());
            assert!(got.iter().all(|s| (s - 0.5).abs() < 1e-6));
        }
    }

    #[test]
    fn una_chiamata_alla_volta() {
        let calls = Calls::default();
        let first = calls.open("a", "1", "Anna", Stage::Incoming, "x", false).unwrap();
        assert!(calls.open("a", "2", "Bruno", Stage::Calling, "", false).is_none());
        // La fine di un'altra chiamata, o di un altro account, non chiude questa.
        assert!(calls.close_id("a", "y").is_none() && calls.close_id("b", "x").is_none());
        assert!(calls.close_id("a", "x").is_some());
        let second = calls.open("a", "2", "Bruno", Stage::Calling, "", false).unwrap();
        assert!(!calls.close(first), "la vecchia non deve chiudere la nuova");
        assert!(calls.close(second) && calls.current().is_none());
    }

    #[test]
    fn le_immagini_in_ritardo_non_restano() {
        let calls = Calls::default();
        let image = || Some(ColorImage::filled([2, 2], eframe::egui::Color32::RED));
        let first = calls.open("a", "1", "Anna", Stage::Talking, "x", true).unwrap();
        calls.show(first, ME, image());
        assert!(calls.take_pictures().is_empty(), "a fotocamera spenta non si vede niente");
        calls.show(first, OTHER, image());
        assert!(calls.take_pictures().contains_key(OTHER));
        calls.close(first);
        calls.show(first, OTHER, image());
        calls.open("a", "2", "Bruno", Stage::Calling, "", false).unwrap();
        calls.show(first, OTHER, image());
        assert!(calls.take_pictures().is_empty());
    }

    #[test]
    fn un_agente_prende_il_posto_del_microfono() {
        let hub = Hub::new(crate::store::Store::in_memory().unwrap(), std::env::temp_dir(), Default::default());
        let number = hub.calls.open("a", "1", "Anna", Stage::Ringing, "x", false).unwrap();
        hub.calls.change(number, |c| c.agent = true);
        let (voice, spoken) = async_channel::bounded(8);
        let (theirs, heard) = async_channel::bounded(8);
        let (_others, apart) = async_channel::bounded(8);
        hub.calls.wire.say(&[900; FRAME]).unwrap();
        let mut unit = speak_for(&hub, &voice, &heard, &apart);
        let next = || spoken.recv_blocking().unwrap();
        assert!(next().iter().all(|s| *s == 0), "finché squilla non parla");
        hub.calls.change(number, |c| c.stage = Stage::Talking);
        assert!((0..4).any(|_| next() == vec![900; FRAME]), "quando rispondono comincia dall'inizio");
        assert!(!hub.calls.wire.waiting());
        for _ in 0..4 {
            theirs.send_blocking(vec![700; FRAME]).unwrap();
        }
        // Serve lo spazio per i blocchi in uscita, come nella chiamata vera.
        (0..8).for_each(|_| drop(next()));
        assert!(hub.calls.wire.after(0).0.iter().filter(|s| **s > 600).count() >= FRAME * 3);
        unit.stop().unwrap();
        while spoken.recv_blocking().is_ok_and(|_| !spoken.is_empty()) {}
        std::thread::sleep(Duration::from_millis(150));
        assert!(spoken.is_empty(), "spento, non manda più niente");
    }

    #[test]
    fn la_voce_non_accumula_ritardo() {
        let mut playout = Playout::default();
        let mut out = [0.0; 160];
        playout.push(&[1000; FRAME]);
        playout.add(&mut out);
        assert_eq!(out, [0.0; 160], "aspetta di avere una piccola scorta");
        playout.push(&[1000; FRAME]);
        playout.add(&mut out);
        assert!(out.iter().all(|s| *s > 0.0));
        let one = out[0];
        playout.add(&mut out);
        assert!((out[0] - one * 2.0).abs() < 1e-6, "due voci si sommano");
        for _ in 0..50 {
            playout.push(&[1000; FRAME]);
        }
        assert!(playout.waiting.len() <= LATE);
    }

    /// Non avvia il microfono: controlla solo che macOS accetti il formato e i dispositivi, uno per uno.
    #[test]
    #[ignore = "serve una scheda audio"]
    #[cfg(target_os = "macos")]
    fn l_audio_del_mac_accetta_il_formato() {
        let store = crate::store::Store::in_memory().unwrap();
        let (told, wait) = mpsc::channel();
        devices::refresh(move || told.send(()).unwrap());
        wait.recv().unwrap();
        let mut tries = vec![(Kind::Speaker, None)];
        for kind in [Kind::Microphone, Kind::Speaker] {
            tries.extend(devices::found(kind).into_iter().map(|d| (kind, Some(d))));
        }
        for (kind, device) in tries {
            devices::choose(&store, kind, device.clone()).unwrap();
            let (voice, _microphone) = async_channel::bounded(1);
            let (_speaker, heard) = async_channel::bounded(1);
            let (_others, apart) = async_channel::bounded(1);
            let unit = together(voice, heard, apart, true).unwrap();
            if device.is_some() {
                let side = if kind == Kind::Speaker { Element::Output } else { Element::Input };
                assert_eq!(Some(unit.get_property::<u32>(CURRENT_DEVICE, Scope::Global, side).unwrap()), devices::mac_number(kind));
            }
            devices::choose(&store, kind, None).unwrap();
        }
    }

    /// Apre davvero microfono e altoparlante, senza far uscire suoni: è la strada di riserva del Mac.
    #[test]
    #[ignore = "serve una scheda audio"]
    fn l_audio_separato_ascolta_e_senza_microfono_manda_silenzio() {
        for missing in [false, true] {
            let (voice, microphone) = async_channel::bounded(64);
            let (_speaker, heard) = async_channel::bounded(1);
            let (_others, apart) = async_channel::bounded(1);
            let input = if missing { Err(anyhow!("Nessun microfono trovato")) } else { devices::microphone() };
            let mut unit = separate(voice, heard, apart, input, devices::speaker().unwrap()).unwrap();
            unit.start().unwrap();
            std::thread::sleep(Duration::from_secs(2));
            unit.stop().unwrap();
            assert_eq!(unit.silent().is_some(), missing);
            // Due secondi sono una trentina di pezzi, con o senza microfono.
            eprintln!("senza microfono: {missing}, pezzi: {}", microphone.len());
            assert!((20..=40).contains(&microphone.len()));
            while let Ok(piece) = microphone.try_recv() {
                assert!(piece.len() == FRAME && (!missing || piece.iter().all(|s| *s == 0)));
            }
        }
    }
}
