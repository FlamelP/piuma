//! Chiamate e videochiamate su Tacitus, a due e di gruppo. Il server passa solo i segnali, già cifrati;
//! voce e video vanno da un dispositivo all'altro, con una chiave per ciascuno che il server non vede.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use tacitus_protocol::{derive_per_peer_epoch_secret, ratchet_epoch_secret};
use tokio::sync::mpsc;

use super::relay::{self, Server};
use super::rtc::{Link, News, Packet, fingerprints, open_sdp, pack_sdp};
use super::{Line, NAMELESS, NotYet, Place, State, decode, encode, keep, now, now_ms, place_key, random, sender_of, text, uuid};
use crate::audio;
use crate::calls::{self, OTHER, RATE, Sound, Stage};
use crate::camera::Camera;
use crate::devices::Kind;
use crate::hub::{Hub, Notice};
use crate::share::Share;
use crate::{notify, permission};

/// Quanto squilla una chiamata prima di arrendersi, come sul sito.
const UNANSWERED: Duration = Duration::from_secs(45);
/// Dopo la risposta, quanto si cerca una strada per la voce.
const UNREACHED: Duration = Duration::from_secs(30);
/// Una strada interrotta si aspetta un attimo, poi se ne cerca un'altra.
const CUT: Duration = Duration::from_secs(4);
const RESTARTS: u8 = 3;
/// Un segnale che non si può ancora leggere si tiene da parte per poco.
const LATER: Duration = Duration::from_secs(8);
/// Una proposta rimasta senza risposta si ripete.
const AGAIN: Duration = Duration::from_millis(3500);
/// Chi non deve cominciare aspetta, ma non per sempre.
const PATIENCE: Duration = Duration::from_secs(6);
const TICK: Duration = Duration::from_millis(500);

/// Ciò che succede a una chiamata mentre è aperta.
pub(super) enum Ask {
    Answer { camera: Option<Camera>, agent: bool },
    HangUp,
    /// La fotocamera accesa, o niente se si è spenta.
    Camera(Option<Camera>),
    /// Si sta passando a un'altra fotocamera: agli altri non si dice niente.
    Swap,
    /// Lo schermo da mostrare, o niente se si è smesso.
    Screen(Option<Share>),
    Muted,
    Frame(Value),
    People(Vec<Place>),
    /// A chi manca un'immagine completa.
    Refresh(String),
}

struct Desk {
    number: u64,
    /// Il numero della chiamata, o il gruppo.
    key: String,
    post: mpsc::UnboundedSender<Ask>,
    frames: async_channel::Sender<Vec<u8>>,
    shots: async_channel::Sender<Vec<u8>>,
}

/// Le chiamate di questo collegamento: quella aperta e quelle in corso nei gruppi.
#[derive(Default)]
pub(super) struct Board {
    pub servers: Vec<(String, Option<(String, String)>)>,
    desk: Option<Desk>,
    ring: Option<Ring>,
    gatherings: HashMap<String, BTreeSet<Place>>,
}

impl Board {
    pub fn pass(&self, key: &str, frame: &Value) {
        if let Some(desk) = self.desk.as_ref().filter(|d| d.key == key) {
            let _ = desk.post.send(Ask::Frame(frame.clone()));
        }
    }
}

/// Una chiamata in arrivo, già decifrata.
pub(super) struct Ring {
    seat: Seat,
    place: Place,
    offer: Value,
}

/// Il posto di chi gestisce la chiamata, con tutto ciò che gli arriva.
struct Seat {
    number: u64,
    chat: String,
    id: String,
    group: bool,
    video: bool,
    asks: mpsc::UnboundedReceiver<Ask>,
    frames: async_channel::Receiver<Vec<u8>>,
    shots: async_channel::Receiver<Vec<u8>>,
    post: mpsc::UnboundedSender<Ask>,
}

/// Quando cade il collegamento con il server, finisce anche la chiamata.
pub(super) struct Cable(pub Arc<Line>);

impl Drop for Cable {
    fn drop(&mut self) {
        let board = std::mem::take(&mut self.0.state().calls);
        drop(board);
    }
}

fn label(place: &Place) -> String {
    format!("{}::{}", place.0, place.1)
}

/// Il riquadro di una persona: in un gruppo ogni dispositivo ha il suo.
fn tile(group: bool, place: &Place, screen: bool) -> String {
    let who = if group { place_key(place) } else { OTHER.to_string() };
    if screen { format!("{who}/schermo") } else { who }
}

fn to(mut frame: Value, place: &Place) -> Value {
    frame["to_id"] = json!(place.0);
    if place.1 != NAMELESS {
        frame["to_device_id"] = json!(place.1);
    }
    frame
}

impl Line {
    pub(super) fn take_ring(&self) -> Option<Ring> {
        self.state().calls.ring.take()
    }

    /// Occupa la linea di Piuma, se è libera.
    fn sit(&self, state: &mut State, chat: &str, id: &str, group: bool, video: bool, stage: Stage) -> Option<Seat> {
        let name = calls::title(&self.hub, &self.account, chat);
        let number = self.hub.calls.open(&self.account, chat, &name, stage, if stage == Stage::Incoming { id } else { "" }, video)?;
        let (post, asks) = mpsc::unbounded_channel();
        let (camera, frames) = async_channel::bounded(8);
        let (screen, shots) = async_channel::bounded(8);
        state.calls.desk = Some(Desk { number, key: if group { chat } else { id }.into(), post: post.clone(), frames: camera, shots: screen });
        Some(Seat { number, chat: chat.into(), id: id.into(), group, video, asks, frames, shots, post })
    }

    /// Qualcuno sta chiamando. Prima di far squillare si legge la proposta: se non si può, non si potrebbe nemmeno rispondere.
    pub(super) fn invited_to_call(&self, state: &mut State, frame: &Value) -> Result<()> {
        let (place, id) = (sender_of(frame), text(&frame["call_id"]));
        let who = place.0.as_str();
        if !state.contacts.get(who).is_some_and(|c| c.active) || state.blocked.contains(who) {
            return Ok(());
        }
        let body = text(&frame["body"]);
        let many = serde_json::from_str::<Value>(&body).ok().filter(|b| b["tacitusMultiDeviceCall"] == true);
        let body = many.map_or(body, |b| text(b["envelopes"].get(&self.me.device).unwrap_or(&b["envelopes"][NAMELESS])));
        let offer = match self.open_signal(state, None, &place, &body) {
            Ok(offer) if offer["kind"] == "call.offer" => offer,
            other => {
                let recent = state.greeted.get(&place).is_some_and(|at| at.elapsed() < super::STALLED);
                if !recent {
                    self.hello(state, &place);
                }
                self.hub.notify(Notice::Failed(tf!("{} ti ha chiamato, ma la chiamata non si è potuta aprire. Ora dovrebbe andare: richiama", "{} called you, but the call couldn't be opened. It should work now: call back", self.hub.store.name(&self.account, who))));
                bail!("invito illeggibile: {:?}", other.err());
            }
        };
        let Some(seat) = self.sit(state, who, &id, false, frame["video"] == true, Stage::Incoming) else {
            self.tell(to(json!({"type": "call.hangup", "call_id": id, "reason": "busy"}), &place));
            self.hub.notify(Notice::Call { from: calls::title(&self.hub, &self.account, who) });
            return Ok(());
        };
        state.calls.ring = Some(Ring { seat, place, offer });
        Ok(())
    }

    /// Chi c'è nella chiamata di un gruppo: il server lo dice a tutti, anche a chi non partecipa.
    pub(super) fn gathering(&self, board: &mut Board, kind: &str, gid: &str, frame: &Value, alert: bool) {
        let place = |v: &Value| (text(&v["tacitus_id"]), v["device_id"].as_str().unwrap_or(NAMELESS).to_string());
        let people = board.gatherings.entry(gid.into()).or_default();
        let before = people.len();
        match kind {
            "group.call.state" => *people = frame["participants"].as_array().into_iter().flatten().map(place).collect(),
            "group.call.participant_joined" => drop(people.insert(place(frame))),
            _ => drop(people.remove(&place(frame))),
        }
        let people: Vec<Place> = people.iter().cloned().collect();
        if kind == "group.call.participant_joined" && before == 0 && alert && place(frame).0 != self.me.id {
            let who = self.hub.store.name(&self.account, &place(frame).0);
            self.hub.incoming(&self.account, gid, "", now(), &who, t!("Ha avviato una chiamata di gruppo", "Started a group call"));
        }
        let mut names: Vec<String> = people.iter().map(|p| p.0.clone()).collect();
        names.dedup();
        self.hub.update_live(&self.account, gid, |live| live.in_call = names);
        if let Some(desk) = board.desk.as_ref().filter(|d| d.key == gid) {
            let _ = desk.post.send(Ask::People(people));
        }
    }

    fn open_signal(&self, state: &mut State, group: Option<&str>, place: &Place, body: &str) -> Result<Value> {
        if let Some(gid) = group {
            return Ok(serde_json::from_str(&self.open_in_group(state, gid, place, body)?)?);
        }
        let session = state.sessions.get_mut(place).filter(|s| s.is_ready()).context(NotYet)?;
        let plain = session.decrypt(body)?;
        let saved = session.export_state_json()?;
        self.save(|c| keep(c, &self.account, "session", &place_key(place), &saved));
        Ok(serde_json::from_str(plain.content.as_deref().unwrap_or(&plain.text))?)
    }

    fn seal_signal(&self, group: Option<&str>, place: &Place, content: &Value) -> Result<String> {
        let mut state = self.state();
        if let Some(gid) = group {
            return self.seal_in_group(&mut state, gid, place, &content.to_string());
        }
        let session = state.sessions.get_mut(place).filter(|s| s.is_ready()).context(NotYet)?;
        let body = session.encrypt_content(&content.to_string(), now_ms())?;
        let saved = session.export_state_json()?;
        self.hub.store.batch(|c| keep(c, &self.account, "session", &place_key(place), &saved))?;
        Ok(body)
    }

    /// L'invito per tutti i dispositivi collegati di una persona: suona su ciascuno, e risponde il primo.
    async fn seal_invite(&self, who: &str, offer: &Value) -> Result<String> {
        let until = Instant::now() + Duration::from_secs(8);
        loop {
            let ready: Vec<Place> = {
                let mut state = self.state();
                let contact = state.contacts.get(who).filter(|c| c.active && !state.blocked.contains(who)).context(t!("questa persona non è tra i tuoi contatti Tacitus", "this person isn't one of your Tacitus contacts"))?;
                if !contact.online {
                    bail!(t!("Non è in linea: su Tacitus si può chiamare solo chi è collegato", "They're not online: on Tacitus you can only call people who are connected"));
                }
                let devices = if contact.devices.is_empty() { vec![NAMELESS.to_string()] } else { contact.devices.clone() };
                let ready: Vec<Place> = devices.into_iter().map(|d| (who.to_string(), d)).filter(|p| state.sessions.get(p).is_some_and(|s| s.is_ready())).collect();
                if ready.is_empty() {
                    self.meet(&mut state, who);
                }
                ready
            };
            match ready.as_slice() {
                [] if Instant::now() > until => bail!(t!("I due dispositivi non si sono ancora presentati: riprova tra poco", "The two devices haven't introduced themselves yet: try again shortly")),
                [] => tokio::time::sleep(Duration::from_millis(200)).await,
                [one] => return self.seal_signal(None, one, offer),
                many => {
                    let sealed = many.iter().map(|p| Ok((p.1.clone(), json!(self.seal_signal(None, p, offer)?)))).collect::<Result<serde_json::Map<_, _>>>()?;
                    return Ok(json!({"v": 1, "tacitusMultiDeviceCall": true, "envelopes": sealed}).to_string());
                }
            }
        }
    }

    /// Chiama una persona, oppure avvia la chiamata di un gruppo o ci entra.
    pub(super) async fn call(self: &Arc<Self>, chat: &str, video: bool, agent: bool) -> Result<()> {
        let done = self.calling(chat, video, agent).await;
        *self.hub.calls.trouble() = done.as_ref().err().map(|e| format!("{e:#}"));
        done
    }

    async fn calling(self: &Arc<Self>, chat: &str, video: bool, agent: bool) -> Result<()> {
        if !agent {
            permission::ask(Kind::Microphone).await?;
        }
        if video {
            permission::ask(Kind::Camera).await?;
        }
        let id = uuid()?;
        let (seat, frames) = {
            let mut state = self.state();
            let group = state.groups.get(chat).is_some_and(|g| g.active);
            let seat = self.sit(&mut state, chat, &id, group, video, if group { Stage::Connecting } else { Stage::Calling }).context(t!("C'è già una chiamata in corso", "There's already a call in progress"))?;
            (seat, state.calls.desk.as_ref().map(|d| d.frames.clone()))
        };
        self.hub.calls.change(seat.number, |c| c.agent = agent);
        self.hub.changed();
        let number = seat.number;
        let mut room = Room::new(self.clone(), seat)?;
        if let Some(frames) = frames.filter(|_| video) {
            room.camera = Some(calls::film(&self.hub, number, frames).await?);
        }
        room.hear_and_speak().await?;
        if room.seat.group { room.gather().await } else { room.invite().await }
    }

    fn desk<T>(&self, use_it: impl FnOnce(&Desk) -> T) -> Result<T> {
        self.state().calls.desk.as_ref().map(use_it).context(t!("La chiamata è già finita", "The call is already over"))
    }

    fn post(&self, ask: Ask) -> Result<()> {
        self.desk(|d| drop(d.post.send(ask)))
    }

    async fn light(&self) -> Result<Camera> {
        let (number, frames) = self.desk(|d| (d.number, d.frames.clone()))?;
        calls::film(&self.hub, number, frames).await
    }

    /// Prima i permessi, poi la risposta: chi chiama sente squillare finché non si può parlare davvero.
    pub(super) async fn pick_up(&self, camera: bool, agent: bool) -> Result<()> {
        let done = async {
            if !agent {
                permission::ask(Kind::Microphone).await?;
            }
            let film = camera && self.hub.calls.current().is_some_and(|c| c.video && c.stage == Stage::Incoming);
            // Senza fotocamera si risponde lo stesso, a voce.
            let camera = if film {
                async { permission::ask(Kind::Camera).await?; self.light().await }.await.inspect_err(|e| self.hub.complain(e)).ok()
            } else {
                None
            };
            self.post(Ask::Answer { camera, agent })
        }
        .await;
        *self.hub.calls.trouble() = done.as_ref().err().map(|e| format!("{e:#}"));
        done
    }

    /// La finestra si chiude subito; gli altri lo sanno un attimo dopo.
    pub(super) fn hang_up(&self) {
        if let Ok(number) = self.desk(|d| (d.post.send(Ask::HangUp), d.number).1) {
            self.hub.calls.close(number);
        }
        notify::call_over();
    }

    pub(super) fn mute(&self, on: bool) {
        if let Ok(number) = self.desk(|d| d.number) {
            self.hub.calls.change(number, |c| c.muted = on);
            let _ = self.post(Ask::Muted);
        }
    }

    pub(super) async fn look(&self, on: bool) -> Result<()> {
        if !on {
            return self.post(Ask::Camera(None));
        }
        permission::ask(Kind::Camera).await?;
        let camera = self.light().await?;
        self.post(Ask::Camera(Some(camera)))
    }

    /// Che cosa mostrare si sceglie nella finestra del sistema. Chi ci ripensa non cambia niente.
    pub(super) async fn share_screen(&self, on: bool) -> Result<()> {
        if !on {
            return self.post(Ask::Screen(None));
        }
        let (shots, post) = self.desk(|d| (d.shots.clone(), d.post.clone()))?;
        match Share::open(shots, move || drop(post.send(Ask::Screen(None)))).await? {
            Some(share) => self.post(Ask::Screen(Some(share))),
            None => Ok(()),
        }
    }

    /// Passa alla fotocamera scelta adesso, senza che gli altri vedano il video fermarsi.
    pub(super) async fn change_camera(&self) -> Result<()> {
        if !self.hub.calls.current().is_some_and(|c| c.camera) {
            return Ok(());
        }
        self.post(Ask::Swap)?;
        match self.light().await {
            Ok(camera) => self.post(Ask::Camera(Some(camera))),
            Err(e) => self.post(Ask::Camera(None)).and(Err(e)),
        }
    }
}

/// Fa squillare Piuma e, se si risponde, segue la chiamata.
pub(super) async fn incoming(line: Arc<Line>, ring: Ring) {
    let hub = line.hub.clone();
    let name = calls::title(&hub, &line.account, &ring.seat.chat);
    hub.surface();
    notify::call(&hub, &name, true);
    calls::ring(hub.clone(), ring.seat.number);
    let done = async { Room::new(line, ring.seat)?.ring(ring.place, ring.offer).await }.await;
    if let Err(e) = done {
        hub.complain(&e);
        hub.changed();
    }
}

/// Un altro dispositivo nella chiamata.
struct Peer {
    number: u32,
    /// Chi chiama non sa ancora quale dispositivo risponderà.
    place: Option<Place>,
    link: Link,
    /// L'impronta del suo certificato, arrivata cifrata: non può più cambiare.
    print: String,
    since: Instant,
    /// L'ultima proposta fatta, quando è partita e quante volte.
    offer: Option<(String, Instant, u8)>,
    sent: u64,
    seen: u64,
    /// La risposta all'ultima sua proposta, se la richiede.
    reply: Option<Value>,
    /// Si conosce la sua descrizione.
    known: bool,
    /// Ha già la mia chiave, e va avvisato quando cambia.
    shared: bool,
    connected: bool,
    cut: Option<Instant>,
    restarts: u8,
    tries: u8,
    wait: Instant,
    /// Strade scoperte prima di sapere a chi dirle, e le sue arrivate troppo presto.
    mine: Vec<String>,
    theirs: Vec<String>,
    key: Option<([u8; 32], u8)>,
    camera: bool,
    screen: bool,
    line: String,
}

/// Un fotogramma da mostrare; vuoto, se il video si è spento.
struct Seen {
    who: String,
    data: Vec<u8>,
    turn: u8,
}

struct Room {
    line: Arc<Line>,
    seat: Seat,
    peers: Vec<Peer>,
    count: u32,
    packets: (mpsc::UnboundedSender<(u32, Packet)>, mpsc::UnboundedReceiver<(u32, Packet)>),
    servers: Vec<Server>,
    secret: [u8; 32],
    key: u8,
    sound: Option<Sound>,
    microphone: async_channel::Receiver<Vec<i16>>,
    voice: audio::Encoder,
    readers: HashMap<String, audio::Decoder>,
    camera: Option<Camera>,
    screen: Option<Share>,
    pictures: async_channel::Sender<Seen>,
    /// Segnali da rileggere tra poco: la chiave o la persona non c'è ancora.
    later: Vec<(Instant, Value)>,
    /// L'altro ha risposto, e da quando si cerca la strada.
    answered: Option<Instant>,
    /// Chi chiamava ha chiuso: non serve dirglielo.
    over: bool,
}

impl Drop for Room {
    fn drop(&mut self) {
        let hub = &self.line.hub;
        if self.seat.group {
            self.line.tell(json!({"type": "group.call.leave", "group_id": self.seat.chat}));
        } else if !self.over {
            self.hang("hangup");
        }
        let mut state = self.line.state();
        if state.calls.desk.as_ref().is_some_and(|d| d.number == self.seat.number) {
            state.calls.desk = None;
        }
        drop(state);
        hub.calls.close(self.seat.number);
        notify::call_over();
        hub.changed();
    }
}

impl Room {
    fn new(line: Arc<Line>, seat: Seat) -> Result<Self> {
        let post = seat.post.clone();
        let pictures = calls::show_all(&line.hub, seat.number, |seen: Seen| (seen.who, seen.data, seen.turn), move |who| drop(post.send(Ask::Refresh(who.into()))));
        Ok(Self {
            line,
            seat,
            peers: Vec::new(),
            count: 0,
            packets: mpsc::unbounded_channel(),
            servers: Vec::new(),
            secret: random()?,
            key: 0,
            sound: None,
            microphone: async_channel::bounded(1).1,
            voice: audio::Encoder::for_calls(RATE)?,
            readers: HashMap::new(),
            camera: None,
            screen: None,
            pictures,
            later: Vec::new(),
            answered: None,
            over: false,
        })
    }

    fn hub(&self) -> &Arc<Hub> {
        &self.line.hub
    }

    fn group(&self) -> Option<&str> {
        self.seat.group.then_some(self.seat.chat.as_str())
    }

    fn change(&self, change: impl FnOnce(&mut calls::Call)) {
        self.hub().calls.change(self.seat.number, change);
        self.hub().changed();
    }

    fn muted(&self) -> bool {
        self.hub().calls.current().is_some_and(|c| c.number() == self.seat.number && c.muted)
    }

    async fn hear_and_speak(&mut self) -> Result<()> {
        let sound = Sound::open(self.hub()).await?;
        self.hub().calls.tie(self.seat.number, &sound);
        self.microphone = sound.microphone.clone();
        self.sound = Some(sound);
        if self.servers.is_empty() {
            let list = self.line.state().calls.servers.clone();
            self.servers = relay::resolve(list).await;
        }
        Ok(())
    }

    /// La chiave con cui cifro per quel dispositivo: in un gruppo ognuno ha la sua.
    fn secret_for(&self, place: Option<&Place>) -> Result<[u8; 32]> {
        match place.filter(|_| self.seat.group) {
            Some(place) => Ok(derive_per_peer_epoch_secret(&self.secret, &label(place))?),
            None => Ok(self.secret),
        }
    }

    /// Dei due, uno ha la precedenza quando parlano insieme.
    fn leads(&self, place: &Place) -> bool {
        label(&(self.line.me.id.clone(), self.line.me.device.clone())) < label(place)
    }

    fn add(&mut self, place: Option<Place>) -> Result<usize> {
        self.count += 1;
        let mut link = Link::open(self.count, &self.servers, &self.packets.0)?;
        link.lock(&self.secret_for(place.as_ref())?, self.key)?;
        let now = Instant::now();
        self.peers.push(Peer {
            number: self.count,
            place,
            link,
            print: String::new(),
            since: now,
            offer: None,
            sent: 0,
            seen: 0,
            reply: None,
            known: false,
            shared: false,
            connected: false,
            cut: None,
            restarts: 0,
            tries: 0,
            wait: now,
            mine: Vec::new(),
            theirs: Vec::new(),
            key: None,
            camera: false,
            screen: false,
            line: String::new(),
        });
        Ok(self.peers.len() - 1)
    }

    /// Che cosa mando adesso, e su quali righe della descrizione.
    fn state_of(&self, n: usize) -> Value {
        let (camera, screen) = (self.camera.is_some(), self.screen.is_some());
        let mut state = json!({"video": camera || screen, "cameraVideo": camera, "screenShare": screen, "dualVideoSupported": true, "audioMuto": self.muted()});
        if let Some(camera) = self.peers[n].link.camera_name() {
            state["cameraMid"] = json!(camera);
        }
        if let Some(line) = self.peers[n].link.screen_name().filter(|_| screen) {
            state["screenMid"] = json!(line);
        }
        state
    }

    /// La descrizione completa, con la chiave: viaggia sempre cifrata.
    fn describe(&mut self, n: usize, kind: &str, sdp: &str) -> Result<Value> {
        let mut signal = self.state_of(n);
        let secret = self.secret_for(self.peers[n].place.as_ref())?;
        signal["kind"] = json!(kind);
        signal["sdp"] = json!(pack_sdp(sdp));
        signal["dtlsFingerprint"] = json!(fingerprints(sdp));
        signal["sframeKey"] = json!(encode(&secret));
        signal["keyId"] = json!(self.key);
        signal["sframeSupported"] = json!(true);
        signal["multiDeviceSupported"] = json!(false);
        self.peers[n].shared = true;
        Ok(signal)
    }

    /// Cifra un segnale e lo manda a quel dispositivo.
    fn signal(&self, n: usize, kind: &str, mut content: Value) -> Result<()> {
        let Some(place) = &self.peers[n].place else { return Ok(()) };
        let frame = match self.group() {
            Some(gid) => {
                content["kind"] = json!(kind);
                json!({"type": "group.call.signal", "group_id": gid, "signal_kind": kind})
            }
            None => {
                content["kind"] = json!(format!("call.{kind}"));
                json!({"type": format!("call.{kind}"), "call_id": self.seat.id})
            }
        };
        let mut frame = to(frame, place);
        frame["body"] = json!(self.line.seal_signal(self.group(), place, &content)?);
        self.line.tell(frame);
        Ok(())
    }

    fn hang(&self, reason: &str) {
        let place = self.peers.first().and_then(|p| p.place.clone()).unwrap_or((self.seat.chat.clone(), NAMELESS.into()));
        self.line.tell(to(json!({"type": "call.hangup", "call_id": self.seat.id, "reason": reason}), &place));
    }

    /// Chiude dicendo perché.
    fn end(&mut self, reason: &str) {
        self.hang(reason);
        self.over = true;
    }

    // I tre modi di cominciare.

    async fn invite(mut self) -> Result<()> {
        let n = self.add(None)?;
        let sdp = self.peers[n].link.offer(false, false).context("proposta vuota")?;
        self.peers[n].line = first_line(&sdp);
        let offer = self.describe(n, "call.offer", &sdp)?;
        let invited = async {
            let body = self.line.seal_invite(&self.seat.chat, &offer).await?;
            self.line.ask(json!({"type": "call.invite", "to_id": self.seat.chat, "call_id": self.seat.id, "video": self.seat.video, "body": body})).await
        };
        // Il server non conosce ancora la chiamata: se l'invito non parte, non c'è niente da chiudere.
        if let Err(e) = invited.await {
            self.over = true;
            return Err(anyhow!(tf!("Chiamata non partita: {e:#}", "Call not started: {e:#}")));
        }
        self.hub().calls.place(self.seat.number, &self.seat.id);
        self.change(|c| c.stage = Stage::Ringing);
        self.follow().await
    }

    async fn ring(mut self, place: Place, offer: Value) -> Result<()> {
        // Chi chiama è già noto: anche un rifiuto deve arrivare al suo dispositivo.
        let n = self.add(Some(place))?;
        let deadline = tokio::time::Instant::now() + UNANSWERED + Duration::from_secs(5);
        let mut early = Vec::new();
        let agent = loop {
            match tokio::time::timeout_at(deadline, self.seat.asks.recv()).await {
                Err(_) => return Ok(self.end("timeout")),
                Ok(None) => return Ok(()),
                Ok(Some(Ask::HangUp)) => return Ok(self.end("decline")),
                Ok(Some(Ask::Answer { camera, agent })) => {
                    self.camera = camera;
                    break agent;
                }
                Ok(Some(Ask::Frame(frame))) if frame["type"] == "call.ended" => return Ok(self.over = true),
                Ok(Some(Ask::Frame(frame))) => early.push(frame),
                Ok(Some(_)) => {}
            }
        };
        if !self.hub().calls.change(self.seat.number, |c| (c.stage, c.agent) = (Stage::Connecting, agent)) {
            return Ok(());
        }
        notify::call_over();
        self.hub().changed();
        self.hear_and_speak().await?;
        // Le strade si preparano adesso: mentre squillava il server poteva non averle ancora dette.
        let place = self.peers[n].place.clone();
        self.peers.clear();
        let n = self.add(place)?;
        let sdp = self.welcome(n, &offer)?;
        let sdp = self.peers[n].link.answer(&sdp)?;
        self.ready(n, &sdp);
        let answer = self.describe(n, "call.answer", &sdp)?;
        let place = self.peers[n].place.clone().context("dispositivo")?;
        let frame = to(json!({"type": "call.accept", "call_id": self.seat.id, "video": self.camera.is_some()}), &place);
        let sent = async {
            let mut frame = frame;
            frame["body"] = json!(self.line.seal_signal(None, &place, &answer)?);
            self.line.ask(frame).await
        };
        sent.await.map_err(|e| anyhow!(tf!("Non riesco a rispondere: {e:#}", "Couldn't answer: {e:#}")))?;
        self.answered = Some(Instant::now());
        for frame in early {
            self.heard(frame)?;
        }
        self.follow().await
    }

    async fn gather(self) -> Result<()> {
        self.line.ask(json!({"type": "group.call.join", "group_id": self.seat.chat, "video": self.seat.video})).await?;
        self.hub().calls.place(self.seat.number, &self.seat.id);
        self.change(|c| (c.stage, c.since) = (Stage::Talking, Some(Instant::now())));
        self.follow().await
    }

    /// Segue la chiamata fino alla fine.
    async fn follow(mut self) -> Result<()> {
        let started = Instant::now();
        loop {
            let mut next = Instant::now() + TICK;
            for number in self.peers.iter().map(|p| p.number).collect::<Vec<_>>() {
                let Some(n) = self.peers.iter().position(|p| p.number == number) else { continue };
                match self.tend(n) {
                    Ok(at) => next = next.min(at),
                    // In un gruppo si perde quella persona, non la chiamata.
                    Err(e) if self.seat.group => {
                        eprintln!("tacitus: chiamata: {e:#}");
                        let place = self.lose(n).place;
                        if let Some(place) = place {
                            let n = self.add(Some(place))?;
                            self.peers[n].wait = Instant::now() + Duration::from_secs(2);
                        }
                    }
                    Err(e) => return Err(e),
                }
            }
            for (at, frame) in std::mem::take(&mut self.later) {
                if at.elapsed() < LATER {
                    self.listen(at, frame)?;
                }
            }
            if !self.seat.group {
                match self.answered {
                    None if started.elapsed() > UNANSWERED => {
                        self.end("timeout");
                        bail!(t!("Nessuna risposta", "No answer"));
                    }
                    Some(at) if at.elapsed() > UNREACHED && !self.peers.iter().any(|p| p.connected) => bail!(t!("La chiamata è caduta: il collegamento non riesce", "The call dropped: couldn't connect")),
                    _ => {}
                }
            }
            if self.over {
                return Ok(());
            }
            tokio::select! {
                ask = self.seat.asks.recv() => match ask {
                    None => bail!(t!("La chiamata è caduta: il collegamento con Tacitus si è interrotto", "The call dropped: the connection to Tacitus was lost")),
                    Some(Ask::HangUp) => return Ok(()),
                    Some(ask) => self.asked(ask)?,
                },
                Some((number, packet)) = self.packets.1.recv() => {
                    if let Some(peer) = self.peers.iter_mut().find(|p| p.number == number) {
                        peer.link.receive(&packet)?;
                    }
                }
                Ok(voice) = self.microphone.recv() => self.speak(&voice)?,
                Ok(frame) = self.seat.frames.recv() => {
                    for peer in self.peers.iter_mut().filter(|_| self.camera.is_some()) {
                        peer.link.film(&frame, false)?;
                    }
                }
                Ok(frame) = self.seat.shots.recv() => {
                    for peer in self.peers.iter_mut().filter(|_| self.screen.is_some()) {
                        peer.link.film(&frame, true)?;
                    }
                }
                () = tokio::time::sleep_until(next.into()) => {}
            }
        }
    }

    fn speak(&mut self, voice: &[i16]) -> Result<()> {
        let quiet = self.muted();
        let frame: Vec<f32> = voice.iter().map(|s| if quiet { 0.0 } else { f32::from(*s) / 32768.0 }).collect();
        let packet = self.voice.encode(&frame)?;
        for peer in &mut self.peers {
            peer.link.speak(&packet, (voice.len() as u32 * (48_000 / RATE)).into())?;
        }
        Ok(())
    }

    fn asked(&mut self, ask: Ask) -> Result<()> {
        match ask {
            Ask::Frame(frame) => self.listen(Instant::now(), frame)?,
            Ask::People(people) => self.people(people)?,
            Ask::Muted => self.announce(),
            Ask::Swap => drop(self.camera.take()),
            Ask::Camera(Some(camera)) => {
                self.camera = Some(camera);
                self.change(|c| c.video = true);
                self.peers.iter_mut().for_each(|p| p.tries = 0);
                self.announce();
            }
            Ask::Camera(None) => {
                self.camera = None;
                calls::dark_again(self.hub(), self.seat.number);
                self.show_film();
                self.announce();
            }
            Ask::Screen(screen) => {
                self.screen = screen;
                let on = self.screen.is_some();
                self.change(|c| c.sharing = on);
                self.peers.iter_mut().for_each(|p| p.tries = 0);
                self.announce();
            }
            Ask::Refresh(who) => {
                let group = self.seat.group;
                let whose = |p: &&mut Peer| p.place.as_ref().is_some_and(|place| [false, true].iter().any(|s| tile(group, place, *s) == who));
                if let Some(peer) = self.peers.iter_mut().find(whose) {
                    peer.link.ask_refresh();
                }
            }
            Ask::Answer { .. } | Ask::HangUp => {}
        }
        Ok(())
    }

    /// Dice a tutti che cosa è acceso e che cosa no.
    fn announce(&self) {
        for n in (0..self.peers.len()).filter(|n| self.peers[*n].known) {
            if let Err(e) = self.signal(n, "media_state", self.state_of(n)) {
                eprintln!("tacitus: stato della chiamata: {e:#}");
            }
        }
    }

    /// Il riquadro del video serve finché qualcuno si mostra.
    fn show_film(&self) {
        let on = self.camera.is_some() || self.peers.iter().any(|p| p.camera || p.screen);
        self.change(|c| c.video = on || (self.seat.video && c.video));
    }

    /// Chi è entrato e chi è uscito. A ogni cambio la chiave avanza: chi esce non sente più, chi entra non sente il prima.
    fn people(&mut self, people: Vec<Place>) -> Result<()> {
        let count = people.len();
        // Gli altri propri dispositivi non hanno una sessione nel gruppo: si contano e basta.
        let others: Vec<Place> = people.into_iter().filter(|p| p.0 != self.line.me.id).collect();
        let gone: Vec<usize> = (0..self.peers.len()).rev().filter(|n| self.peers[*n].place.as_ref().is_some_and(|p| !others.contains(p))).collect();
        let new: Vec<Place> = others.into_iter().filter(|p| !self.peers.iter().any(|peer| peer.place.as_ref() == Some(p))).collect();
        let changed = !gone.is_empty() || !new.is_empty();
        for n in gone {
            self.lose(n);
        }
        if changed && !self.peers.is_empty() {
            (self.secret, self.key) = (ratchet_epoch_secret(&self.secret), (self.key + 1) & 7);
            for n in 0..self.peers.len() {
                let secret = self.secret_for(self.peers[n].place.as_ref())?;
                let told = !self.peers[n].shared || self.signal(n, "media_key", json!({"sframeKey": encode(&secret), "keyId": self.key})).inspect_err(|e| eprintln!("tacitus: chiave della chiamata: {e:#}")).is_ok();
                if told {
                    self.peers[n].link.lock(&secret, self.key)?;
                }
            }
        }
        for place in new {
            self.add(Some(place))?;
        }
        self.change(|c| c.people = count);
        Ok(())
    }

    fn lose(&mut self, n: usize) -> Peer {
        let peer = self.peers.remove(n);
        if let Some(place) = &peer.place {
            for screen in [false, true] {
                let _ = self.pictures.try_send(Seen { who: tile(self.seat.group, place, screen), data: Vec::new(), turn: 0 });
            }
        }
        peer
    }

    /// Un segnale; se non si può ancora leggere, si riprova tra poco.
    fn listen(&mut self, at: Instant, frame: Value) -> Result<()> {
        match self.heard(frame.clone()) {
            Ok(()) => {}
            Err(e) if e.is::<NotYet>() => self.later.push((at, frame)),
            Err(e) if self.seat.group => {
                eprintln!("tacitus: segnale di chiamata: {e:#}");
            }
            Err(e) => return Err(e),
        }
        Ok(())
    }

    fn heard(&mut self, frame: Value) -> Result<()> {
        let place = sender_of(&frame);
        if frame["type"] == "call.ended" {
            return self.ended(&place, frame["reason"].as_str().unwrap_or_default());
        }
        if frame["type"] == "call.accepted" {
            return self.accepted(place, &frame);
        }
        let n = self.peers.iter().position(|p| p.place.as_ref() == Some(&place)).context(NotYet)?;
        let opened = {
            let mut state = self.line.state();
            let opened = self.line.open_signal(&mut state, self.group(), &place, &text(&frame["body"]));
            if let (Err(_), Some(gid)) = (&opened, self.group()) {
                self.line.repair_in_group(&mut state, gid, &place);
            }
            opened
        };
        // Un segnale perso non fa cadere la chiamata: se era importante, l'altro lo ripete.
        let content = match opened {
            Ok(content) => content,
            Err(e) if e.is::<NotYet>() => return Err(e),
            Err(e) => return Ok(eprintln!("tacitus: segnale illeggibile: {e:#}")),
        };
        match content["kind"].as_str().unwrap_or_default().trim_start_matches("call.") {
            "ice" => {
                let way = text(&content["candidate"]["candidate"]);
                let peer = &mut self.peers[n];
                if peer.known { peer.link.candidate(&way) } else if peer.theirs.len() < 64 { peer.theirs.push(way) }
            }
            "media_key" => {
                let key = (secret_in(&content)?, number_in(&content)?);
                let peer = &mut self.peers[n];
                if peer.known { peer.link.unlock(&key.0, key.1)? } else { peer.key = Some(key) }
            }
            "offer" if self.seat.group => self.offered(n, &content, "sdp")?,
            "answer" if self.seat.group => self.replied(n, &content, "sdp")?,
            "media_state" => {
                self.shown(n, &content);
                if content["renegotiateOfferSdp"].is_string() {
                    self.offered(n, &content, "renegotiateOfferSdp")?;
                } else if content["renegotiateAnswerSdp"].is_string() {
                    self.replied(n, &content, "renegotiateAnswerSdp")?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn ended(&mut self, place: &Place, reason: &str) -> Result<()> {
        let peer = self.peers.first().and_then(|p| p.place.clone());
        // Ha chiuso un dispositivo che non è quello con cui si parla.
        if place.0 != self.line.me.id && peer.as_ref().is_some_and(|p| p != place && place.1 != NAMELESS) {
            return Ok(());
        }
        self.over = true;
        match reason {
            "decline" if place.0 != self.line.me.id => bail!(t!("Ha rifiutato la chiamata", "They declined the call")),
            "busy" => bail!(t!("È già in un'altra chiamata", "They're already on another call")),
            "timeout" => bail!(t!("Nessuna risposta", "No answer")),
            _ => Ok(()),
        }
    }

    /// Ha risposto: da qui si sa con quale dispositivo si parla.
    fn accepted(&mut self, place: Place, frame: &Value) -> Result<()> {
        if self.seat.group || place.0 != self.seat.chat {
            return Ok(());
        }
        if self.peers.first().is_none_or(|p| p.place.is_some()) {
            // Ha risposto anche un altro suo dispositivo, ma tardi.
            if self.peers.first().is_some_and(|p| p.place.as_ref() != Some(&place)) {
                self.line.tell(to(json!({"type": "call.hangup", "call_id": self.seat.id, "reason": "hangup"}), &place));
            }
            return Ok(());
        }
        let answer = self.line.open_signal(&mut self.line.state(), None, &place, &text(&frame["body"]))?;
        self.peers[0].place = Some(place);
        let sdp = self.welcome(0, &answer)?;
        self.peers[0].link.accept(&sdp)?;
        self.settle(0)?;
        self.answered = Some(Instant::now());
        self.change(|c| c.stage = Stage::Connecting);
        Ok(())
    }

    /// Verifica una descrizione e ne prende chiave e stato. L'impronta è arrivata cifrata: se non coincide, qualcuno si è messo in mezzo.
    fn welcome(&mut self, n: usize, content: &Value) -> Result<String> {
        let sdp = self.verified(n, content, "sdp")?;
        let (secret, number) = (secret_in(content)?, number_in(content)?);
        let peer = &mut self.peers[n];
        peer.link.unlock(&secret, number)?;
        if content["sframeSupported"] != true {
            peer.link.go_plain();
        }
        self.shown(n, content);
        Ok(sdp)
    }

    fn verified(&mut self, n: usize, content: &Value, field: &str) -> Result<String> {
        let sdp = open_sdp(content[field].as_str().context("manca la descrizione")?)?;
        let print = fingerprints(&sdp);
        let peer = &mut self.peers[n];
        let told = content["dtlsFingerprint"].as_str().unwrap_or(&peer.print);
        if print.is_empty() || print != told || !peer.print.is_empty() && peer.print != print {
            bail!(t!("Chiamata chiusa: non è sicuro chi c'è dall'altra parte", "Call ended: can't be sure who's on the other side"));
        }
        peer.print = print;
        Ok(sdp)
    }

    /// Dopo una descrizione valgono anche le strade e la chiave arrivate prima.
    fn settle(&mut self, n: usize) -> Result<()> {
        let peer = &mut self.peers[n];
        peer.known = true;
        for way in std::mem::take(&mut peer.theirs) {
            peer.link.candidate(&way);
        }
        if let Some((secret, number)) = peer.key.take() {
            peer.link.unlock(&secret, number)?;
        }
        for way in std::mem::take(&mut peer.mine) {
            self.tell_way(n, &way)?;
        }
        Ok(())
    }

    fn ready(&mut self, n: usize, sdp: &str) {
        self.peers[n].line = first_line(sdp);
        self.peers[n].known = true;
        let _ = self.settle(n).inspect_err(|e| eprintln!("tacitus: strade della chiamata: {e:#}"));
    }

    /// Che cosa mostra l'altro: la fotocamera, lo schermo o niente.
    fn shown(&mut self, n: usize, content: &Value) {
        let (video, screen) = (content["video"] == true, content["screenShare"] == true);
        let camera = content["cameraVideo"].as_bool().unwrap_or(video && !screen);
        let group = self.seat.group;
        let peer = &mut self.peers[n];
        for (mine, field) in [(&mut peer.link.camera, "cameraMid"), (&mut peer.link.screen, "screenMid")] {
            if let Some(line) = content[field].as_str() {
                *mine = Some(line.into());
            }
        }
        if !screen {
            peer.link.screen = None;
        }
        let before = (std::mem::replace(&mut peer.camera, camera), std::mem::replace(&mut peer.screen, screen));
        if let Some(place) = peer.place.clone() {
            for (was, is, screen) in [(before.0, camera, false), (before.1, screen, true)] {
                if was && !is {
                    let _ = self.pictures.try_send(Seen { who: tile(group, &place, screen), data: Vec::new(), turn: 0 });
                }
            }
        }
        if before != (camera, screen) {
            self.show_film();
            self.peers[n].link.ask_refresh();
        }
    }

    /// Una sua proposta. Se ne è partita una anche da qui, cede chi non ha la precedenza.
    fn offered(&mut self, n: usize, content: &Value, field: &str) -> Result<()> {
        let number = content["offerSeq"].as_u64().unwrap_or(self.peers[n].seen + 1);
        let place = self.peers[n].place.clone().context("dispositivo")?;
        if number <= self.peers[n].seen {
            // La stessa di prima: la risposta si è persa.
            if let Some(reply) = self.peers[n].reply.clone().filter(|_| number == self.peers[n].seen) {
                self.signal(n, if self.seat.group { "answer" } else { "media_state" }, reply)?;
            }
            return Ok(());
        }
        if self.peers[n].link.waiting() && self.leads(&place) {
            return Ok(());
        }
        let sdp = if field == "sdp" { self.welcome(n, content)? } else { self.verified(n, content, field)? };
        let sdp = self.peers[n].link.answer(&sdp)?;
        (self.peers[n].seen, self.peers[n].offer) = (number, None);
        self.ready(n, &sdp);
        let mut reply = if self.seat.group {
            self.describe(n, "answer", &sdp)?
        } else {
            let mut state = self.state_of(n);
            state["renegotiateAnswerSdp"] = json!(pack_sdp(&sdp));
            state["dtlsFingerprint"] = json!(fingerprints(&sdp));
            state
        };
        reply["offerSeq"] = json!(number);
        self.peers[n].reply = Some(reply.clone());
        self.signal(n, if self.seat.group { "answer" } else { "media_state" }, reply)
    }

    fn replied(&mut self, n: usize, content: &Value, field: &str) -> Result<()> {
        if !self.peers[n].link.waiting() || content["offerSeq"].as_u64().is_some_and(|s| s != self.peers[n].sent) {
            return Ok(());
        }
        let sdp = if field == "sdp" { self.welcome(n, content)? } else { self.verified(n, content, field)? };
        self.peers[n].link.accept(&sdp)?;
        self.peers[n].offer = None;
        self.settle(n)
    }

    /// Una proposta nuova: la prima in un gruppo, o un cambio a chiamata aperta.
    fn propose(&mut self, n: usize, restart: bool) -> Result<()> {
        let Some(sdp) = self.peers[n].link.offer(restart, self.screen.is_some()) else { return Ok(()) };
        let peer = &mut self.peers[n];
        if peer.line.is_empty() {
            peer.line = first_line(&sdp);
        }
        peer.sent += 1;
        peer.offer = Some((sdp, Instant::now(), 0));
        self.repeat(n)
    }

    fn repeat(&mut self, n: usize) -> Result<()> {
        let Some((sdp, at, times)) = &mut self.peers[n].offer else { return Ok(()) };
        (*at, *times) = (Instant::now(), *times + 1);
        let sdp = sdp.clone();
        let (mut signal, kind) = if self.seat.group {
            (self.describe(n, "offer", &sdp)?, "offer")
        } else {
            let mut state = self.state_of(n);
            state["renegotiateOfferSdp"] = json!(pack_sdp(&sdp));
            state["dtlsFingerprint"] = json!(fingerprints(&sdp));
            (state, "media_state")
        };
        signal["offerSeq"] = json!(self.peers[n].sent);
        self.signal(n, kind, signal)
    }

    fn tell_way(&self, n: usize, way: &str) -> Result<()> {
        let candidate = json!({"candidate": way, "sdpMid": self.peers[n].line, "sdpMLineIndex": 0});
        self.signal(n, "ice", json!({"candidate": candidate}))
    }

    /// Manda avanti il collegamento con un dispositivo. Dice quando tornare.
    fn tend(&mut self, n: usize) -> Result<Instant> {
        let next = self.peers[n].link.drive()?;
        for news in self.peers[n].link.take_news() {
            self.learn(n, news)?;
        }
        let Some(place) = self.peers[n].place.clone() else { return Ok(next) };
        let (now, first) = (Instant::now(), self.leads(&place));
        let peer = &self.peers[n];
        let mut done = Ok(());
        if let Some((_, at, times)) = &peer.offer {
            if at.elapsed() > AGAIN * if peer.known { 2 } else { 1 } {
                if *times < 4 || !peer.known {
                    done = self.repeat(n);
                } else {
                    self.peers[n].offer = None;
                    self.peers[n].link.give_up();
                }
            }
        } else if now < peer.wait {
        } else if !peer.known {
            if self.seat.group && (first || peer.since.elapsed() > PATIENCE) {
                done = self.propose(n, false);
            }
        } else if peer.cut.is_some_and(|at| at.elapsed() > CUT * if first { 1 } else { 2 }) {
            if peer.restarts < RESTARTS {
                let peer = &mut self.peers[n];
                (peer.restarts, peer.cut) = (peer.restarts + 1, Some(now));
                done = self.propose(n, true);
            } else if !self.seat.group {
                bail!(t!("La chiamata è caduta: il collegamento si è interrotto", "The call dropped: the connection was lost"));
            }
        } else if peer.connected && peer.tries < 3 && (self.camera.is_some() && !peer.link.can_film() || self.screen.is_some() && !peer.link.can_share()) {
            // La riga del video non c'era, o l'altro non l'aspettava: ci si riaccorda.
            self.peers[n].tries += 1;
            done = self.propose(n, false);
        }
        if let Err(e) = done {
            if !e.is::<NotYet>() {
                return Err(e);
            }
            // La sessione cifrata nel gruppo si sta ancora aprendo.
            self.peers[n].wait = now + Duration::from_secs(1);
        }
        Ok(next)
    }

    /// A qualcuno serve un'immagine completa.
    fn refresh(&self, screen: bool) {
        match (&self.camera, &self.screen) {
            (_, Some(mine)) if screen => mine.refresh(),
            (Some(mine), _) if !screen => mine.refresh(),
            _ => {}
        }
    }

    fn learn(&mut self, n: usize, news: News) -> Result<()> {
        match news {
            News::Candidate(way) if self.peers[n].known => self.tell_way(n, &way)?,
            News::Candidate(way) => self.peers[n].mine.push(way),
            News::Connected => {
                self.peers[n].connected = true;
                self.peers[n].link.ask_refresh();
                if !self.seat.group {
                    self.change(|c| (c.stage, c.since) = (Stage::Talking, Some(c.since.unwrap_or_else(Instant::now))));
                }
                self.refresh(false);
                self.refresh(true);
            }
            News::Cut => self.peers[n].cut = Some(Instant::now()),
            News::Back => (self.peers[n].cut, self.peers[n].restarts) = (None, 0),
            News::Refresh { screen } => self.refresh(screen),
            News::Voice(packet) => {
                if let (Some(sound), Some(place)) = (&self.sound, &self.peers[n].place) {
                    let volume = self.line.hub.calls.volume(&place.0);
                    calls::hear(&mut self.readers, sound, place_key(place), &packet, volume);
                }
            }
            News::Picture { screen, data, turn } => {
                let peer = &self.peers[n];
                if let Some(place) = peer.place.as_ref().filter(|_| if screen { peer.screen } else { peer.camera }) {
                    let _ = self.pictures.try_send(Seen { who: tile(self.seat.group, place, screen), data, turn });
                }
            }
        }
        Ok(())
    }
}

/// Il nome della prima riga di una descrizione: le strade si riferiscono a quella.
fn first_line(sdp: &str) -> String {
    sdp.lines().find_map(|l| l.trim().strip_prefix("a=mid:")).unwrap_or("0").to_string()
}

fn secret_in(content: &Value) -> Result<[u8; 32]> {
    decode(&content["sframeKey"])?.try_into().map_err(|_| anyhow!("chiave della chiamata non valida"))
}

fn number_in(content: &Value) -> Result<u8> {
    content["keyId"].as_u64().filter(|n| *n < 8).map(|n| n as u8).context("numero della chiave non valido")
}
