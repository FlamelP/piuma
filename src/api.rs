//! L'API locale: altri programmi di questo computer leggono, inviano e ricevono un richiamo a ogni evento.
//! Da qui passano anche gli invii chiesti da un'AI collegata, che ha meno permessi. La guida è in `docs/api.md`.

use std::io::Read;
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use hmac::{Hmac, KeyInit, Mac};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tiny_http::{Header, Method, Request, Response, Server};

use crate::actions::Action;
use crate::hub::{EVERYONE, Hub, Member, Notice};
use crate::queue;
use crate::store::{ChatRow, Kind, Msg, Network, Section, Store, delivery};

/// La stessa chiave la leggono i trigger dell'archivio.
pub const ENABLED: &str = "api";
const PORT: &str = "api_port";
const TOKEN: &str = "api_token";
const FIRST_PORT: u16 = 48426;

const KINDS: [&str; 8] = [
    "message.received", "message.sent", "message.delivered", "message.read", "message.failed", "message.edited", "message.deleted", "reaction",
];
/// Gli eventi si tengono un giorno, il tempo di riaccendere un programma fermo.
const KEPT: i64 = 24 * 3600;
const LARGEST_BODY: u64 = 1024 * 1024;
const MOST_CALLERS: usize = 32;

/// Perché il server non è acceso, da mostrare nelle impostazioni.
static PROBLEM: Mutex<Option<String>> = Mutex::new(None);
static CALLERS: AtomicUsize = AtomicUsize::new(0);

/// Un errore con il suo codice HTTP.
#[derive(Debug)]
pub struct Fault(pub u16, pub String);

impl From<anyhow::Error> for Fault {
    fn from(e: anyhow::Error) -> Self {
        Self(500, format!("{e:#}"))
    }
}

type Outcome<T = Value> = Result<T, Fault>;

fn fault<T>(code: u16, text: impl Into<String>) -> Outcome<T> {
    Err(Fault(code, text.into()))
}

/// Chi chiede: un programma con la chiave, o un'AI collegata.
#[derive(Clone, Copy, PartialEq)]
pub enum By {
    Program,
    Ai,
}

fn now() -> i64 {
    jiff::Timestamp::now().as_second()
}

pub fn problem() -> Option<String> {
    PROBLEM.lock().unwrap_or_else(|p| p.into_inner()).clone()
}

pub fn enabled(store: &Store) -> bool {
    store.setting(ENABLED).as_deref() == Some("1")
}

pub fn port(store: &Store) -> u16 {
    store.setting(PORT).and_then(|p| p.parse().ok()).filter(|p| *p >= 1024).unwrap_or(FIRST_PORT)
}

pub fn set_port(store: &Store, port: u16) -> anyhow::Result<()> {
    store.set_setting(PORT, &port.to_string())
}

fn secret() -> anyhow::Result<String> {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).map_err(|e| anyhow::anyhow!("{e}"))?;
    Ok(hex(&bytes))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// La chiave dell'API: nasce la prima volta che serve.
pub fn token(store: &Store) -> anyhow::Result<String> {
    match store.setting(TOKEN).filter(|t| !t.is_empty()) {
        Some(token) => Ok(token),
        None => new_token(store),
    }
}

pub fn new_token(store: &Store) -> anyhow::Result<String> {
    let token = secret()?;
    store.set_setting(TOKEN, &token)?;
    Ok(token)
}

pub fn start(hub: &Arc<Hub>) {
    // Le richieste rimaste da prima non si eseguono: chi le ha fatte non aspetta più.
    if let Err(e) = hub.store.run("DELETE FROM requests", []) {
        eprintln!("api: {e:#}");
    }
    let (desk, server, caller) = (hub.clone(), hub.clone(), hub.clone());
    std::thread::spawn(move || requests(&desk));
    std::thread::spawn(move || listen(&server));
    std::thread::spawn(move || call_hooks(&caller));
}

// ---- ciò che si può fare ----

fn text<'a>(arguments: &'a Value, key: &str) -> Outcome<&'a str> {
    arguments[key].as_str().filter(|t| !t.trim().is_empty()).ok_or_else(|| Fault(400, tf!("manca {key}", "{key} is missing")))
}

fn limit(arguments: &Value, usual: u64) -> usize {
    let asked = &arguments["limit"];
    asked.as_u64().or_else(|| asked.as_str()?.parse().ok()).unwrap_or(usual).clamp(1, 500) as usize
}

fn place(store: &Store, arguments: &Value) -> Outcome<ChatRow> {
    let (account, chat) = (text(arguments, "account")?, text(arguments, "chat")?);
    store.chat(account, chat).ok_or_else(|| Fault(404, t!("chat non trovata", "chat not found").into()))
}

fn message(store: &Store, chat: &ChatRow, id: &str) -> Outcome<Msg> {
    let found = store.message(&chat.account, &chat.id, id).or_else(|| {
        // Telegram dà il numero vero solo dopo l'invio: quello di prima si ritrova tra gli eventi.
        let sql = "SELECT msg FROM events WHERE account=?1 AND chat=?2 AND detail=?3 AND kind='message.sent'";
        let given: Vec<String> = store.read(sql, [&chat.account, &chat.id, id], |r| r.get(0)).ok()?;
        store.message(&chat.account, &chat.id, given.first()?)
    });
    found.ok_or_else(|| Fault(404, t!("messaggio non trovato", "message not found").into()))
}

/// Tutto ciò che scrive. Un'AI non può inviare file né eliminare, e resta fuori da Telegram.
pub fn write(hub: &Hub, by: By, name: &str, arguments: &Value) -> Outcome {
    let store = &hub.store;
    if by == By::Ai {
        if store.setting(crate::mcp::ENABLED).as_deref() != Some("1") || store.setting(crate::mcp::WRITES).as_deref() != Some("1") {
            return fault(403, t!("L'invio da parte delle AI è spento. Si accende nelle impostazioni di Piuma.", "Sending by AIs is off. Turn it on in Piuma's settings."));
        }
        if !matches!(name, "send" | "react" | "edit" | "read") || !arguments["file"].is_null() {
            return fault(403, t!("un'AI non può farlo", "an AI can't do this"));
        }
    }
    let chat = place(store, arguments)?;
    if by == By::Ai && !crate::mcp::open_to_ai(&chat) {
        return fault(403, t!("Le regole di Telegram non permettono di usare le sue chat con le AI.", "Telegram's rules don't allow using its chats with AIs."));
    }
    let id = chat.id.clone();
    if name == "send" {
        return send(hub, by, &chat, arguments);
    }
    let action = match name {
        "read" => Action::Read { chat: id },
        "react" => {
            let emoji = arguments["emoji"].as_str().ok_or_else(|| Fault(400, tf!("manca {key}", "{key} is missing", key = "emoji")))?;
            if !emoji.is_empty() && emojis::get(emoji).is_none() {
                return fault(400, t!("emoji sconosciuta", "unknown emoji"));
            }
            Action::React { chat: id, id: message(store, &chat, text(arguments, "id")?)?.id, emoji: emoji.into() }
        }
        "edit" | "delete" => {
            let msg = message(store, &chat, text(arguments, "id")?)?;
            if !msg.from_me || msg.deleted {
                return fault(403, t!("si può fare solo con i propri messaggi", "this only works with your own messages"));
            }
            if name == "delete" {
                Action::Revoke { chat: id, id: msg.id }
            } else if chat.network == Network::WhatsApp && !crate::ui::editable(&msg) {
                return fault(409, t!("WhatsApp fa modificare i testi solo per 15 minuti", "WhatsApp only lets you edit texts for 15 minutes"));
            } else {
                Action::Edit { chat: id, id: msg.id, text: text(arguments, "text")?.into() }
            }
        }
        _ => return fault(404, t!("operazione sconosciuta", "unknown operation")),
    };
    if !hub.can_act(&chat.account) {
        return fault(503, t!("questo account non è collegato", "this account isn't connected"));
    }
    hub.act(&chat.account, action);
    Ok(json!({"accepted": true}))
}

fn send(hub: &Hub, by: By, chat: &ChatRow, arguments: &Value) -> Outcome {
    let store = &hub.store;
    let words = arguments["text"].as_str().unwrap_or_default().trim().to_string();
    let file = match &arguments["file"] {
        Value::Null => None,
        file => {
            let path = PathBuf::from(file.as_str().unwrap_or_default());
            if !path.is_absolute() || !path.is_file() {
                return fault(400, t!("file: serve il percorso completo di un file di questo computer", "file: give the full path of a file on this computer"));
            }
            Some(path)
        }
    };
    if words.is_empty() && file.is_none() {
        return fault(400, tf!("manca {key}", "{key} is missing", key = "text"));
    }
    if chat.visiting {
        return fault(409, t!("non fai parte di questa chat", "you aren't part of this chat"));
    }
    let quote = match arguments["reply_to"].as_str() {
        Some(id) => Some(message(store, chat, id)?.id),
        None => None,
    };
    let tagged = match arguments["mentions"].as_array().filter(|m| !m.is_empty()) {
        Some(wanted) => {
            let wanted: Vec<&str> = wanted.iter().filter_map(Value::as_str).collect();
            mentioned(&people(hub, chat)?, &wanted)?
        }
        None => Vec::new(),
    };
    let (text, mentions) = tag(words, &tagged, chat.network);
    let id = chat.id.clone();
    let action = match file {
        None => Action::Text { chat: id, text, quote, mentions, card: None },
        Some(path) => Action::File { chat: id, path, caption: text, as_document: arguments["as_document"] == true, once: false, quote, mentions },
    };
    let id = queue::send(hub, &chat.account, &action)?;
    if by == By::Ai {
        hub.notify(Notice::Done(tf!("Un'AI ha scritto a {}", "An AI wrote to {}", chat.title)));
    }
    Ok(json!({"id": id, "status": "pending"}))
}

/// Le persone di un gruppo. Se non sono ancora arrivate si chiedono, e si aspettano un poco.
fn people(hub: &Hub, chat: &ChatRow) -> Outcome<Vec<Member>> {
    if !chat.is_group() {
        return fault(400, t!("non è un gruppo", "not a group"));
    }
    let known = || hub.live(&chat.account, &chat.id).group.map(|g| {
        let everyone = chat.network == Network::WhatsApp && g.can_call_everyone();
        let mut members = g.members;
        if everyone {
            members.push(Member { id: EVERYONE.into(), name: EVERYONE.into(), address: EVERYONE.into(), ..Default::default() });
        }
        members
    });
    if let Some(members) = known() {
        return Ok(members);
    }
    if !hub.can_act(&chat.account) {
        return fault(503, t!("questo account non è collegato", "this account isn't connected"));
    }
    hub.act(&chat.account, Action::Info { chat: chat.id.clone() });
    let asked = Instant::now();
    while asked.elapsed() < Duration::from_secs(15) {
        std::thread::sleep(Duration::from_millis(100));
        if let Some(members) = known() {
            return Ok(members);
        }
    }
    fault(504, t!("le persone del gruppo non sono arrivate: riprova", "the group's people didn't arrive: try again"))
}

/// Ogni nome deve indicare una persona sola: nel dubbio non si invia.
fn mentioned(members: &[Member], wanted: &[&str]) -> Outcome<Vec<(String, String)>> {
    let mut tagged = Vec::new();
    for name in wanted {
        let name = name.trim().trim_start_matches('@');
        let same = |m: &&Member| m.id == name || m.address == name || m.name.to_lowercase() == name.to_lowercase();
        match members.iter().filter(same).collect::<Vec<_>>()[..] {
            [one] => tagged.push((one.name.clone(), if one.address.is_empty() { one.id.clone() } else { one.address.clone() })),
            [] => return fault(404, tf!("nel gruppo non c'è {name}", "{name} isn't in the group")),
            _ => return fault(409, tf!("nel gruppo c'è più di un {name}: usa l'id", "there's more than one {name} in the group: use the id")),
        }
    }
    Ok(tagged)
}

/// Mette i nomi nel testo, se non ci sono già, e li scrive come vuole ciascuna rete.
fn tag(mut words: String, tagged: &[(String, String)], network: Network) -> (String, Vec<String>) {
    let missing: Vec<String> = tagged.iter().map(|(name, _)| format!("@{name}")).filter(|name| !words.contains(name.as_str())).collect();
    if !missing.is_empty() {
        words = format!("{} {words}", missing.join(" ")).trim_end().to_string();
    }
    match network {
        Network::WhatsApp => crate::ui::address(words, tagged),
        Network::Telegram => (words, tagged.iter().map(|(name, id)| format!("{name}\u{1f}{id}")).collect()),
    }
}

// ---- le richieste di un'AI, che sta in un altro processo ----

/// Quanto può aspettare una richiesta prima che la finestra la prenda.
const PATIENCE: i64 = 5;

/// Dal processo dell'AI: affida l'operazione a Piuma aperta e aspetta la risposta.
pub fn entrust(store: &Store, name: &str, arguments: &Value) -> anyhow::Result<Value> {
    store.run("INSERT INTO requests(born,name,arguments) VALUES(?1,?2,?3)", (now(), name, arguments.to_string()))?;
    let seq: i64 = store.read("SELECT last_insert_rowid()", [], |r| r.get(0))?.pop().unwrap_or_default();
    let asked = Instant::now();
    loop {
        std::thread::sleep(Duration::from_millis(100));
        let row = store.read("SELECT taken, answer FROM requests WHERE seq=?1", [seq], |r| Ok((r.get::<_, bool>(0)?, r.get::<_, Option<String>>(1)?)))?.pop();
        match row {
            Some((_, Some(answer))) => {
                store.run("DELETE FROM requests WHERE seq=?1", [seq])?;
                let answer: Value = serde_json::from_str(&answer)?;
                return match answer["error"].as_str() {
                    Some(error) => Err(anyhow::anyhow!(error.to_string())),
                    None => Ok(answer),
                };
            }
            // Tolta la richiesta, nessuno la eseguirà più tardi a sorpresa.
            Some((false, _)) if asked.elapsed() > Duration::from_secs(PATIENCE as u64 + 1) => {
                store.run("DELETE FROM requests WHERE seq=?1 AND taken=0", [seq])?;
                if store.read("SELECT 1 FROM requests WHERE seq=?1", [seq], |_| Ok(()))?.is_empty() {
                    anyhow::bail!(t!("Piuma è chiusa: aprila e riprova. Non ho inviato niente.", "Piuma is closed: open it and try again. Nothing was sent."));
                }
            }
            Some((true, _)) if asked.elapsed() > Duration::from_secs(60) => {
                anyhow::bail!(t!("Piuma non ha risposto: controlla nella chat prima di riprovare", "Piuma didn't answer: check the chat before trying again"))
            }
            None => anyhow::bail!(t!("Piuma si è appena riaperta: riprova", "Piuma has just reopened: try again")),
            _ => {}
        }
    }
}

fn requests(hub: &Arc<Hub>) {
    let mut version = -1;
    loop {
        std::thread::sleep(Duration::from_millis(300));
        let now = hub.store.data_version();
        if std::mem::replace(&mut version, now) != now {
            answer_requests(hub);
        }
    }
}

fn answer_requests(hub: &Arc<Hub>) {
    let found = hub.store.read("SELECT seq, name, arguments FROM requests WHERE taken=0 AND born>=?1 ORDER BY seq", [now() - PATIENCE], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))
    });
    for (seq, name, arguments) in found.unwrap_or_default() {
        // Se intanto chi l'ha chiesta ci ha ripensato, la riga non c'è più.
        let taken = hub.store.read("UPDATE requests SET taken=1 WHERE seq=?1 AND taken=0 RETURNING seq", [seq], |_| Ok(()));
        if taken.unwrap_or_default().is_empty() {
            continue;
        }
        let hub = hub.clone();
        std::thread::spawn(move || {
            let arguments = serde_json::from_str(&arguments).unwrap_or_default();
            let answer = write(&hub, By::Ai, &name, &arguments).map(|done| settled(&hub.store, &arguments, done));
            let answer = answer.unwrap_or_else(|Fault(_, error)| json!({"error": error}));
            if let Err(e) = hub.store.run("UPDATE requests SET answer=?2 WHERE seq=?1", (seq, answer.to_string())) {
                eprintln!("api: {e:#}");
            }
        });
    }
}

/// Aspetta qualche secondo di sapere se il messaggio è partito, così l'AI può dirlo.
fn settled(store: &Store, arguments: &Value, mut done: Value) -> Value {
    let Some(id) = done["id"].as_str().map(String::from) else { return done };
    let Ok(chat) = place(store, arguments) else { return done };
    for _ in 0..80 {
        if let Some(msg) = store.message(&chat.account, &chat.id, &id).filter(|m| m.status != delivery::PENDING) {
            done["status"] = json!(status(&msg));
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    done
}

// ---- come si raccontano le cose ----

fn when(ts: i64) -> String {
    jiff::Timestamp::from_second(ts).map(|t| t.to_string()).unwrap_or_default()
}

fn status(msg: &Msg) -> &'static str {
    match msg.status {
        i64::MIN..=delivery::FAILED => "failed",
        delivery::PENDING => "pending",
        delivery::SENT => "sent",
        delivery::DELIVERED => "delivered",
        _ => "read",
    }
}

fn kind(kind: Kind) -> &'static str {
    match kind {
        Kind::Text => "text",
        Kind::Image => "image",
        Kind::Video => "video",
        Kind::Audio => "audio",
        Kind::Voice => "voice",
        Kind::Document => "document",
        Kind::Sticker => "sticker",
        Kind::Contact => "contact",
        Kind::Location => "location",
        Kind::Poll => "poll",
        Kind::Gif => "gif",
    }
}

fn show_chat(c: &ChatRow) -> Value {
    json!({
        "account": c.account, "id": c.id, "network": if c.network == Network::WhatsApp { "whatsapp" } else { "telegram" },
        "name": c.title, "group": c.is_group(), "channel": c.is_channel(), "unread": c.unread.max(0), "marked_unread": c.unread < 0,
        "muted": c.muted(), "archived": c.archived, "last_message": c.preview, "time": when(c.ts),
    })
}

fn show(store: &Store, chat: &ChatRow, m: &Msg) -> Value {
    let mut shown = json!({"id": m.id, "time": when(m.ts), "from_me": m.from_me, "type": kind(m.kind), "deleted": m.deleted, "edited": m.edited});
    shown["sender"] = if m.from_me { Value::Null } else { json!({"id": m.sender, "name": m.sender_name}) };
    if m.from_me {
        shown["status"] = json!(status(m));
    }
    // I messaggi da vedere una volta restano privati.
    if m.once != 0 || m.deleted {
        shown["view_once"] = json!(m.once != 0);
        return shown;
    }
    shown["text"] = json!(m.text);
    if !m.file.is_empty() {
        shown["file"] = json!(m.file);
    }
    if !m.quote_id.is_empty() {
        shown["reply_to"] = json!({"id": m.quote_id, "text": m.quote_text});
    }
    if !m.reactions.is_empty() {
        shown["reactions"] = m.reactions.iter().map(|r| json!({"emoji": r.emoji, "count": r.count, "mine": r.mine, "names": r.who})).collect();
    }
    if let Some(words) = store.transcript(&chat.account, &chat.id, &m.id) {
        shown["transcript"] = json!(words);
    }
    shown
}

struct Event {
    seq: i64,
    ts: i64,
    kind: String,
    account: String,
    chat: String,
    msg: String,
    sender: String,
    detail: String,
}

fn events(store: &Store, after: i64, limit: usize) -> anyhow::Result<Vec<Event>> {
    store.read("SELECT seq,ts,kind,account,chat,msg,sender,detail FROM events WHERE seq>?1 ORDER BY seq LIMIT ?2", (after, limit as i64), |r| {
        Ok(Event { seq: r.get(0)?, ts: r.get(1)?, kind: r.get(2)?, account: r.get(3)?, chat: r.get(4)?, msg: r.get(5)?, sender: r.get(6)?, detail: r.get(7)? })
    })
}

fn last_event(store: &Store) -> i64 {
    // Resta giusto anche quando gli eventi vecchi si buttano.
    store.read("SELECT seq FROM sqlite_sequence WHERE name='events'", [], |r| r.get(0)).ok().and_then(|mut r| r.pop()).unwrap_or(0)
}

/// Il contenuto si legge adesso: un messaggio intanto eliminato non esce più.
fn tell(store: &Store, e: &Event) -> Value {
    let mut told = json!({"id": e.seq, "type": e.kind, "time": when(e.ts), "account": e.account});
    let chat = store.chat(&e.account, &e.chat).unwrap_or_else(|| ChatRow { account: e.account.clone(), id: e.chat.clone(), ..Default::default() });
    told["chat"] = show_chat(&chat);
    told["message"] = store.message(&e.account, &e.chat, &e.msg).map_or_else(|| json!({"id": e.msg}), |m| show(store, &chat, &m));
    if e.kind == "reaction" {
        told["reaction"] = json!({"emoji": e.detail, "sender": {"id": e.sender, "name": store.name(&e.account, &e.sender)}});
    } else if !e.detail.is_empty() {
        told["previous_id"] = json!(e.detail);
    }
    told
}

// ---- i richiami ----

pub struct Hook {
    pub id: String,
    pub url: String,
    pub secret: String,
    /// Separati da virgola; vuoto = tutti.
    kinds: String,
    cursor: i64,
    tries: i64,
    due: i64,
    pub error: String,
}

pub fn hooks(store: &Store) -> Vec<Hook> {
    store
        .read("SELECT id,url,secret,kinds,cursor,tries,due,error FROM hooks ORDER BY url, id", [], |r| {
            Ok(Hook { id: r.get(0)?, url: r.get(1)?, secret: r.get(2)?, kinds: r.get(3)?, cursor: r.get(4)?, tries: r.get(5)?, due: r.get(6)?, error: r.get(7)? })
        })
        .unwrap_or_default()
}

/// I messaggi non devono viaggiare in chiaro: senza https si chiama solo questo computer.
fn callable(url: &str) -> bool {
    let Ok(uri) = url.parse::<ureq::http::Uri>() else { return false };
    let Some(authority) = uri.authority().filter(|a| !a.as_str().contains('@')) else { return false };
    let here = matches!(authority.host(), "localhost" | "127.0.0.1" | "[::1]");
    uri.scheme_str() == Some("https") || (uri.scheme_str() == Some("http") && here)
}

pub fn add_hook(store: &Store, url: &str, kinds: &[&str]) -> Outcome<Hook> {
    let url = url.trim();
    if !callable(url) {
        return fault(400, t!("l'indirizzo deve iniziare con https://, oppure con http://localhost", "the address must start with https://, or with http://localhost"));
    }
    if let Some(wrong) = kinds.iter().find(|k| !KINDS.contains(k)) {
        return fault(400, tf!("evento sconosciuto: {wrong}", "unknown event: {wrong}"));
    }
    let secret = secret()?;
    let hook = Hook {
        id: secret[..12].into(), url: url.into(), secret: secret[12..].into(), kinds: kinds.join(","), cursor: last_event(store), tries: 0, due: 0, error: String::new(),
    };
    store.run("INSERT INTO hooks(id,url,secret,kinds,cursor) VALUES(?1,?2,?3,?4,?5)", (&hook.id, &hook.url, &hook.secret, &hook.kinds, hook.cursor))?;
    Ok(hook)
}

pub fn remove_hook(store: &Store, id: &str) -> Outcome<()> {
    if store.read("DELETE FROM hooks WHERE id=?1 RETURNING id", [id], |_| Ok(()))?.is_empty() {
        return fault(404, t!("richiamo non trovato", "webhook not found"));
    }
    Ok(())
}

fn show_hook(hook: &Hook) -> Value {
    let kinds: Vec<&str> = if hook.kinds.is_empty() { KINDS.to_vec() } else { hook.kinds.split(',').collect() };
    json!({"id": hook.id, "url": hook.url, "events": kinds, "last_event": hook.cursor, "error": (!hook.error.is_empty()).then_some(&hook.error)})
}

/// La firma: chi riceve controlla che il richiamo venga davvero da qui.
fn sign(secret: &str, body: &str) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("ogni lunghezza va bene");
    mac.update(body.as_bytes());
    format!("sha256={}", hex(&mac.finalize().into_bytes()))
}

fn call(agent: &ureq::Agent, hook: &Hook, event: &Event, body: &str) -> anyhow::Result<()> {
    agent
        .post(&hook.url)
        .header("Content-Type", "application/json")
        .header("User-Agent", concat!("Piuma/", env!("CARGO_PKG_VERSION")))
        .header("X-Piuma-Event", &event.kind)
        .header("X-Piuma-Signature", &sign(&hook.secret, body))
        .send(body)?;
    Ok(())
}

fn call_hooks(hub: &Arc<Hub>) {
    // Un rinvio verso un altro indirizzo non si segue: riceverebbe messaggi che non gli spettano.
    let config = ureq::Agent::config_builder().max_redirects(0).max_redirects_will_error(true).timeout_global(Some(Duration::from_secs(10))).build();
    let agent = ureq::Agent::new_with_config(config);
    let (mut seen, mut turn, mut was_on) = (0, 0u32, true);
    loop {
        std::thread::sleep(Duration::from_millis(250));
        turn = turn.wrapping_add(1);
        let revision = hub.revision();
        if revision == seen && !turn.is_multiple_of(20) {
            continue;
        }
        seen = revision;
        let on = enabled(&hub.store);
        if !on {
            // Spenta l'API, di ciò che è passato non resta traccia.
            if std::mem::replace(&mut was_on, false) {
                let _ = hub.store.run("DELETE FROM events", []);
            }
            continue;
        }
        was_on = true;
        if turn.is_multiple_of(20) {
            let _ = hub.store.run("DELETE FROM events WHERE ts<?1", [now() - KEPT]);
        }
        for hook in hooks(&hub.store).iter().filter(|h| h.due <= now()) {
            if let Err(e) = deliver(&hub.store, &agent, hook) {
                eprintln!("api: {e:#}");
            }
        }
    }
}

/// Consegna in ordine. Se il programma non risponde ci si ferma lì, e si riprova sempre più di rado.
fn deliver(store: &Store, agent: &ureq::Agent, hook: &Hook) -> anyhow::Result<()> {
    for event in events(store, hook.cursor, 50)? {
        let wanted = hook.kinds.is_empty() || hook.kinds.split(',').any(|k| k == event.kind);
        if wanted && let Err(e) = call(agent, hook, &event, &tell(store, &event).to_string()) {
            let wait = (5 * 2i64.pow(hook.tries.clamp(0, 10) as u32)).min(600);
            return store.run("UPDATE hooks SET tries=tries+1, due=?2, error=?3 WHERE id=?1", (&hook.id, now() + wait, format!("{e:#}")));
        }
        store.run("UPDATE hooks SET cursor=?2, tries=0, due=0, error='' WHERE id=?1", (&hook.id, event.seq))?;
    }
    Ok(())
}

// ---- il server ----

fn listen(hub: &Arc<Hub>) {
    let say = |problem: Option<String>| {
        let mut said = PROBLEM.lock().unwrap_or_else(|p| p.into_inner());
        if *said != problem {
            *said = problem;
            drop(said);
            hub.changed();
        }
    };
    loop {
        if !enabled(&hub.store) {
            say(None);
            std::thread::sleep(Duration::from_secs(1));
            continue;
        }
        let port = port(&hub.store);
        // Solo questo computer: dalla rete non si raggiunge.
        let server = match Server::http((Ipv4Addr::LOCALHOST, port)) {
            Ok(server) => server,
            Err(e) => {
                eprintln!("api: {e}");
                say(Some(tf!("La porta {port} è già usata da un altro programma: scegline un'altra.", "Port {port} is already used by another program: choose another one.")));
                std::thread::sleep(Duration::from_secs(2));
                continue;
            }
        };
        say(None);
        while enabled(&hub.store) && self::port(&hub.store) == port {
            let Ok(Some(request)) = server.recv_timeout(Duration::from_millis(500)) else { continue };
            if CALLERS.fetch_add(1, Ordering::Relaxed) >= MOST_CALLERS {
                CALLERS.fetch_sub(1, Ordering::Relaxed);
                reply(request, 503, &json!({"error": t!("troppe richieste insieme", "too many requests at once")}));
                continue;
            }
            let hub = hub.clone();
            std::thread::spawn(move || {
                serve(&hub, request);
                CALLERS.fetch_sub(1, Ordering::Relaxed);
            });
        }
    }
}

fn reply(request: Request, code: u16, body: &Value) {
    let kind = Header::from_bytes("Content-Type", "application/json; charset=utf-8").expect("intestazione fissa");
    let _ = request.respond(Response::from_string(body.to_string()).with_status_code(code).with_header(kind));
}

fn serve(hub: &Hub, mut request: Request) {
    let (code, body) = match handle(hub, &mut request) {
        Ok((code, body)) => (code, body),
        Err(Fault(code, error)) => (code, json!({"error": error})),
    };
    reply(request, code, &body);
}

fn header<'a>(request: &'a Request, name: &'static str) -> Option<&'a str> {
    request.headers().iter().find(|h| h.field.equiv(name)).map(|h| h.value.as_str())
}

/// La chiave giusta, e nessuna pagina web di mezzo: un sito aperto nel browser può raggiungere questo indirizzo.
fn admitted(store: &Store, origin: Option<&str>, host: Option<&str>, authorization: Option<&str>) -> Outcome<()> {
    let host = host.unwrap_or_default().rsplit_once(':').map_or(host.unwrap_or_default(), |(name, _)| name);
    if origin.is_some() || !matches!(host, "127.0.0.1" | "localhost") {
        return fault(403, t!("le pagine web non possono usare questa API", "web pages can't use this API"));
    }
    let given = authorization.and_then(|a| a.strip_prefix("Bearer ")).unwrap_or_default();
    // Confrontando le impronte, il tempo non dice quanto della chiave è giusto.
    if Sha256::digest(given.trim()) != Sha256::digest(token(store)?) {
        return fault(401, t!("chiave mancante o sbagliata", "missing or wrong key"));
    }
    Ok(())
}

fn handle(hub: &Hub, request: &mut Request) -> Outcome<(u16, Value)> {
    admitted(&hub.store, header(request, "Origin"), header(request, "Host"), header(request, "Authorization"))?;
    let (path, query) = request.url().split_once('?').map_or((request.url().to_string(), String::new()), |(p, q)| (p.into(), q.into()));
    let method = request.method().clone();
    let arguments = if method == Method::Post {
        let mut body = String::new();
        let read = request.as_reader().take(LARGEST_BODY + 1).read_to_string(&mut body);
        if body.len() as u64 > LARGEST_BODY {
            return fault(413, t!("richiesta troppo grande", "request too large"));
        }
        let parsed: Option<Value> = read.ok().and_then(|_| serde_json::from_str(&body).ok());
        parsed.filter(Value::is_object).ok_or_else(|| Fault(400, t!("serve un oggetto JSON", "a JSON object is needed").into()))?
    } else {
        form_urlencoded::parse(query.as_bytes()).map(|(k, v)| (k.into_owned(), Value::String(v.into_owned()))).collect::<serde_json::Map<_, _>>().into()
    };
    route(hub, &method, path.trim_end_matches('/'), &arguments)
}

fn route(hub: &Hub, method: &Method, path: &str, arguments: &Value) -> Outcome<(u16, Value)> {
    let store = &hub.store;
    let chat = || place(store, arguments);
    Ok((200, match (method, path) {
        (Method::Get, "/v1/accounts") => store
            .accounts()?
            .into_iter()
            .map(|a| json!({"id": a.id, "name": a.label, "network": a.network.code(), "connected": matches!(hub.status(&a.id), Some(crate::hub::Status::Online))}))
            .collect(),
        (Method::Get, "/v1/chats") => {
            let unread = matches!(arguments["unread"].as_str(), Some("1" | "true"));
            let found = store.chats(arguments["account"].as_str(), arguments["search"].as_str().unwrap_or_default(), Section::Chats, if unread { 5000 } else { limit(arguments, 50) })?;
            found.iter().filter(|c| !unread || c.unread != 0).take(limit(arguments, 50)).map(show_chat).collect()
        }
        (Method::Get, "/v1/messages") => {
            let chat = chat()?;
            match arguments["id"].as_str() {
                Some(id) => show(store, &chat, &message(store, &chat, id)?),
                None => store.messages(&chat.account, &chat.id, limit(arguments, 50))?.iter().map(|m| show(store, &chat, m)).collect(),
            }
        }
        (Method::Get, "/v1/search") => {
            let found = store.search_everywhere(text(arguments, "text")?, limit(arguments, 50))?;
            found.iter().filter_map(|(a, c, m)| store.chat(a, c).map(|chat| json!({"chat": show_chat(&chat), "message": show(store, &chat, m)}))).collect()
        }
        (Method::Get, "/v1/people") => {
            people(hub, &chat()?)?.iter().filter(|m| m.id != EVERYONE).map(|m| json!({"id": m.id, "name": m.name, "admin": m.admin, "me": m.me})).collect()
        }
        (Method::Get, "/v1/events") => {
            let number = |key: &str| arguments[key].as_str().and_then(|v| v.parse::<i64>().ok());
            let after = number("after").unwrap_or_else(|| last_event(store));
            let (until, mut found) = (Instant::now() + Duration::from_secs(number("wait").unwrap_or(0).clamp(0, 60) as u64), events(store, after, limit(arguments, 100))?);
            while found.is_empty() && Instant::now() < until && enabled(store) {
                std::thread::sleep(Duration::from_millis(200));
                found = events(store, after, limit(arguments, 100))?;
            }
            json!({"next": found.last().map_or(after, |e| e.seq), "events": found.iter().map(|e| tell(store, e)).collect::<Value>()})
        }
        (Method::Get, "/v1/webhooks") => hooks(store).iter().map(show_hook).collect(),
        (Method::Post, "/v1/webhooks") => {
            let kinds: Vec<&str> = arguments["events"].as_array().map(|k| k.iter().map(|k| k.as_str().unwrap_or_default()).collect()).unwrap_or_default();
            let hook = add_hook(store, text(arguments, "url")?, &kinds)?;
            hub.changed();
            let mut shown = show_hook(&hook);
            // Solo adesso: poi si rivede dalle impostazioni di Piuma.
            shown["secret"] = json!(hook.secret);
            return Ok((201, shown));
        }
        (Method::Delete, "/v1/webhooks") => {
            remove_hook(store, text(arguments, "id")?)?;
            hub.changed();
            json!({"removed": true})
        }
        (Method::Post, "/v1/messages") => return Ok((202, write(hub, By::Program, "send", arguments)?)),
        (Method::Post, "/v1/reactions") => return Ok((202, write(hub, By::Program, "react", arguments)?)),
        (Method::Post, "/v1/edit") => return Ok((202, write(hub, By::Program, "edit", arguments)?)),
        (Method::Post, "/v1/delete") => return Ok((202, write(hub, By::Program, "delete", arguments)?)),
        (Method::Post, "/v1/read") => return Ok((202, write(hub, By::Program, "read", arguments)?)),
        _ => return fault(404, t!("indirizzo sconosciuto: vedi la guida dell'API", "unknown address: see the API guide")),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    const GROUP: &str = "1@g.us";

    fn hub() -> Arc<Hub> {
        let store = Store::in_memory().unwrap();
        store.add_account(Network::WhatsApp).unwrap();
        store.add_account(Network::Telegram).unwrap();
        let (wa, tg) = accounts(&store);
        receive(&store, &wa, GROUP, "A", "ciao a tutti");
        receive(&store, &tg, "7", "5", "da Telegram");
        store.set_setting(ENABLED, "1").unwrap();
        Hub::new(store, std::env::temp_dir(), Default::default())
    }

    fn accounts(store: &Store) -> (String, String) {
        let all = store.accounts().unwrap();
        (all[0].id.clone(), all[1].id.clone())
    }

    fn receive(store: &Store, account: &str, chat: &str, id: &str, text: &str) {
        let msg = Msg { id: id.into(), ts: now(), sender: "39333@s.whatsapp.net".into(), text: text.into(), status: 1, ..Default::default() };
        store.put_message(account, chat, &msg, true).unwrap();
    }

    fn member(id: &str, name: &str) -> Member {
        Member { id: format!("{id}@s.whatsapp.net"), name: name.into(), address: format!("{id}9@lid"), ..Default::default() }
    }

    fn kinds(store: &Store) -> Vec<String> {
        events(store, 0, 100).unwrap().into_iter().map(|e| e.kind).collect()
    }

    fn code(outcome: Outcome) -> u16 {
        outcome.map_or_else(|e| e.0, |_| 200)
    }

    #[test]
    fn gli_eventi_raccontano_la_vita_di_un_messaggio() {
        let hub = hub();
        let store = &hub.store;
        let (wa, _) = accounts(store);
        assert!(kinds(store).is_empty(), "con l'API spenta non si conserva niente");
        receive(store, &wa, GROUP, "B", "uno");
        receive(store, &wa, GROUP, "B", "uno");
        let old = Msg { id: "vecchio".into(), ts: now() - 3 * 86400, text: "x".into(), ..Default::default() };
        store.put_message(&wa, GROUP, &old, false).unwrap();
        store.edit(&wa, GROUP, "B", "due").unwrap();
        store.mark_deleted(&wa, GROUP, "B").unwrap();
        assert_eq!(kinds(store), ["message.received", "message.edited", "message.deleted"]);
        let told = tell(store, &events(store, 0, 1).unwrap()[0]);
        assert!(told["message"]["text"].is_null(), "ciò che è stato eliminato non esce più");

        let sent = write(&hub, By::Program, "send", &json!({"account": wa, "chat": GROUP, "text": "ok"})).unwrap();
        let id = sent["id"].as_str().unwrap();
        assert_eq!(kinds(store).len(), 3, "in attesa non è ancora inviato");
        store.advance_status(&wa, GROUP, id, delivery::SENT).unwrap();
        store.advance_status(&wa, GROUP, id, delivery::READ).unwrap();
        hub.reacted(&wa, GROUP, id, now(), "39333@s.whatsapp.net", "👍");
        assert_eq!(kinds(store)[3..], ["message.sent", "message.read", "reaction"]);
        let last = tell(store, events(store, 0, 100).unwrap().last().unwrap());
        assert_eq!((last["reaction"]["emoji"].as_str(), last["message"]["text"].as_str()), (Some("👍"), Some("ok")));
        store.set_setting(ENABLED, "0").unwrap();
        receive(store, &wa, GROUP, "C", "tre");
        assert_eq!(kinds(store).len(), 6);
    }

    #[test]
    fn il_numero_provvisorio_di_telegram_si_ritrova() {
        let hub = hub();
        let (_, tg) = accounts(&hub.store);
        let sent = write(&hub, By::Program, "send", &json!({"account": tg, "chat": "7", "text": "ok"})).unwrap();
        let id = sent["id"].as_str().unwrap();
        hub.store.run("UPDATE messages SET id='6', status=1 WHERE id=?1", [id]).unwrap();
        let chat = hub.store.chat(&tg, "7").unwrap();
        assert_eq!(message(&hub.store, &chat, id).unwrap().id, "6");
        assert_eq!(tell(&hub.store, &events(&hub.store, 0, 9).unwrap()[0])["previous_id"], json!(id));
    }

    #[test]
    fn le_menzioni_indicano_una_persona_sola() {
        let people = [member("1", "Anna Rossi"), member("2", "Luca"), member("3", "Luca")];
        let tagged = mentioned(&people, &["@anna rossi"]).unwrap();
        assert_eq!(tag("fatto".into(), &tagged, Network::WhatsApp), ("@19 fatto".into(), vec!["19@lid".into()]));
        assert_eq!(tag("per @Anna Rossi".into(), &tagged, Network::Telegram), ("per @Anna Rossi".into(), vec!["Anna Rossi\u{1f}19@lid".into()]));
        assert_eq!(mentioned(&people, &["Luca"]).unwrap_err().0, 409);
        assert_eq!(mentioned(&people, &["Marta"]).unwrap_err().0, 404);
        assert_eq!(mentioned(&people, &["2@s.whatsapp.net"]).unwrap()[0].1, "29@lid");
    }

    #[test]
    fn un_ai_ha_meno_permessi_di_un_programma() {
        let hub = hub();
        let (wa, tg) = accounts(&hub.store);
        let ask = |by, name, extra: Value| {
            let mut arguments = json!({"account": wa, "chat": GROUP, "text": "ciao"});
            arguments.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            code(write(&hub, by, name, &arguments))
        };
        hub.store.set_setting(crate::mcp::ENABLED, "1").unwrap();
        assert_eq!(ask(By::Ai, "send", json!({})), 403, "l'invio ha un permesso suo");
        hub.store.set_setting(crate::mcp::WRITES, "1").unwrap();
        assert_eq!(ask(By::Ai, "send", json!({})), 200);
        assert_eq!(ask(By::Ai, "send", json!({"file": "/etc/hosts"})), 403);
        assert_eq!(ask(By::Ai, "send", json!({"account": tg, "chat": "7"})), 403);
        assert_eq!(ask(By::Ai, "delete", json!({"id": "A"})), 403);
        assert_eq!(ask(By::Program, "send", json!({"account": tg, "chat": "7"})), 200);
        assert_eq!(ask(By::Program, "send", json!({"text": " "})), 400);
        assert_eq!(ask(By::Program, "send", json!({"chat": "mai vista"})), 404);
        assert_eq!(ask(By::Program, "delete", json!({"id": "A"})), 403, "non è un messaggio proprio");
        assert_eq!(ask(By::Program, "read", json!({})), 503, "senza collegamento lo si dice");
    }

    #[test]
    fn un_ai_invia_tramite_piuma_aperta() {
        let path = std::env::temp_dir().join(format!("piuma-api-{}.db", std::process::id()));
        let gone = || for end in ["", "-wal", "-shm"] { let _ = std::fs::remove_file(format!("{}{end}", path.display())); };
        gone();
        let store = Store::open(&path).unwrap();
        let wa = store.add_account(Network::WhatsApp).unwrap().id;
        receive(&store, &wa, GROUP, "A", "ciao");
        for key in [crate::mcp::ENABLED, crate::mcp::WRITES] {
            store.set_setting(key, "1").unwrap();
        }
        let theirs = Store::open_shared(&path).unwrap();
        let ask = json!({"account": wa, "chat": GROUP, "text": "arrivo"});
        assert!(entrust(&theirs, "send", &ask).is_err(), "a Piuma chiusa non si invia");
        let hub = Hub::new(store, std::env::temp_dir(), Default::default());
        let desk = hub.clone();
        std::thread::spawn(move || requests(&desk));
        std::thread::sleep(Duration::from_millis(500));
        assert_eq!(hub.store.messages(&wa, GROUP, 9).unwrap().len(), 1, "né si invia più tardi");
        let sent = entrust(&theirs, "send", &ask).unwrap();
        assert_eq!(hub.store.message(&wa, GROUP, sent["id"].as_str().unwrap()).unwrap().text, "arrivo");
        assert!(entrust(&theirs, "delete", &ask).is_err());
        gone();
    }

    #[test]
    fn solo_chi_ha_la_chiave_e_nessuna_pagina_web() {
        let store = Store::in_memory().unwrap();
        let key = format!("Bearer {}", token(&store).unwrap());
        let ask = |origin, host, key: Option<&str>| admitted(&store, origin, host, key).map_or_else(|e| e.0, |()| 200);
        let here = Some("127.0.0.1:48426");
        assert_eq!(ask(None, here, Some(&key)), 200);
        assert_eq!(ask(None, here, None), 401);
        assert_eq!(ask(None, here, Some("Bearer ")), 401);
        assert_eq!(ask(Some("https://example.com"), here, Some(&key)), 403);
        assert_eq!(ask(None, Some("evil.example:48426"), Some(&key)), 403);
        new_token(&store).unwrap();
        assert_eq!(ask(None, here, Some(&key)), 401, "la chiave cambiata non vale più");
    }

    #[test]
    fn i_richiami_vanno_solo_dove_i_messaggi_sono_al_sicuro() {
        for (url, good) in [
            ("https://example.com/a?b=c", true), ("http://localhost:5678/x", true), ("http://127.0.0.1/x", true), ("http://example.com", false),
            ("http://localhost.example.com", false), ("http://localhost@example.com", false), ("ftp://localhost", false), ("ciao", false),
        ] {
            assert_eq!(callable(url), good, "{url}");
        }
        // Dalla RFC 4231, caso 2.
        assert_eq!(sign("Jefe", "what do ya want for nothing?"), "sha256=5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843");
    }

    #[test]
    fn dal_server_ai_richiami() {
        let hub = hub();
        let (wa, _) = accounts(&hub.store);
        let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        set_port(&hub.store, free).unwrap();
        let key = token(&hub.store).unwrap();
        let (server, caller) = (hub.clone(), hub.clone());
        std::thread::spawn(move || listen(&server));
        std::thread::spawn(move || call_hooks(&caller));
        let agent = ureq::Agent::new_with_config(ureq::Agent::config_builder().http_status_as_error(false).build());
        let read = |mut answer: ureq::http::Response<ureq::Body>| (answer.status().as_u16(), serde_json::from_str::<Value>(&answer.body_mut().read_to_string().unwrap()).unwrap());
        let url = |path: &str| format!("http://127.0.0.1:{free}/v1/{path}");
        let get = |path: &str| read(agent.get(url(path)).header("Authorization", format!("Bearer {key}")).call().unwrap());
        let post = |path: &str, body: Value| read(agent.post(url(path)).header("Authorization", format!("Bearer {key}")).send(body.to_string()).unwrap());
        for _ in 0..50 {
            if agent.get(url("accounts")).call().is_ok() { break }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(read(agent.get(url("accounts")).call().unwrap()).0, 401);
        assert_eq!(get("accounts").1.as_array().unwrap().len(), 2);
        assert_eq!(get("chats?search=nessuna").1, json!([]));
        let (_, found) = get(&format!("messages?account={wa}&chat=1%40g.us"));
        assert_eq!(found[0]["text"], json!("ciao a tutti"));
        assert_eq!(get("altro").0, 404);
        assert_eq!(post("messages", json!([])).0, 400);

        // Chi riceve i richiami: la prima volta è guasto, e l'evento deve tornare.
        let receiver = Server::http("127.0.0.1:0").unwrap();
        let target = format!("http://{}/hook", receiver.server_addr());
        let (code, hook) = post("webhooks", json!({"url": target, "events": ["message.received"]}));
        assert_eq!(code, 201);
        assert!(get("webhooks").1[0]["secret"].is_null());
        let (code, sent) = post("messages", json!({"account": wa, "chat": GROUP, "text": "dall'API"}));
        assert_eq!((code, sent["status"].as_str()), (202, Some("pending")));
        receive(&hub.store, &wa, GROUP, "Z", "in arrivo");
        hub.changed();
        for (turn, status) in [(0, 500), (1, 200)] {
            let mut called = receiver.recv_timeout(Duration::from_secs(15)).unwrap().expect("il richiamo arriva");
            let mut body = String::new();
            called.as_reader().read_to_string(&mut body).unwrap();
            assert_eq!(header(&called, "X-Piuma-Signature"), Some(sign(hook["secret"].as_str().unwrap(), &body).as_str()));
            assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["message"]["text"], json!("in arrivo"), "giro {turn}");
            called.respond(Response::empty(status)).unwrap();
        }
        assert!(receiver.recv_timeout(Duration::from_secs(1)).unwrap().is_none(), "consegnato una volta sola");
        let (_, waited) = get("events?after=0&wait=5");
        assert_eq!(waited["events"][0]["type"], json!("message.received"));
        assert_eq!(get(&format!("events?after={}", waited["next"])).1["events"], json!([]));
        let gone = agent.delete(url(&format!("webhooks?id={}", hook["id"].as_str().unwrap()))).header("Authorization", format!("Bearer {key}")).call().unwrap();
        assert_eq!((gone.status().as_u16(), hooks(&hub.store).len()), (200, 0));
    }
}
