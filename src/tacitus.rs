//! Tacitus: chat cifrate da persona a persona, su un server scelto da chi lo usa.
//! La cifratura è quella ufficiale di `tacitus-protocol`; qui ci sono il collegamento e la conservazione delle chiavi.

mod calls;
mod consent;
mod content;
mod devices;
mod files;
mod groups;
mod pairing;
mod personal;
mod portraits;
mod relay;
mod rtc;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use base64::prelude::BASE64_URL_SAFE_NO_PAD as B64;
use futures_util::{SinkExt, StreamExt};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use tacitus_protocol as wire;
use tacitus_protocol::{HybridSigningKey, IdentityDocument, PeerSession};
use tokio::sync::{mpsc, oneshot, watch};
use tokio_websockets::{ClientBuilder, Limits, Message};

use crate::actions::{Action, safe_name};
use crate::hub::{Consent, Hub, Notice, Status};
use crate::pulse;
use crate::queue::{self, Carried, Letter, Refused};
use crate::store::{self, Kind, ME, Msg, PollOption, Store, delivery, role};
use crate::telegram::{Command, ask};
use content::{Body, Item};
use devices::{Heard, News};
pub use consent::{asks, consent};
pub use personal::NOTES;

/// Il server pubblico, già scritto nel campo: chi ne usa un altro lo cambia.
pub const SERVER: &str = "tacitus.ethos-adamas.it";
/// Quanto si aspetta una risposta del server.
const ANSWER: Duration = Duration::from_secs(20);
const BEAT: Duration = Duration::from_secs(25);
/// Una stretta di mano rimasta a metà si ricomincia.
const STALLED: Duration = Duration::from_secs(10);
/// Chi ha una versione vecchia di Tacitus non dice quale dispositivo usa.
const NAMELESS: &str = "legacy";
const FEATURES: [&str; 5] = ["reconnect_receipt", "groups", "offline_delivery", "group_roles", "async_attachments"];
/// Il server accetta le ricevute dei contatti a gruppi di otto.
const RECEIPTS: usize = 8;

/// Una persona e uno dei suoi dispositivi.
type Place = (String, String);

/// Un errore che non passa riprovando: il collegamento si ferma e lo spiega.
#[derive(Debug)]
struct Final(String);

impl std::fmt::Display for Final {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Final {}

/// Tolto dall'elenco dei dispositivi. Le chiavi restano finché non si sceglie di ricollegarlo: il server può sbagliare.
#[derive(Debug)]
struct Removed;

impl std::fmt::Display for Removed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(t!("Questo dispositivo è stato rimosso da Tacitus", "This device was removed from Tacitus"))
    }
}

impl std::error::Error for Removed {}

/// Vero se l'identità è arrivata da un altro dispositivo: toglierla da qui non la cancella.
pub fn lives_elsewhere(store: &Store, account: &str) -> bool {
    let keys = kept(store, account, "me").ok().and_then(|mut k| k.pop()).and_then(|(_, keys)| serde_json::from_str::<Keys>(&keys).ok());
    keys.is_some_and(|keys| !keys.pkcs8.is_empty())
}

/// Dimentica identità, contatti e sessioni, non i messaggi: poi si ricomincia dal collegamento.
pub fn start_over(store: &Store, account: &str) -> Result<()> {
    store.batch(|c| c.execute("DELETE FROM tacitus WHERE account=?1", [account]).map(drop))
}

/// Il no del server, con il suo codice.
#[derive(Debug)]
struct Denied(String);

impl Denied {
    fn passing(&self) -> bool {
        matches!(self.0.as_str(), "offline_queue_full" | "rate_limited" | "server_busy" | "server_unavailable")
    }
}

impl std::fmt::Display for Denied {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self.0.as_str() {
            "contact_unavailable" => t!("questa persona non è disponibile", "this person isn't available"),
            "group_dissolved" => t!("il gruppo è stato eliminato", "the group was deleted"),
            "group_member_revoked" => t!("non fai più parte del gruppo", "you're no longer in the group"),
            "group_unavailable" => t!("il gruppo non è disponibile", "the group isn't available"),
            "offline_queue_full" => t!("troppi messaggi in attesa per questa persona", "too many messages waiting for this person"),
            "rate_limited" => t!("troppe richieste, riprova tra qualche minuto", "too many requests, try again in a few minutes"),
            "too_many_contacts" => t!("hai troppe richieste in attesa: annullane una", "too many pending requests: cancel one"),
            "too_many_groups" => t!("hai raggiunto il limite di gruppi", "you've reached the group limit"),
            "payload_too_large" => t!("il messaggio è troppo grande", "the message is too large"),
            "server_busy" | "server_unavailable" => t!("il server è occupato", "the server is busy"),
            code => return write!(f, "{} ({code})", t!("il server ha rifiutato", "the server refused")),
        })
    }
}

impl std::error::Error for Denied {}

/// Non c'è ancora una sessione cifrata con quella persona: il messaggio aspetta.
#[derive(Debug)]
struct NotYet;

impl std::fmt::Display for NotYet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(t!("si potrà quando l'altra persona si collega", "this will work once the other person connects"))
    }
}

impl std::error::Error for NotYet {}

fn encode(bytes: &[u8]) -> String {
    B64.encode(bytes)
}

fn decode(value: &Value) -> Result<Vec<u8>> {
    Ok(B64.decode(value.as_str().unwrap_or_default())?)
}

fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_string()
}

fn texts(value: &Value) -> Vec<String> {
    value.as_array().map(|list| list.iter().map(text).filter(|t| !t.is_empty()).collect()).unwrap_or_default()
}

fn random<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).map_err(|e| anyhow!("{e}"))?;
    Ok(bytes)
}

/// Il numero di un messaggio, uguale per tutti quelli che lo ricevono.
pub fn message_id() -> String {
    random::<16>().map(|bytes| encode(&bytes)).unwrap_or_default()
}

/// Il numero da dare a ciò che si sta per mandare. Quello di foto e file sta anche dentro il messaggio, in una forma sua.
pub fn number_for(action: &Action) -> String {
    match action {
        Action::File { .. } | Action::Sticker { .. } | Action::NewSticker { .. } => uuid().unwrap_or_default(),
        _ => message_id(),
    }
}

/// Gli avvisi scritti da Piuma stanno solo qui: gli altri non saprebbero a che cosa si risponde.
fn shared(id: &str) -> bool {
    !id.starts_with("ingresso-")
}

fn uuid() -> Result<String> {
    let mut b = random::<16>()?;
    b[6] = b[6] & 0x0f | 0x40;
    b[8] = b[8] & 0x3f | 0x80;
    let hex: String = b.iter().map(|b| format!("{b:02x}")).collect();
    Ok(format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..]))
}

fn now_ms() -> u64 {
    jiff::Timestamp::now().as_millisecond().max(0) as u64
}

fn now() -> i64 {
    jiff::Timestamp::now().as_second()
}

// Le chiavi, le sessioni e i contatti di un account stanno in una sola tabella.

fn keep(c: &Connection, account: &str, kind: &str, id: &str, value: &str) -> rusqlite::Result<()> {
    c.prepare_cached("INSERT OR REPLACE INTO tacitus(account, kind, id, value) VALUES(?1,?2,?3,?4)")?.execute([account, kind, id, value]).map(drop)
}

fn forget(c: &Connection, account: &str, kind: &str, id: &str) -> rusqlite::Result<()> {
    c.prepare_cached("DELETE FROM tacitus WHERE account=?1 AND kind=?2 AND id=?3")?.execute([account, kind, id]).map(drop)
}

fn kept(store: &Store, account: &str, kind: &str) -> Result<Vec<(String, String)>> {
    store.read("SELECT id, value FROM tacitus WHERE account=?1 AND kind=?2", [account, kind], |r| Ok((r.get(0)?, r.get(1)?)))
}

fn place_key(place: &Place) -> String {
    format!("{}/{}", place.0, place.1)
}

fn place_of(key: &str) -> Option<Place> {
    key.split_once('/').map(|(who, device)| (who.into(), device.into()))
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Keys {
    server: String,
    nickname: String,
    /// Il nome di quando l'identità è nata: l'identificativo dipende da questo.
    born: String,
    p256: String,
    mldsa: String,
    device: String,
    /// La chiave nella confezione del browser: serve per parlare con gli altri propri dispositivi. Vuota se l'identità è nata qui.
    #[serde(default)]
    pkcs8: String,
}

struct Me {
    server: String,
    /// Può cambiare da un altro dispositivo.
    nickname: Mutex<String>,
    born: String,
    device: String,
    id: String,
    public: Vec<u8>,
    pkcs8: Vec<u8>,
    key: HybridSigningKey,
}

impl Me {
    fn new(keys: &Keys) -> Result<Self> {
        let secret = |value: &str| -> Result<[u8; 32]> { B64.decode(value)?.try_into().map_err(|_| anyhow!(t!("chiave rovinata", "damaged key"))) };
        let key = HybridSigningKey::from_parts(secret(&keys.p256)?, secret(&keys.mldsa)?)?;
        let public = key.public_key()?;
        let id = wire::format_tacitus_id(IdentityDocument::new(&keys.born, public.clone())?.id());
        Ok(Self { server: keys.server.clone(), nickname: Mutex::new(keys.nickname.clone()), born: keys.born.clone(), device: keys.device.clone(), id, public, pkcs8: B64.decode(&keys.pkcs8)?, key })
    }

    fn nickname(&self) -> String {
        self.nickname.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    fn rename(&self, nickname: &str) {
        *self.nickname.lock().unwrap_or_else(|p| p.into_inner()) = nickname.into();
    }

    fn document(&self) -> Result<IdentityDocument> {
        Ok(IdentityDocument::new(&self.born, self.public.clone())?)
    }

    fn sign(&self, payload: &[u8]) -> Result<Vec<u8>> {
        Ok(self.key.sign_with_domain(&[], payload)?)
    }

    /// Se due persone si salutano insieme, vale il saluto di una sola.
    fn leads(&self, who: &str) -> bool {
        self.id.as_str() < who
    }
}

/// "tacitus.example.com" diventa "https://tacitus.example.com". Senza cifratura si accetta solo questo computer.
pub fn server_address(given: &str) -> Option<String> {
    let given = given.trim().trim_end_matches('/');
    let (scheme, rest) = given.split_once("://").unwrap_or(("https", given));
    let host = rest.split(['/', '#', '?']).next().unwrap_or_default();
    let name = host.rsplit_once(':').map_or(host, |(name, _)| name);
    let here = matches!(name, "localhost" | "127.0.0.1");
    let good = !name.is_empty() && host.chars().all(|c| c.is_ascii_alphanumeric() || ".-:".contains(c)) && (here || name.contains('.'));
    match scheme {
        "https" | "wss" if good => Some(format!("https://{host}")),
        "http" | "ws" if good && here => Some(format!("http://{host}")),
        _ => None,
    }
}

/// Il link con cui chi usa lo stesso server può aggiungere questa persona.
pub fn invite_link(store: &Store, account: &str, id: &str) -> Option<String> {
    let (_, keys) = kept(store, account, "me").ok()?.pop()?;
    let keys: Keys = serde_json::from_str(&keys).ok()?;
    Some(format!("{}/#add={id}", keys.server))
}

/// L'identificativo, da solo o dentro un link da condividere.
pub fn person_id(given: &str) -> Option<String> {
    let given = given.trim();
    let id = given.split_once("#add=").map_or(given, |(_, id)| id);
    let id = id.split(['&', '#', '?', ' ']).next().unwrap_or_default();
    wire::parse_tacitus_id(id).ok().map(|raw| wire::format_tacitus_id(&raw))
}

fn raw(id: &str) -> Result<[u8; 16]> {
    wire::parse_tacitus_id(id).map_err(|_| anyhow!(Refused(t!("ID Tacitus non valido", "invalid Tacitus ID").into())))
}

type Socket = tokio_websockets::WebSocketStream<tokio_websockets::MaybeTlsStream<tokio::net::TcpStream>>;

/// Apre il collegamento e aspetta la domanda con cui il server verifica chi si presenta.
async fn dial(server: &str) -> Result<(Socket, Value)> {
    // In Piuma ci sono due librerie per la cifratura del collegamento: senza una scelta esplicita rustls si ferma.
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let origin = server.parse().context(t!("indirizzo non valido", "invalid address"))?;
    let builder = ClientBuilder::new()
        .uri(&format!("ws{}/ws", server.trim_start_matches("http")))?
        .limits(Limits::default().max_payload_len(Some(1 << 20)))
        .add_header(ureq::http::header::ORIGIN, origin)?;
    tokio::time::timeout(ANSWER, async {
        let (mut socket, _) = builder.connect().await?;
        loop {
            let message = socket.next().await.context(t!("il server ha chiuso il collegamento", "the server closed the connection"))??;
            let Some(frame) = message.as_text().and_then(|t| serde_json::from_str::<Value>(t).ok()) else { continue };
            if frame["type"] != "auth.challenge" {
                bail!(t!("questo non sembra un server Tacitus", "this doesn't look like a Tacitus server"));
            }
            return Ok((socket, frame));
        }
    })
    .await
    .context(t!("il server non risponde", "the server isn't answering"))?
}

/// Una domanda con due strade: la risposta scritta, oppure `None` se si sceglie l'altra.
async fn choose(hub: &Hub, account: &str, status: Status, commands: &mut mpsc::UnboundedReceiver<Command>) -> Result<Option<String>> {
    hub.set_status(account, status);
    loop {
        match commands.recv().await.context(t!("accesso annullato", "sign-in cancelled"))? {
            Command::Input(text) if !text.trim().is_empty() => return Ok(Some(text.trim().into())),
            Command::OtherWay => return Ok(None),
            _ => {}
        }
    }
}

/// Le chiavi dell'account. La prima volta si chiede il server, poi l'identità nasce qui o arriva da un altro dispositivo.
async fn identity(hub: &Hub, account: &str, commands: &mut mpsc::UnboundedReceiver<Command>) -> Result<Me> {
    if let Some((_, keys)) = kept(&hub.store, account, "me")?.into_iter().next() {
        return Me::new(&serde_json::from_str(&keys)?);
    }
    let mut linking = pairing::pending(hub, account);
    let server = match &linking {
        Some(server) => server.clone(),
        None => loop {
            let given = ask(hub, account, Status::NeedServer, commands).await?;
            let Some(server) = server_address(&given) else {
                hub.notify(Notice::Failed(t!("Indirizzo del server non valido", "Invalid server address").into()));
                continue;
            };
            match dial(&server).await {
                Ok(_) => break server,
                Err(e) => hub.notify(Notice::Failed(tf!("Server non raggiungibile: {e:#}", "Couldn't reach the server: {e:#}"))),
            }
        },
    };
    let keys = loop {
        if linking.take().is_none() {
            match choose(hub, account, Status::NeedName, commands).await? {
                Some(name) => match wire::normalize_nickname(&name) {
                    Ok(name) => break new_identity(server, name)?,
                    Err(_) => {
                        hub.notify(Notice::Failed(t!("Da 3 a 24 lettere minuscole, numeri o _", "3 to 24 lowercase letters, numbers or _").into()));
                        continue;
                    }
                },
                None => {}
            }
        }
        if let Some(keys) = pairing::link(hub, account, &server, commands).await? {
            break keys;
        }
    };
    let me = Me::new(&keys)?;
    let packed = serde_json::to_string(&keys)?;
    hub.store.batch(|c| {
        keep(c, account, "me", "", &packed)?;
        forget(c, account, "pairing", "")
    })?;
    hub.store.set_setting(&format!("me {account}"), &me.id)?;
    Ok(me)
}

fn new_identity(server: String, nickname: String) -> Result<Keys> {
    let key = HybridSigningKey::generate()?;
    Ok(Keys {
        server,
        born: nickname.clone(),
        nickname,
        p256: encode(key.p256_secret()),
        mldsa: encode(key.mldsa_seed()),
        device: wire::generate_device_id()?,
        pkcs8: String::new(),
    })
}

pub async fn run(hub: Arc<Hub>, account: String, mut commands: mpsc::UnboundedReceiver<Command>) {
    let me = match identity(&hub, &account, &mut commands).await {
        Ok(me) => Arc::new(me),
        Err(e) => return hub.set_status(&account, Status::Error(format!("{e:#}"))),
    };
    let mut pulse = pulse::listen();
    let mut pause = Duration::from_secs(1);
    loop {
        hub.set_status(&account, Status::Connecting);
        let mut reached = false;
        let Err(e) = connect(&hub, &account, &me, &mut commands, &mut pulse, &mut reached).await else { return };
        hub.forget_online(&account);
        if e.is::<Removed>() {
            return hub.set_status(&account, Status::LoggedOut);
        }
        if e.is::<Final>() {
            return hub.set_status(&account, Status::Error(format!("{e:#}")));
        }
        eprintln!("tacitus: collegamento perso, riprovo: {e:#}");
        hub.set_status(&account, Status::Connecting);
        if reached {
            pause = Duration::from_secs(1);
        }
        tokio::select! {
            _ = tokio::time::sleep(pause) => pause = (pause * 2).min(Duration::from_secs(30)),
            _ = pulse.changed() => pause = Duration::from_secs(1),
        }
    }
}

async fn connect(
    hub: &Arc<Hub>,
    account: &str,
    me: &Arc<Me>,
    commands: &mut mpsc::UnboundedReceiver<Command>,
    pulse: &mut watch::Receiver<u64>,
    reached: &mut bool,
) -> Result<()> {
    let (socket, challenge) = dial(&me.server).await?;
    let (mut sink, mut stream) = socket.split();
    let (out, mut outgoing) = mpsc::unbounded_channel::<Message>();
    let line = Arc::new(Line::new(hub, account, me, out)?);
    let _calls = calls::Cable(line.clone());
    // Finiscono con questo collegamento: al prossimo la coda riparte da dove era rimasta.
    let mut tasks = tokio::task::JoinSet::new();
    tasks.spawn(async move {
        while let Some(message) = outgoing.recv().await {
            if sink.send(message).await.is_err() {
                return;
            }
        }
    });
    line.present(&challenge)?;
    hub.save(account, line.recall_consents());
    for who in &line.state().blocked {
        hub.update_live(account, who, |live| live.blocked = true);
    }
    pulse.mark_unchanged();
    let mut beat = tokio::time::interval(BEAT);
    let mut mending = tokio::time::interval(STALLED / 2);
    // Entro quando deve farsi sentire il server: all'inizio, e dopo un risveglio, si aspetta poco.
    let mut deadline = tokio::time::Instant::now() + ANSWER;
    loop {
        tokio::select! {
            got = stream.next() => {
                let message = got.context(t!("il server ha chiuso il collegamento", "the server closed the connection"))??;
                deadline = tokio::time::Instant::now() + BEAT * 2 + ANSWER;
                if let Some((code, why)) = message.as_close() {
                    if u16::from(code) == 4001 {
                        bail!(Removed);
                    }
                    if why == "session replaced" {
                        bail!(Final(t!("La stessa identità è collegata altrove", "The same identity is connected elsewhere").into()));
                    }
                    bail!("{} {why}", u16::from(code));
                }
                let Some(frame) = message.as_text().and_then(|t| serde_json::from_str::<Value>(t).ok()) else { continue };
                line.take(&frame)?;
                line.share_heard();
                if let Some(ring) = line.take_ring() {
                    tokio::spawn(calls::incoming(line.clone(), ring));
                }
                for gid in line.take_due() {
                    let line = line.clone();
                    tasks.spawn(async move { line.repay(&gid).await });
                }
                let (new, gone) = line.to_settle();
                gone.iter().for_each(|gid| line.lose_group(gid));
                for gid in new {
                    let joining = line.clone();
                    tasks.spawn(async move { joining.join_group(&gid).await });
                }
                match frame["type"].as_str() {
                    Some("auth.ready") => {
                        *reached = true;
                        let joining = line.clone();
                        tasks.spawn(async move { joining.join_groups().await });
                    }
                    Some("queue.drained") => {
                        line.open_notes();
                        hub.set_status(account, Status::Online);
                        for bulky in [false, true] {
                            tasks.spawn(queue::run(hub.clone(), account.to_string(), line.clone(), bulky));
                        }
                        queue::renew(hub, account);
                    }
                    _ => {}
                }
            },
            command = commands.recv() => match command {
                // L'account è stato tolto: da qui in poi non si scrive più niente in archivio.
                Some(Command::Act(Action::Logout)) => return Ok(()),
                Some(Command::Act(action)) => {
                    let line = line.clone();
                    tokio::spawn(async move {
                        match action {
                            Action::Asked { ticket, action } => line.hub.hear(ticket, line.execute(*action)).await,
                            action => line.execute(action).await,
                        }
                    });
                }
                Some(_) => {}
                None => return Ok(()),
            },
            _ = beat.tick() => line.beat(),
            _ = mending.tick() => {
                line.mend();
                for gid in line.take_due() {
                    let line = line.clone();
                    tasks.spawn(async move { line.repay(&gid).await });
                }
            }
            woken = pulse.changed() => {
                woken?;
                line.beat();
                deadline = tokio::time::Instant::now() + Duration::from_secs(8);
            }
            _ = tokio::time::sleep_until(deadline) => bail!(t!("il server non risponde", "the server isn't answering")),
        }
    }
}

/// La firma con cui un contatto prova al server che ci si conosce già.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct Receipt {
    nickname: String,
    public_key: String,
    signature: String,
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
struct Contact {
    active: bool,
    features: Vec<String>,
    receipt: Option<Receipt>,
    #[serde(skip)]
    online: bool,
    #[serde(skip)]
    devices: Vec<String>,
}

impl Contact {
    fn can(&self, feature: &str) -> bool {
        self.features.iter().any(|f| f == feature)
    }
}

#[derive(Default)]
struct State {
    token: String,
    /// Finché il server consegna gli arretrati non si avvisa e non si apre nessuna sessione.
    drained: bool,
    early: Vec<Value>,
    contacts: HashMap<String, Contact>,
    blocked: HashSet<String>,
    sessions: HashMap<Place, PeerSession>,
    /// Quando è partito l'ultimo saluto a ciascuno.
    greeted: HashMap<Place, Instant>,
    groups: HashMap<String, groups::Group>,
    devices: devices::Devices,
    answers: HashMap<String, oneshot::Sender<Result<Value, Denied>>>,
    calls: calls::Board,
}

/// Un collegamento riuscito, con tutto ciò che serve a cifrare.
struct Line {
    hub: Arc<Hub>,
    account: String,
    me: Arc<Me>,
    out: mpsc::UnboundedSender<Message>,
    state: Mutex<State>,
    heard: Mutex<Vec<Heard>>,
    /// Gruppi in cui qualcuno ha appena avuto la chiave, e forse gli manca qualche messaggio.
    due: Mutex<BTreeSet<String>>,
    repaying: tokio::sync::Mutex<()>,
}

/// Il saluto a un dispositivo con cui non c'è ancora una sessione.
fn greet(me: &Me, sessions: &mut HashMap<Place, PeerSession>, place: &Place) -> Result<Option<String>> {
    let mut session = PeerSession::initiator(me.document()?, &raw(&place.0)?)?;
    let hello = session.take_outbound();
    sessions.insert(place.clone(), session);
    Ok(hello)
}

/// Porta avanti una stretta di mano: ciò che va risposto, e se adesso la sessione è pronta.
fn shake(me: &Me, sessions: &mut HashMap<Place, PeerSession>, place: &Place, body: &str) -> Result<(Option<String>, bool)> {
    let offer = serde_json::from_str::<Value>(body)?["type"] == "offer";
    let waiting = sessions.get(place).is_some_and(|s| !s.is_ready());
    if offer {
        if waiting && me.leads(&place.0) {
            return Ok((None, false));
        }
        sessions.insert(place.clone(), PeerSession::responder(me.document()?, &raw(&place.0)?, body)?);
    } else if !waiting {
        // Una risposta a un saluto già superato.
        return Ok((None, false));
    }
    let Some(session) = sessions.get_mut(place) else { return Ok((None, false)) };
    if !offer {
        session.receive_handshake(body)?;
    }
    if let Some(payload) = session.signature_payload() {
        session.complete_signature(&me.sign(&payload)?)?;
    }
    Ok((session.take_outbound(), session.is_ready()))
}

fn seal(session: &mut PeerSession, body: &Body, at: u64, id: &str) -> Result<String> {
    Ok(match body {
        Body::Text(text) => session.encrypt_with_id(text, at, id)?,
        Body::Content(content) => session.encrypt_content_with_id(content, at, id)?,
    })
}

impl Line {
    fn new(hub: &Arc<Hub>, account: &str, me: &Arc<Me>, out: mpsc::UnboundedSender<Message>) -> Result<Self> {
        let store = &hub.store;
        let mut state = State::default();
        for (id, value) in kept(store, account, "contact")? {
            state.contacts.insert(id, serde_json::from_str(&value)?);
        }
        state.blocked = kept(store, account, "blocked")?.into_iter().map(|(id, _)| id).collect();
        for (key, value) in kept(store, account, "session")? {
            let Some(place) = place_of(&key) else { continue };
            match PeerSession::import_state_json(me.document()?, &raw(&place.0)?, &value) {
                Ok(session) => {
                    state.sessions.insert(place, session);
                }
                Err(e) => eprintln!("tacitus: sessione illeggibile: {e}"),
            }
        }
        state.groups = groups::load(store, account, me)?;
        state.devices = devices::load(store, account, me)?;
        Ok(Self { hub: hub.clone(), account: account.into(), me: me.clone(), out, state: Mutex::new(state), heard: Mutex::default(), due: Mutex::default(), repaying: Default::default() })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn beat(&self) {
        let _ = self.out.send(Message::ping(""));
    }

    fn put(&self, mut frame: Value) {
        frame["v"] = json!(5);
        let _ = self.out.send(Message::text(frame.to_string()));
    }

    /// Manda senza aspettare la risposta.
    fn tell(&self, mut frame: Value) {
        frame["request_id"] = json!(uuid().unwrap_or_default());
        self.put(frame);
    }

    async fn ask(&self, mut frame: Value) -> Result<Value> {
        let id = uuid()?;
        let (tell, told) = oneshot::channel();
        self.state().answers.insert(id.clone(), tell);
        frame["request_id"] = json!(id);
        self.put(frame);
        let answer = tokio::time::timeout(ANSWER, told).await;
        self.state().answers.remove(&id);
        Ok(answer.context(t!("il server non risponde", "the server isn't answering"))???)
    }

    /// Due persone che si accettano: il server lo annuncia a tutte e due e non dà altra risposta.
    async fn ask_to_meet(&self, who: &str, frame: Value) -> Result<()> {
        let (tell, met) = oneshot::channel();
        self.state().answers.insert(who.into(), tell);
        let done = tokio::select! {
            answer = self.ask(frame) => answer.map(drop),
            _ = met => Ok(()),
        };
        self.state().answers.retain(|_, tell| !tell.is_closed());
        done
    }

    /// Risponde alla domanda del server, e gli dice chi si è bloccato e chi si conosce già.
    fn present(&self, challenge: &Value) -> Result<()> {
        let me = &self.me;
        let payload = wire::authentication_payload(&me.document()?, &decode(&challenge["nonce"])?)?;
        self.put(json!({
            "type": "auth.respond", "nickname": me.nickname(), "identity_nickname": me.born, "public_key": encode(&me.public),
            "signature": encode(&me.sign(&payload)?), "features": FEATURES, "device_id": me.device, "label": "Piuma", "tacitus_id": me.id,
        }));
        let state = self.state();
        self.put(json!({"type": "contact.blocks.sync", "tacitus_ids": state.blocked}));
        Ok(())
    }

    fn save(&self, work: impl FnOnce(&Connection) -> rusqlite::Result<()>) {
        self.hub.save(&self.account, self.hub.store.batch(work));
    }

    fn keep_contact(&self, c: &Connection, id: &str, contact: &Contact) -> rusqlite::Result<()> {
        keep(c, &self.account, "contact", id, &serde_json::to_string(contact).unwrap_or_default())
    }

    /// Un messaggio del server. L'errore chiude il collegamento: quelli su una sola chat si annotano e basta.
    fn take(&self, frame: &Value) -> Result<()> {
        let kind = frame["type"].as_str().unwrap_or_default();
        let waiting = frame["request_id"].as_str().and_then(|id| self.state().answers.remove(id));
        let done = self.sort(kind, frame);
        // Chi aspettava la risposta riparte quando il messaggio è già stato messo a posto.
        if let Some(waiting) = waiting {
            let _ = waiting.send(if kind == "error" { Err(Denied(text(&frame["code"]))) } else { Ok(frame.clone()) });
        }
        done
    }

    fn sort(&self, kind: &str, frame: &Value) -> Result<()> {
        match kind {
            "auth.ready" => self.welcomed(frame),
            "error" => {
                let code = text(&frame["code"]);
                if code == "device_revoked" {
                    bail!(Removed);
                }
                if matches!(code.as_str(), "authentication_failed" | "identity_collision") {
                    bail!(Final(tf!("Il server non accetta questa identità ({code})", "The server doesn't accept this identity ({code})")));
                }
                eprintln!("tacitus: {code}");
            }
            _ => {
                let done = if kind.starts_with("group.") { self.group_frame(kind, frame) } else if kind.starts_with("device.") { self.device_frame(kind, frame) } else { self.frame(kind, frame) };
                if let Err(e) = done {
                    eprintln!("tacitus: {kind}: {e:#}");
                }
            }
        }
        Ok(())
    }

    fn welcomed(&self, frame: &Value) {
        let mut state = self.state();
        state.token = text(&frame["media_token"]);
        state.calls.servers = relay::listed(&frame["ice_servers"]);
        // Chi è stato bloccato da un altro dispositivo lo è anche qui.
        for who in texts(&frame["blocked_ids"]) {
            if raw(&who).is_ok() && !state.blocked.contains(&who) && let Err(e) = self.shut_out(&mut state, &who, true) {
                eprintln!("tacitus: blocco: {e:#}");
            }
        }
        let receipts: Vec<Value> = state
            .contacts
            .iter()
            .filter(|(id, contact)| contact.active && !state.blocked.contains(*id))
            .filter_map(|(id, contact)| contact.receipt.as_ref().map(|r| json!({"tacitus_id": id, "nickname": r.nickname, "public_key": r.public_key, "signature": r.signature})))
            .collect();
        drop(state);
        for some in receipts.chunks(RECEIPTS) {
            self.tell(json!({"type": "contact.reconnect.sync", "contacts": some}));
        }
        self.tell(json!({"type": "device.list"}));
    }

    fn frame(&self, kind: &str, frame: &Value) -> Result<()> {
        let account = self.account.as_str();
        let who = text(&frame["tacitus_id"]);
        let mut state = self.state();
        let state = &mut *state;
        match kind {
            "queue.drained" => {
                state.drained = true;
                for hello in std::mem::take(&mut state.early) {
                    if let Err(e) = self.handshake(state, &hello) {
                        eprintln!("tacitus: saluto arretrato: {e:#}");
                    }
                }
                for who in state.contacts.keys().cloned().collect::<Vec<_>>() {
                    self.meet(state, &who);
                }
            }
            "contact.request.received" => {
                let (nickname, new) = (text(&frame["nickname"]), !self.hub.store.has_chat(account, &who));
                self.save(|c| {
                    store::put_name(c, account, &who, &nickname, 1)?;
                    store::put_chat(c, account, &who, Some(&nickname), if new { now() } else { 0 }, new.then_some(1))?;
                    store::put_role(c, account, &who, role::TACITUS_REQUEST, "")
                });
                if state.drained && new {
                    self.hub.incoming(account, &who, "", now(), "", t!("Vuole scriverti su Tacitus", "Wants to message you on Tacitus"));
                }
            }
            "contact.request.removed" => self.drop_request(&who),
            "contact.matched" => {
                let nickname = text(&frame["nickname"]);
                let contact = state.contacts.entry(who.clone()).or_default();
                contact.active = true;
                contact.features = texts(&frame["peer_features"]);
                contact.online = frame["online"] == true;
                contact.devices = texts(&frame["devices"]);
                let known = self.hub.store.chat(account, &who);
                // Una richiesta accettata diventa una chat vera.
                let fresh = known.as_ref().is_none_or(|c| c.role != role::PLAIN) && !state.devices.catching_up(&self.me);
                self.save(|c| {
                    self.keep_contact(c, &who, contact)?;
                    store::put_name(c, account, &who, &nickname, 1)?;
                    let title = (!self.hub_named(c, &who)).then_some(nickname.as_str());
                    // La richiesta contava come da leggere: accettata, anche altrove, non conta più.
                    let settled = known.as_ref().is_some_and(|c| c.role == role::TACITUS_REQUEST).then_some(0);
                    store::put_chat(c, account, &who, title, if fresh { now() } else { 0 }, settled)?;
                    store::put_role(c, account, &who, role::PLAIN, "")
                });
                let online = contact.online;
                self.hub.update_live(account, &who, |live| (live.online, live.contact) = (online, true));
                self.meet(state, &who);
                if let Some(met) = state.answers.remove(&who) {
                    let _ = met.send(Ok(Value::Null));
                }
            }
            "contact.state" | "contact.removed" => {
                let active = frame["active"] == true;
                if let Some(contact) = state.contacts.get_mut(&who) {
                    contact.active = active;
                    self.save(|c| self.keep_contact(c, &who, contact));
                }
                if !active {
                    self.hub.update_live(account, &who, |live| (live.online, live.contact) = (false, false));
                }
            }
            "contact.nickname.updated" => {
                let nickname = text(&frame["nickname"]);
                self.save(|c| {
                    store::put_name(c, account, &who, &nickname, 1)?;
                    if self.hub_named(c, &who) { Ok(()) } else { store::put_chat(c, account, &who, Some(&nickname), 0, None) }
                });
            }
            "presence.changed" => {
                let online = frame["online"] == true;
                if let Some(contact) = state.contacts.get_mut(&who) {
                    (contact.online, contact.devices) = (online, texts(&frame["devices"]));
                    let able = contact.can("offline_delivery");
                    if !online {
                        // Senza consegna differita la sessione vale solo mentre si è in linea.
                        let gone: Vec<Place> = state.sessions.iter().filter(|(p, s)| p.0 == who && (!able || !s.is_ready())).map(|(p, _)| p.clone()).collect();
                        for place in &gone {
                            state.sessions.remove(place);
                        }
                        self.save(|c| gone.iter().try_for_each(|p| forget(c, account, "session", &place_key(p))));
                    }
                }
                self.hub.update_live(account, &who, |live| {
                    if live.online && !online {
                        live.last_seen = Some(now());
                    }
                    live.online = online;
                });
                self.meet(state, &who);
                self.announce(state, &who);
            }
            "identity.nickname.updated" => self.renamed(&text(&frame["nickname"])),
            "handshake.received" if !state.drained => state.early.push(frame.clone()),
            "handshake.received" => self.handshake(state, frame)?,
            "message.received" => self.letter(state, frame)?,
            "call.invited" => self.invited_to_call(state, frame)?,
            "call.accepted" | "call.ice" | "call.media_state" | "call.ended" => state.calls.pass(&text(&frame["call_id"]), frame),
            _ => {}
        }
        Ok(())
    }

    /// Vero se il nome l'ha scelto la persona, e non va sostituito con quello del contatto.
    fn hub_named(&self, c: &Connection, who: &str) -> bool {
        c.query_row("SELECT rank>=2 FROM names WHERE account=?1 AND id=?2", [&self.account, who], |r| r.get(0)).unwrap_or(false)
    }

    /// Una richiesta ritirata o rifiutata non lascia una chat vuota.
    fn drop_request(&self, who: &str) {
        let waiting = self.hub.store.chat(&self.account, who).is_some_and(|c| matches!(c.role, role::TACITUS_REQUEST | role::TACITUS_WAITING));
        if waiting {
            self.hub.save(&self.account, self.hub.store.clear_chat(&self.account, who, true));
        }
    }

    /// Apre una sessione con i dispositivi collegati che non ce l'hanno.
    fn meet(&self, state: &mut State, who: &str) {
        let Some(contact) = state.contacts.get(who).filter(|c| state.drained && c.active && c.online && !state.blocked.contains(who)) else { return };
        let devices = if contact.devices.is_empty() { vec![NAMELESS.to_string()] } else { contact.devices.clone() };
        if !contact.can("offline_delivery") && !self.me.leads(who) {
            return;
        }
        for device in devices {
            let place = (who.to_string(), device);
            let waiting = state.greeted.get(&place).is_some_and(|at| at.elapsed() < STALLED);
            if state.sessions.get(&place).is_none_or(|s| !s.is_ready() && !waiting) {
                self.hello(state, &place);
            }
        }
    }

    /// Una stretta di mano può perdersi: finché l'altra persona è collegata si riprova.
    fn mend(&self) {
        let mut state = self.state();
        let state = &mut *state;
        if !state.drained {
            return;
        }
        for who in state.contacts.iter().filter(|(_, c)| c.online).map(|(who, _)| who.clone()).collect::<Vec<_>>() {
            self.meet(state, &who);
        }
        self.mend_groups(state);
        self.mend_devices(state);
    }

    fn hello(&self, state: &mut State, place: &Place) {
        state.greeted.insert(place.clone(), Instant::now());
        match greet(&self.me, &mut state.sessions, place) {
            Ok(Some(body)) => self.tell(addressed("handshake.send", place, &body)),
            Ok(None) => {}
            Err(e) => eprintln!("tacitus: saluto: {e:#}"),
        }
    }

    fn handshake(&self, state: &mut State, frame: &Value) -> Result<()> {
        let place = sender_of(frame);
        if !state.contacts.get(&place.0).is_some_and(|c| c.active) || state.blocked.contains(&place.0) {
            return Ok(());
        }
        let (reply, ready) = shake(&self.me, &mut state.sessions, &place, &text(&frame["body"]))?;
        if let Some(body) = reply {
            self.tell(addressed("handshake.send", &place, &body));
        }
        if !ready {
            return Ok(());
        }
        self.receipt(state, &place)?;
        let saved = state.sessions.get(&place).context("sessione")?.export_state_json()?;
        self.save(|c| keep(c, &self.account, "session", &place_key(&place), &saved));
        self.hub.ring();
        Ok(())
    }

    /// Dà al contatto la firma con cui potrà ritrovarci anche se il server dimentica che ci si conosce.
    fn receipt(&self, state: &mut State, place: &Place) -> Result<()> {
        if !state.contacts.get(&place.0).is_some_and(|c| c.can("reconnect_receipt")) {
            return Ok(());
        }
        let payload = wire::reconnect_receipt_payload(&raw(&place.0)?, &raw(&self.me.id)?)?;
        let known = self.portrait_of(&place.0).map(|portrait| portrait.id());
        self.whisper(state, place, &json!({"type": "reconnect.receipt", "signature": encode(&self.me.sign(&payload)?), "profilePhoto": known}))
    }

    fn letter(&self, state: &mut State, frame: &Value) -> Result<()> {
        let place = sender_of(frame);
        let who = place.0.as_str();
        if !state.contacts.get(who).is_some_and(|c| c.active) || state.blocked.contains(who) {
            return Ok(());
        }
        let opened = state.sessions.get_mut(&place).filter(|s| s.is_ready()).context("nessuna sessione").and_then(|session| {
            let plain = session.decrypt(&text(&frame["body"]))?;
            Ok((plain, session.export_state_json()?))
        });
        let (plain, saved) = match opened {
            Ok(opened) => opened,
            Err(e) => {
                // La sessione si è persa da una delle due parti: se ne apre una nuova.
                let recent = state.greeted.get(&place).is_some_and(|at| at.elapsed() < STALLED);
                if state.drained && !recent && state.contacts.get(who).is_some_and(|c| c.online) {
                    self.hello(state, &place);
                    self.hub.notify(Notice::Failed(tf!("Un messaggio di {} non si è potuto leggere", "Couldn't read a message from {}", self.hub.store.name(&self.account, who))));
                }
                return Err(e);
            }
        };
        let item = content::read(&plain);
        let mut news = None;
        if let Item::Receipt(signature, known) = &item {
            news = known.clone();
            let session = state.sessions.get(&place).context("sessione")?;
            let (nickname, public) = (session.peer_nickname().context("nome")?.to_string(), session.peer_public_key().context("chiave")?);
            wire::verify_reconnect_receipt(&raw(&self.me.id)?, &IdentityDocument::new(&nickname, public.clone())?, &B64.decode(signature)?)?;
            if let Some(contact) = state.contacts.get_mut(who) {
                contact.receipt = Some(Receipt { nickname, public_key: encode(&public), signature: signature.clone() });
                self.save(|c| self.keep_contact(c, who, contact));
            }
        }
        let item = match item {
            Item::Portrait(portrait) => {
                self.hang(state, who, portrait)?;
                Item::Other
            }
            item => item,
        };
        self.store_item(who, who, &plain.message_id, plain.created_at, item, state.drained, |c| keep(c, &self.account, "session", &place_key(&place), &saved))?;
        if let Some(known) = news {
            self.portrait_known(state, &place, &known);
        }
        Ok(())
    }

    /// Mette in archivio ciò che è arrivato, insieme alle chiavi già avanzate: o tutto o niente.
    fn store_item(&self, chat: &str, sender: &str, id: &str, at: u64, item: Item, alert: bool, advance: impl FnOnce(&Connection) -> rusqlite::Result<()>) -> Result<()> {
        let (hub, account) = (&self.hub, self.account.as_str());
        let ts = (at / 1000).min(now() as u64 + 60) as i64;
        let known = |target: &str| hub.store.message(account, chat, target);
        let mut news = None;
        let mut reacted = None;
        let mut votes = None;
        let result = match item {
            Item::Messages(messages) => {
                let mut ready: Vec<Msg> = messages
                    .into_iter()
                    .enumerate()
                    .map(|(n, mut msg)| {
                        (msg.ts, msg.sender, msg.status) = (ts, sender.into(), delivery::DELIVERED);
                        // Foto e file hanno un numero loro, scritto dentro.
                        let first = if msg.id.is_empty() { id } else { &msg.id };
                        msg.id = if n == 0 { first.into() } else { format!("{first}-{n}") };
                        if let Some(original) = (!msg.quote_id.is_empty()).then(|| known(&msg.quote_id)).flatten() {
                            msg.quote_sender = if original.from_me { ME.into() } else { original.sender };
                        } else if msg.quote_sender == self.me.id {
                            msg.quote_sender = ME.into();
                        }
                        msg
                    })
                    .collect();
                // Il numero lo sceglie chi scrive: quello di un messaggio altrui non si può riusare per cambiarlo.
                ready.retain(|msg| known(&msg.id).is_none_or(|old| !old.from_me && old.sender == sender));
                news = ready.first().filter(|msg| known(&msg.id).is_none()).cloned();
                hub.store.batch(|c| {
                    advance(c)?;
                    ready.iter().enumerate().try_for_each(|(n, msg)| store::put_message(c, account, chat, msg, n == 0))
                })
            }
            Item::Edit { target, text } => {
                let theirs = known(&target).is_some_and(|m| !m.from_me && m.sender == sender);
                if theirs {
                    self.hear(chat, &target, News::Edit);
                }
                hub.store.batch(|c| {
                    advance(c)?;
                    if theirs { store::edit(c, account, chat, &target, &text) } else { Ok(()) }
                })
            }
            Item::React { target, emoji } => {
                let exists = known(&target).is_some();
                hub.store.batch(|c| {
                    advance(c)?;
                    if exists && store::react(c, account, chat, &target, sender, &emoji)? {
                        reacted = Some((target.clone(), emoji.clone()));
                    }
                    Ok(())
                })
            }
            Item::Vote { target, picks } => {
                let names = hub.store.poll_options(account, chat, &target);
                if !names.is_empty() {
                    votes = Some((target, picks.iter().filter_map(|n| names.get(*n).map(|o| o.name.clone())).collect::<Vec<_>>()));
                }
                hub.store.batch(advance)
            }
            Item::Pin { target, at } => {
                let exists = known(&target).is_some();
                if exists {
                    self.hear(chat, &target, News::Pin(sender.into(), at));
                }
                hub.store.batch(|c| {
                    advance(c)?;
                    if exists { store::pin_message(c, account, chat, &target, at) } else { Ok(()) }
                })
            }
            Item::Answer { target, accepted } => {
                if alert && !accepted && known(&target).is_some_and(|m| m.from_me) {
                    let name = hub.store.name(account, sender);
                    hub.notify(Notice::Failed(tf!("{name} non accetta le foto e i file che mandi", "{name} doesn't accept the photos and files you send")));
                }
                hub.store.batch(advance)
            }
            Item::Receipt(..) | Item::Portrait(_) | Item::Other => hub.store.batch(advance),
        };
        hub.save(account, result);
        if let Some((target, names)) = votes {
            hub.save(account, hub.store.vote(account, chat, &target, sender, &names));
            self.hear(chat, &target, News::Vote(sender.into()));
        }
        if let Some(msg) = &news {
            self.hear(chat, &msg.id, News::Message(at));
        }
        if let Some((target, emoji)) = &reacted {
            self.hear(chat, target, News::Reaction(sender.into(), emoji.clone()));
        }
        if let Some(msg) = news.filter(|_| alert) {
            hub.incoming(account, chat, &msg.id, msg.ts, &hub.store.name(account, sender), &msg.summary());
        }
        if let Some((target, emoji)) = reacted.filter(|_| alert) {
            hub.reacted(account, chat, &target, ts, sender, &emoji);
        }
        Ok(())
    }

    fn hear(&self, chat: &str, id: &str, news: News) {
        self.heard.lock().unwrap_or_else(|e| e.into_inner()).push(Heard { chat: chat.into(), id: id.into(), news });
    }

    /// Per ciò che non passa dalla coda: in un gruppo appena nato si aspetta un attimo che le chiavi arrivino a chi è collegato.
    async fn deliver_now(&self, chat: &str, id: &str, body: &Body) -> Result<i64> {
        let until = Instant::now() + Duration::from_secs(8);
        loop {
            let sent = self.deliver(chat, id, body).await;
            let early = sent.as_ref().is_err_and(|e| e.is::<NotYet>()) && Instant::now() < until && self.state().groups.get(chat).is_some_and(|g| g.someone(&self.me.id));
            if !early {
                return sent;
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    }

    /// Cifra per ogni dispositivo dell'altra persona e consegna al server. Dice se è già arrivato o se aspetta lì.
    async fn deliver(&self, chat: &str, id: &str, body: &Body) -> Result<i64> {
        if chat == NOTES {
            return Ok(delivery::SENT);
        }
        let group = self.state().groups.contains_key(chat) || self.hub.store.chat(&self.account, chat).is_some_and(|c| c.role == role::TACITUS_GROUP);
        if group {
            return self.deliver_to_group(chat, id, body).await;
        }
        let packed = {
            let mut state = self.state();
            let state = &mut *state;
            if !state.contacts.get(chat).is_some_and(|c| c.active) || state.blocked.contains(chat) {
                bail!(Refused(t!("questa persona non è tra i tuoi contatti Tacitus", "this person isn't one of your Tacitus contacts").into()));
            }
            let (mut packed, mut saved) = (Vec::new(), Vec::new());
            for (place, session) in state.sessions.iter_mut().filter(|(p, s)| p.0 == chat && s.is_ready()) {
                packed.push((place.clone(), seal(session, body, now_ms(), &content::envelope(id))?));
                saved.push((place_key(place), session.export_state_json()?));
            }
            // Le chiavi avanzano sul disco prima che il messaggio parta: la stessa non si usa mai due volte.
            self.hub.store.batch(|c| saved.iter().try_for_each(|(key, value)| keep(c, &self.account, "session", key, value)))?;
            if packed.is_empty() {
                self.meet(state, chat);
                bail!(NotYet);
            }
            packed
        };
        let sent = futures_util::future::join_all(packed.iter().map(|(place, body)| self.ask(addressed("message.send", place, body)))).await;
        let mut lost = None;
        let mut best = None;
        for answer in sent {
            match answer {
                Ok(frame) => best = best.max(Some(if frame["queued"] == true { delivery::SENT } else { delivery::DELIVERED })),
                Err(e) => lost = Some(e),
            }
        }
        match (best, lost) {
            (Some(status), _) => Ok(status),
            (None, Some(e)) => Err(e),
            (None, None) => bail!(NotYet),
        }
    }

    /// Ciò che si manda per un messaggio in coda. I file si caricano una volta sola.
    async fn compose(&self, letter: &Letter) -> Result<Body> {
        let store = &self.hub.store;
        let (account, chat) = (self.account.as_str(), letter.chat.as_str());
        if let Some(ready) = store.raw(account, chat, &letter.id).filter(|r| !r.is_empty()) {
            return Ok(Body::Content(String::from_utf8(ready)?));
        }
        let content = match &letter.action {
            Action::Text { text, quote, mentions, .. } => {
                if text.chars().count() > content::LONGEST {
                    bail!(Refused(tf!("Tacitus accetta al massimo {} caratteri", "Tacitus allows up to {} characters", content::LONGEST)));
                }
                let mut content = match quote.as_ref().filter(|id| shared(id)).and_then(|id| store.message(account, chat, id)) {
                    Some(original) => content::reply(text, &original, if original.from_me { &self.me.id } else { &original.sender }),
                    None if mentions.is_empty() => return Ok(Body::Text(text.clone())),
                    None => json!({"type": "chat.mention", "text": text}),
                };
                if !mentions.is_empty() {
                    content["mentions"] = json!(mentions);
                }
                content
            }
            Action::Contact { id, .. } => json!({"type": "chat.contact", "tacitusId": id, "nickname": self.nickname(id)}),
            Action::File { path, caption, as_document, once: false, .. } => self.upload(letter, path, caption, *as_document, false).await?,
            Action::Sticker { file, .. } if !file.is_empty() => self.upload(letter, std::path::Path::new(file), "", false, true).await?,
            Action::NewSticker { path, sound: None, .. } => {
                let path = path.clone();
                let made = tokio::task::spawn_blocking(move || crate::sticker::make(&path, None, std::path::Path::new(""))).await??;
                self.upload_bytes(letter, "adesivo-piuma.webp", "image/webp", Some("sticker"), "", made.image).await?
            }
            Action::Voice { path, seconds, waveform, .. } => self.upload_voice(path, *seconds, waveform).await?,
            _ => bail!(Refused(t!("su Tacitus questo non si può inviare", "this can't be sent on Tacitus").into())),
        };
        let content = content.to_string();
        store.run("UPDATE messages SET raw=?4 WHERE account=?1 AND chat=?2 AND id=?3", params![account, chat, letter.id, content.as_bytes()])?;
        Ok(Body::Content(content))
    }

    /// Il nome con cui una persona si presenta, che non è per forza quello scelto qui.
    fn nickname(&self, id: &str) -> String {
        let state = self.state();
        state.contacts.get(id).and_then(|c| c.receipt.as_ref()).map(|r| r.nickname.clone()).unwrap_or_else(|| self.hub.store.name(&self.account, id))
    }

    async fn execute(self: &Arc<Self>, action: Action) {
        let quiet = matches!(action, Action::Read { .. } | Action::Download { auto: true, .. });
        if let Action::Download { chat, id, .. } = &action
            && let (Some(row), Some(msg)) = (self.hub.store.chat(&self.account, chat), self.hub.store.message(&self.account, chat, id))
            && let refused @ (Consent::Ask | Consent::Block) = consent(&self.hub, &row, &msg)
        {
            if !quiet {
                self.hub.notify(Notice::Failed(if refused == Consent::Ask {
                    t!("Prima accetta foto e video di questo contatto", "Accept this contact's photos and videos first").into()
                } else {
                    t!("I file di questa persona sono bloccati", "This person's files are blocked").into()
                }));
            }
            return;
        }
        let file = if let Action::Download { id, .. } = &action { Some(id.clone()) } else { None };
        if let Err(e) = self.act(action).await {
            if let Some(id) = file {
                self.hub.set_missing(&id);
            }
            if quiet {
                eprintln!("tacitus: {e:#}");
            } else {
                self.hub.complain(&e);
            }
        }
        self.hub.changed();
    }

    async fn act(self: &Arc<Self>, action: Action) -> Result<()> {
        let (hub, store, account) = (&self.hub, &self.hub.store, self.account.as_str());
        match action {
            // Cose che riguardano solo questo computer, o che Tacitus non ha.
            Action::Archive { .. } | Action::Mute { .. } | Action::PinChat { .. } | Action::MarkUnread { .. } => {
                crate::actions::anticipate(store, account, &action)?;
                self.share_habit(&action);
            }
            Action::Open { .. } | Action::Picture { .. } | Action::Typing { .. } | Action::ShowOnline { .. } | Action::LinkPicture { .. } | Action::ReadTime { .. } | Action::Reactors { .. } => {}
            Action::Read { chat } => {
                let news = store.chat(account, &chat).is_some_and(|c| c.unread > 0);
                store.set_unread(account, &chat, 0)?;
                if news {
                    self.share_read(&chat);
                }
            }
            Action::Star { chat, id, on } => store.run("UPDATE messages SET starred=?4 WHERE account=?1 AND chat=?2 AND id=?3", params![account, chat, id, on])?,
            Action::DeleteForMe { chat, id } => store.forget_message(account, &chat, &id)?,
            Action::Clear { chat } => store.clear_chat(account, &chat, false)?,
            Action::DeleteChat { chat } => {
                if store.chat(account, &chat).is_some_and(|c| c.role == role::TACITUS_WAITING) {
                    self.tell(json!({"type": "contact.request.cancel", "tacitus_id": chat}));
                }
                store.clear_chat(account, &chat, true)?;
            }
            Action::Download { chat, id, .. } => self.download(&chat, &id).await?,
            Action::NewChat { phone } => self.request(&phone).await?,
            Action::Respond { chat, accept } => self.respond(&chat, accept).await?,
            Action::AcceptFiles { chat, consent } => self.choose_consent(&chat, consent)?,
            Action::SaveContact { chat, first, last } => {
                let full = format!("{first} {last}").trim().to_string();
                store.batch(|c| {
                    store::put_name(c, account, &chat, &full, 2)?;
                    store::put_chat(c, account, &chat, Some(&full), 0, None)
                })?;
                self.share(json!({"kind": "contatto.nickname_locale", "contattoId": chat, "nicknameLocale": full, "aggiornatoIl": now_ms()}), None);
                hub.notify(Notice::Done(tf!("{full} è tra i contatti di Piuma", "{full} is in Piuma's contacts")));
            }
            Action::Block { chat, on } => {
                self.ask(json!({"type": if on { "contact.block" } else { "contact.unblock" }, "tacitus_id": chat})).await?;
                self.shut_out(&mut self.state(), &chat, on)?;
                self.share(json!({"kind": "contatto.blocco", "contattoId": chat, "bloccato": on}), None);
            }
            Action::Info { chat } => self.info(&chat),
            Action::Edit { chat, id, text } => {
                let content = json!({"type": "chat.edit", "targetMessageId": id, "text": text});
                self.deliver_now(&chat, &message_id(), &Body::Content(content.to_string())).await?;
                store.batch(|c| store::edit(c, account, &chat, &id, &text))?;
                self.share_message(&chat, &id, None, None);
            }
            Action::React { id, .. } if !shared(&id) => bail!(t!("a questo avviso non si può reagire", "you can't react to this notice")),
            Action::React { chat, id, emoji } => {
                let emoji = if store.own_reaction(account, &chat, &id).as_ref() == Some(&emoji) { String::new() } else { emoji };
                let sent = if emoji.is_empty() { Value::Null } else { json!(emoji) };
                let content = json!({"type": "chat.reaction", "targetMessageId": content::first_of_album(&id), "emoji": sent});
                self.deliver_now(&chat, &message_id(), &Body::Content(content.to_string())).await?;
                store.react(account, &chat, &id, ME, &emoji)?;
                self.share_reaction(&chat, &id, &self.me.id, &emoji);
            }
            Action::ProfileName { name } => {
                let name = wire::normalize_nickname(&name).map_err(|_| anyhow!(t!("servono da 3 a 24 lettere, numeri o _", "use 3 to 24 letters, numbers or _")))?;
                let at = now_ms();
                let signature = self.me.sign(&wire::nickname_update_payload(&raw(&self.me.id)?, &name, at)?)?;
                self.ask(json!({"type": "identity.nickname.update", "nickname": name, "updated_at": at, "signature": encode(&signature)})).await?;
                self.renamed(&name);
                self.share(json!({"kind": "identita.nickname", "nickname": name, "aggiornatoIl": at}), None);
                self.hub.notify(Notice::Done(t!("Nome aggiornato", "Name updated").into()));
            }
            Action::ProfilePhoto { path } => {
                let gone = path.is_none();
                self.new_portrait(path).await?;
                self.hub.notify(Notice::Done(if gone { t!("Foto tolta", "Photo removed") } else { t!("Foto aggiornata", "Photo updated") }.into()));
            }
            Action::PinMessage { id, .. } if !shared(&id) => bail!(t!("questo avviso non si può fissare", "this notice can't be pinned")),
            Action::PinMessage { chat, id, on } => {
                let (id, at) = (content::first_of_album(&id), now_ms());
                let content = json!({"type": "chat.pin", "targetMessageId": id, "pinned": on, "pinnedAt": at});
                self.deliver_now(&chat, &message_id(), &Body::Content(content.to_string())).await?;
                let at = on.then_some(at);
                store.pin_message(account, &chat, id, at)?;
                self.share_pin(&chat, id, &self.me.id, at);
            }
            Action::Poll { chat, question, options, multiple } => {
                if !self.state().groups.contains_key(&chat) {
                    bail!(t!("su Tacitus i sondaggi si fanno solo nei gruppi", "on Tacitus polls are only for groups"));
                }
                let id = message_id();
                let content = json!({"type": "group.poll", "question": question, "options": options, "multiple": multiple}).to_string();
                self.deliver_now(&chat, &id, &Body::Content(content.clone())).await?;
                let poll = options.into_iter().map(|name| PollOption { name, ..Default::default() }).collect();
                let msg = Msg { id: id.clone(), ts: now(), from_me: true, sender: ME.into(), text: question, kind: Kind::Poll, status: delivery::SENT, raw: content.into_bytes(), poll, ..Default::default() };
                store.put_message(account, &chat, &msg, false)?;
                self.share_message(&chat, &id, None, None);
            }
            Action::Vote { chat, id, options } => {
                let known = store.poll_options(account, &chat, &id);
                let several = store.raw(account, &chat, &id).and_then(|raw| serde_json::from_slice::<Value>(&raw).ok()).is_some_and(|poll| poll["multiple"] == true);
                // Se la risposta è una sola, quella nuova prende il posto della precedente.
                let new = options.iter().any(|name| known.iter().any(|o| &o.name == name && !o.mine));
                let options: Vec<String> = options.into_iter().filter(|name| several || !new || known.iter().any(|o| &o.name == name && !o.mine)).collect();
                let picks: Vec<usize> = (0..known.len()).filter(|n| options.contains(&known[*n].name)).collect();
                self.deliver_now(&chat, &message_id(), &Body::Content(content::vote(&id, &picks).to_string())).await?;
                store.vote(account, &chat, &id, ME, &options)?;
                self.share_message(&chat, &id, None, Some(ME));
            }
            Action::Forward { chat, id, to } => {
                let msg = store.message(account, &chat, &id).context(t!("messaggio non trovato", "message not found"))?;
                for chat in to {
                    let again = if msg.kind == Kind::Text {
                        Action::Text { chat, text: msg.text.clone(), quote: None, mentions: Vec::new(), card: None }
                    } else if !msg.file.is_empty() && msg.kind.has_file() {
                        let as_document = msg.kind == Kind::Document;
                        Action::File { chat, path: msg.file.clone().into(), caption: if as_document { String::new() } else { msg.text.clone() }, as_document, once: false, quote: None, mentions: Vec::new() }
                    } else {
                        bail!(t!("prima apri il file, poi inoltralo", "open the file first, then forward it"));
                    };
                    queue::send(hub, account, &again)?;
                }
            }
            Action::CreateGroup { name, people } => self.create_group(&name, &people).await?,
            Action::AddMembers { chat, people } => self.invite(&chat, &people).await?,
            Action::RemoveMember { chat, id } => self.remove_member(&chat, &id).await?,
            Action::SetAdmin { chat, id, on } => self.set_admin(&chat, &id, on).await?,
            Action::Leave { chat } => self.leave_group(&chat).await?,
            Action::Call { chat, video, agent, .. } => self.call(&chat, video, agent).await?,
            Action::Answer { camera, agent } => self.pick_up(camera, agent).await?,
            Action::HangUp => self.hang_up(),
            Action::Microphone { on } => self.mute(!on),
            Action::Camera { on } => self.look(on).await?,
            Action::Share { on } => self.share_screen(on).await?,
            Action::OtherCamera => self.change_camera().await?,
            Action::Agent { on } => {
                if !on {
                    crate::permission::ask(crate::devices::Kind::Microphone).await?;
                }
                hub.calls.hand(on);
            }
            _ => bail!(t!("Tacitus non ha questa funzione", "Tacitus doesn't have this feature")),
        }
        Ok(())
    }

    /// Chiede a una persona di poterle scrivere.
    async fn request(&self, given: &str) -> Result<()> {
        let (store, account) = (&self.hub.store, self.account.as_str());
        let who = person_id(given).context(t!("ID Tacitus non valido", "invalid Tacitus ID"))?;
        if who == self.me.id {
            bail!(t!("questo è il tuo ID", "this is your own ID"));
        }
        if !self.state().contacts.get(&who).is_some_and(|c| c.active) {
            if store.chat(account, &who).is_some_and(|c| c.role == role::TACITUS_REQUEST) {
                return self.respond(&who, true).await;
            }
            let (from, to) = (raw(&self.me.id)?, raw(&who)?);
            // Una piccola fatica di calcolo che scoraggia chi manda richieste a raffica.
            let nonce = tokio::task::spawn_blocking(move || wire::solve_contact_request_pow(&from, &to, wire::CONTACT_REQUEST_POW_BITS)).await??;
            store.batch(|c| {
                store::put_chat(c, account, &who, None, now(), None)?;
                store::put_role(c, account, &who, role::TACITUS_WAITING, "")
            })?;
            if let Err(e) = self.ask_to_meet(&who, json!({"type": "contact.request", "tacitus_id": who, "pow_nonce": nonce})).await {
                self.drop_request(&who);
                return Err(e);
            }
        } else if !store.has_chat(account, &who) {
            let name = store.name(account, &who);
            store.batch(|c| store::put_chat(c, account, &who, Some(&name), now(), None))?;
        }
        self.hub.notify(Notice::Open { account: account.into(), chat: who });
        Ok(())
    }

    /// Accetta o rifiuta una richiesta di contatto, o un invito in un gruppo.
    async fn respond(&self, chat: &str, accept: bool) -> Result<()> {
        if self.state().groups.contains_key(chat) {
            return self.answer_invite(chat, accept).await;
        }
        let frame = json!({"type": "contact.request.respond", "tacitus_id": chat, "action": if accept { "accept" } else { "decline" }});
        if accept {
            return self.ask_to_meet(chat, frame).await;
        }
        self.ask(frame).await?;
        self.drop_request(chat);
        Ok(())
    }

    fn media_file(&self, chat: &str, id: &str, extension: &str) -> Result<std::path::PathBuf> {
        Ok(self.hub.media_dir(&self.account)?.join(format!("{}-{}.{}", safe_name(chat), safe_name(id), safe_name(extension))))
    }
}

fn addressed(kind: &str, place: &Place, body: &str) -> Value {
    let mut frame = json!({"type": kind, "to_id": place.0, "body": body});
    if place.1 != NAMELESS {
        frame["to_device_id"] = json!(place.1);
    }
    frame
}

fn sender_of(frame: &Value) -> Place {
    (text(&frame["from_id"]), frame["from_device_id"].as_str().unwrap_or(NAMELESS).to_string())
}

impl queue::Carrier for Line {
    async fn carry(&self, letter: &Letter) -> Result<Carried> {
        let sent = async {
            let body = self.compose(letter).await?;
            self.deliver(&letter.chat, &letter.id, &body).await
        };
        match sent.await {
            Ok(status) => {
                self.hub.store.advance_status(&self.account, &letter.chat, &letter.id, status)?;
                self.share_message(&letter.chat, &letter.id, Some(now_ms()), None);
                Ok(Carried::Sent)
            }
            // Una persona appena conosciuta può collegarsi tra un'ora: il messaggio aspetta, non fallisce.
            Err(e) if e.is::<NotYet>() || e.downcast_ref::<Denied>().is_some_and(|d| d.passing() || d.0 == "contact_unavailable") => Ok(Carried::Later),
            Err(e) => Err(e),
        }
    }
}

#[cfg(test)]
mod tests;
