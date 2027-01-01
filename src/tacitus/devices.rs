//! Gli altri dispositivi della stessa identità: si parlano su un canale cifrato tutto loro, che il server non legge.
//! Da lì arriva la cronologia, e ognuno racconta agli altri che cosa ha fatto.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::{Duration, Instant};

use aes_gcm::aead::{Aead, Payload};
use aes_gcm::{Aes256Gcm, KeyInit, Nonce};
use anyhow::{Context, Result, anyhow, bail};
use hkdf::Hkdf;
use serde_json::{Value, json};
use sha2::{Digest, Sha256, Sha384};
use tacitus_protocol as wire;
use tacitus_protocol::HybridKemKeypair;
use tokio::sync::oneshot;

use super::content::{self, Item};
use super::personal::NOTES;
use super::portraits::Portrait;
use super::{Line, Me, Receipt, STALLED, State, decode, encode, keep, kept, now, now_ms, random, raw, text};
use crate::store::{self, Kind, ME, Msg, Store, delivery, role};

const FRAME: &[u8] = b"tacitus/device-sync-frame/v5";
/// Quanto si raccontano gli altri dispositivi in un pezzo solo.
const ENTRIES: usize = 25;
const PIECE: usize = 40_000;
/// Le ultime cose fatte qui, da ripetere a chi non c'era.
const LOG: usize = 500;
/// Dopo questo silenzio la cronologia si considera arrivata tutta.
const QUIET: Duration = Duration::from_secs(20);
/// Quanto si aspetta un file da un altro dispositivo.
const FILE: Duration = Duration::from_secs(60);
const LARGEST: usize = 64 * 1024 * 1024;

#[derive(Default)]
pub struct Devices {
    peers: HashMap<String, Peer>,
    /// Codici già visti: un messaggio registrato e rimandato non vale.
    seen: HashSet<String>,
    last_stamp: u64,
    diary: Diary,
    /// Quando è arrivato l'ultimo pezzo di cronologia.
    copying: Option<Instant>,
    files: HashMap<String, oneshot::Sender<Result<Vec<u8>>>>,
    arriving: HashMap<String, Arriving>,
    /// Arrivati prima dell'elenco dei dispositivi: chi li manda si sa solo dopo.
    early: Vec<(String, String)>,
    /// Gruppi appena conosciuti, in cui bisogna ancora presentarsi.
    joining: Vec<String>,
    losing: Vec<String>,
}

#[derive(Default)]
struct Peer {
    online: bool,
    offer: Option<Offer>,
    key: Option<[u8; 32]>,
    stamp: u64,
}

struct Offer {
    kem: HybridKemKeypair,
    nonce: String,
    frame: String,
    at: Instant,
}

/// Un file che arriva a pezzi.
struct Arriving {
    asset: String,
    from: String,
    sha256: String,
    size: usize,
    pieces: usize,
    next: usize,
    data: Vec<u8>,
}

/// Una cosa arrivata da altri, da raccontare appena lo stato è libero.
pub struct Heard {
    pub chat: String,
    pub id: String,
    pub news: News,
}

pub enum News {
    Message(u64),
    Edit,
    Vote(String),
    Reaction(String, String),
    Pin(String, Option<u64>),
}

/// A che punto è ogni dispositivo. Resta su disco.
#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
struct Diary {
    /// Falso finché l'identità vive solo qui: allora non c'è niente da raccontare.
    linked: bool,
    /// La cronologia è arrivata tutta.
    copied: bool,
    /// Si è chiesto anche quali chat sono fissate e archiviate: fino alla 0.11 non si faceva.
    #[serde(default)]
    habits: bool,
    /// E da chi si accettano le foto.
    #[serde(default)]
    consents: bool,
    seq: u64,
    wall: u64,
    counter: u64,
    seen: BTreeMap<String, u64>,
}

/// Una cosa fatta qui, con il file che la accompagna.
#[derive(serde::Serialize, serde::Deserialize)]
struct Deed {
    entry: Value,
    attachment: Option<Value>,
}

impl Devices {
    pub fn knows_habits(&self) -> bool {
        self.diary.linked && self.diary.habits
    }

    /// Gli altri dispositivi della stessa identità.
    pub fn siblings(&self) -> Vec<String> {
        self.peers.keys().cloned().collect()
    }

    pub fn join_later(&mut self, gid: &str) {
        if !self.joining.iter().any(|g| g == gid) {
            self.joining.push(gid.into());
        }
    }

    /// Vero mentre un dispositivo appena collegato aspetta la cronologia: le chat vecchie non sono novità.
    pub fn catching_up(&self, me: &Me) -> bool {
        !me.pkcs8.is_empty() && !self.diary.copied
    }

    pub fn lose(&mut self, gid: &str) {
        self.losing.push(gid.into());
    }
}

pub fn load(store: &Store, account: &str, me: &Me) -> Result<Devices> {
    let diary = kept(store, account, "diary")?.into_iter().next().and_then(|(_, value)| serde_json::from_str(&value).ok());
    let mut diary: Diary = diary.unwrap_or_default();
    diary.linked |= !me.pkcs8.is_empty();
    Ok(Devices { diary, ..Default::default() })
}

fn derive(salt: &[u8], secret: &[u8], info: &[u8]) -> Result<[u8; 32]> {
    let mut key = [0; 32];
    Hkdf::<Sha384>::new(Some(salt), secret).expand(info, &mut key).map_err(|e| anyhow!("{e}"))?;
    Ok(key)
}

/// La chiave che tutti i dispositivi ricavano dall'identità: serve per lasciare un messaggio a chi non è collegato.
fn account_key(me: &Me) -> Result<[u8; 32]> {
    if me.pkcs8.is_empty() {
        bail!("identità nata qui");
    }
    derive(b"tacitus/account-sync/v5", &[&me.pkcs8[..], &me.key.mldsa_seed()[..]].concat(), me.id.as_bytes())
}

fn session_info(me: &str, initiator: &str, responder: &str, offer: &str, answer: &str) -> String {
    format!("tacitus/device-sync-aes/v5|{me}|{initiator}|{responder}|{offer}|{answer}")
}

fn close(key: &[u8; 32], version: Value, about: &[u8], envelope: &Value) -> Result<String> {
    let iv = random::<12>()?;
    let cipher = Aes256Gcm::new_from_slice(key).map_err(|e| anyhow!("{e}"))?;
    let sealed = cipher.encrypt(&Nonce::from(iv), Payload { msg: envelope.to_string().as_bytes(), aad: about }).map_err(|e| anyhow!("{e}"))?;
    Ok(json!({"v": version, "iv": encode(&iv), "ct": encode(&sealed)}).to_string())
}

fn unclose(key: &[u8; 32], about: &[u8], body: &Value) -> Result<Value> {
    let iv: [u8; 12] = decode(&body["iv"])?.try_into().map_err(|_| anyhow!("iv"))?;
    let cipher = Aes256Gcm::new_from_slice(key).map_err(|e| anyhow!("{e}"))?;
    let open = cipher.decrypt(&Nonce::from(iv), Payload { msg: &decode(&body["ct"])?, aad: about }).map_err(|_| anyhow!("messaggio illeggibile"))?;
    Ok(serde_json::from_slice(&open)?)
}

fn offer_payload(me: &str, device: &str, ek: &[u8], nonce: &[u8], stamp: u64) -> Vec<u8> {
    [b"tacitus/device-sync-pq/offer/v5", format!("|{me}|{device}|").as_bytes(), ek, nonce, format!("|{stamp}").as_bytes()].concat()
}

fn answer_payload(me: &str, responder: &str, initiator: &str, ct: &[u8], offer: &[u8], nonce: &[u8], stamp: u64) -> Vec<u8> {
    [b"tacitus/device-sync-pq/answer/v5", format!("|{me}|{responder}|{initiator}|").as_bytes(), ct, offer, nonce, format!("|{stamp}").as_bytes()].concat()
}

/// Come il browser racconta un messaggio, dal modo in cui Piuma lo conserva. Con il file, se c'è.
/// Di chi scrive serve il nome scelto da lui, non quello in rubrica; di un voto, solo quello appena dato.
fn told(msg: &Msg, at: u64, author: Option<(&str, &str)>, vote: Option<(&str, Vec<usize>)>) -> (Value, Option<Value>) {
    let kept: Value = serde_json::from_slice(&msg.raw).unwrap_or_default();
    let mut words = msg.text.clone();
    let mut said = json!({"id": msg.id, "direzione": if msg.from_me { "inviato" } else { "ricevuto" }, "creatoIl": at});
    let mut attachment = None;
    let mut content = kept.clone();
    if let Some(content) = content.as_object_mut() {
        content.remove("type");
    }
    match kept["type"].as_str().unwrap_or_default() {
        "chat.voice" => {
            words.clear();
            said["vocale"] = content;
        }
        "chat.contact" => {
            words.clear();
            said["contattoCondiviso"] = content;
        }
        "group.poll" => {
            let mut poll = json!({"opzioni": kept["options"], "voti": {}});
            let several = kept["multiple"] == true;
            if several {
                poll["multipla"] = json!(true);
            }
            if let Some((who, picks)) = vote {
                match &picks[..] {
                    [] => poll["ritiri"] = json!({who: now_ms()}),
                    [one] => poll["voti"][who] = json!({"scelta": one, "votatoIl": now_ms()}),
                    [one, more @ ..] => poll["voti"][who] = json!({"scelta": one, "altreScelte": more, "votatoIl": now_ms()}),
                }
            }
            said["sondaggio"] = poll;
        }
        "chat.attachment" => {
            words = text(&kept["caption"]);
            match kept["sizes"].as_array() {
                Some(sizes) => said["album"] = json!({"id": kept["id"], "count": sizes.len()}),
                None => said["file"] = kept["file"].clone(),
            }
            let mut manifest = kept.clone();
            manifest["caption"] = json!("");
            attachment = Some(manifest);
        }
        _ => {
            if kept["replyTo"].is_object() {
                said["rispostaA"] = kept["replyTo"].clone();
            }
            if author.is_some() && kept["mentions"].is_array() {
                said["menzioni"] = kept["mentions"].clone();
            }
        }
    }
    said["testo"] = json!(words);
    if msg.edited {
        said["modificatoIl"] = json!(now_ms());
    }
    if let Some((id, nickname)) = author {
        said["mittenteId"] = json!(id);
        said["mittenteNickname"] = json!(nickname);
    }
    (said, attachment)
}

/// Il contrario: un messaggio raccontato dal browser, come se fosse arrivato adesso. Senza il file si sa solo che c'era.
fn heard(said: &Value, attachment: Option<&Value>) -> Vec<Msg> {
    let words = text(&said["testo"]);
    let content = if let Some(voice) = said["vocale"].as_object() {
        let mut voice = Value::Object(voice.clone());
        voice["type"] = json!("chat.voice");
        voice
    } else if said["contattoCondiviso"].is_object() {
        json!({"type": "chat.contact", "tacitusId": said["contattoCondiviso"]["tacitusId"], "nickname": said["contattoCondiviso"]["nickname"]})
    } else if said["sondaggio"].is_object() {
        json!({"type": "group.poll", "question": words, "options": said["sondaggio"]["opzioni"], "multiple": said["sondaggio"]["multipla"] == true})
    } else if let Some(count) = said["album"]["count"].as_u64() {
        let sizes = attachment.map_or_else(|| json!(vec![0; count.min(10) as usize]), |a| a["sizes"].clone());
        json!({"type": "chat.attachment", "id": said["album"]["id"], "caption": words, "sizes": sizes, "blocks": attachment.map(|a| &a["blocks"])})
    } else if said["file"].is_object() {
        json!({"type": "chat.attachment", "id": said["file"]["id"], "caption": words, "file": said["file"], "blocks": attachment.map(|a| &a["blocks"])})
    } else if said["rispostaA"].is_object() {
        json!({"type": "chat.reply", "text": words, "replyTo": said["rispostaA"]})
    } else {
        json!({"type": "chat.mention", "text": words})
    };
    match content::understand(&content.to_string()) {
        Item::Messages(messages) => messages,
        _ => Vec::new(),
    }
}

/// Le foto di un gruppo viaggiano in un pacco solo: quante sono, poi ognuna con la sua lunghezza.
fn unpack(packed: &[u8]) -> Result<Vec<&[u8]>> {
    let number = |at: usize| packed.get(at..at + 4).and_then(|b| b.try_into().ok()).map(|b| u32::from_be_bytes(b) as usize).context("pacco di foto");
    let mut at = 4;
    let mut photos = Vec::new();
    for _ in 0..number(0)?.min(10) {
        let size = number(at)?;
        photos.push(packed.get(at + 4..at + 4 + size).context("pacco di foto")?);
        at += 4 + size;
    }
    Ok(photos)
}

impl Line {
    fn keep_diary(&self, devices: &Devices) {
        let packed = serde_json::to_string(&devices.diary).unwrap_or_default();
        self.save(|c| keep(c, &self.account, "diary", "", &packed));
    }

    pub(super) fn device_frame(&self, kind: &str, frame: &Value) -> Result<()> {
        let mut state = self.state();
        let state = &mut *state;
        let device = text(&frame["device_id"]);
        match kind {
            "device.list.state" => {
                let gone: HashSet<String> = frame["revocations"].as_array().into_iter().flatten().map(|r| text(&r["target_device_id"])).collect();
                let listed = frame["devices"].as_array().into_iter().flatten();
                let now: HashMap<String, bool> = listed.map(|d| (text(&d["device_id"]), d["online"] == true)).filter(|(id, _)| *id != self.me.device && !gone.contains(id)).collect();
                state.devices.peers.retain(|id, _| now.contains_key(id));
                if !now.is_empty() && !state.devices.diary.linked {
                    state.devices.diary.linked = true;
                    self.keep_diary(&state.devices);
                }
                for (id, online) in now {
                    let known = state.devices.peers.get(&id).is_some_and(|p| p.online);
                    self.turns(state, &id, online, !known)?;
                }
                for (from, body) in std::mem::take(&mut state.devices.early) {
                    if state.devices.peers.contains_key(&from) && let Err(e) = self.sync(state, &from, &body) {
                        eprintln!("tacitus: dispositivi, arretrato: {e:#}");
                    }
                }
            }
            "device.presence" if device != self.me.device => self.turns(state, &device, frame["online"] == true, true)?,
            "device.authorized" => self.tell(json!({"type": "device.list"})),
            "device.revoked" => drop(state.devices.peers.remove(frame["target_device_id"].as_str().unwrap_or(&device))),
            "device.sync.received" => self.sync(state, &text(&frame["from_device_id"]), &text(&frame["body"]))?,
            _ => {}
        }
        Ok(())
    }

    /// Un dispositivo si collega o se ne va. Chi torna ha perso la chiave di prima: se ne concorda un'altra.
    fn turns(&self, state: &mut State, id: &str, online: bool, fresh: bool) -> Result<()> {
        let peer = state.devices.peers.entry(id.into()).or_default();
        peer.online = online;
        if !online || fresh {
            (peer.key, peer.offer) = (None, None);
        }
        if online && fresh { self.offer(&mut state.devices, id) } else { Ok(()) }
    }

    fn stamp(&self, devices: &mut Devices) -> u64 {
        devices.last_stamp = now_ms().max(devices.last_stamp + 1);
        devices.last_stamp
    }

    fn send_sync(&self, to: &str, kind: &str, body: String) {
        self.tell(json!({"type": "device.sync.send", "sync_kind": kind, "to_device_id": to, "body": body}));
    }

    fn offer(&self, devices: &mut Devices, to: &str) -> Result<()> {
        let kem = HybridKemKeypair::generate()?;
        let (ek, nonce, stamp) = (kem.encapsulation_key()?, random::<16>()?, self.stamp(devices));
        let signature = self.me.sign(&offer_payload(&self.me.id, &self.me.device, &ek, &nonce, stamp))?;
        let nonce = encode(&nonce);
        let frame = json!({"kind": "sync.pq.offer", "ephKemEk": encode(&ek), "handshakeNonce": nonce, "sessionTimestamp": stamp, "signature": encode(&signature)}).to_string();
        self.send_sync(to, "handshake", frame.clone());
        if let Some(peer) = devices.peers.get_mut(to) {
            peer.offer = Some(Offer { kem, nonce, frame, at: Instant::now() });
        }
        Ok(())
    }

    /// Firma dell'identità, codice mai visto e orologio che va avanti.
    fn genuine(&self, devices: &mut Devices, from: &str, body: &Value, payload: &[u8]) -> Result<()> {
        let stamp = body["sessionTimestamp"].as_u64().unwrap_or(0);
        let nonce = text(&body["handshakeNonce"]);
        let peer = devices.peers.get_mut(from).context("dispositivo sconosciuto")?;
        if stamp <= peer.stamp || devices.seen.contains(&nonce) {
            bail!("messaggio ripetuto");
        }
        wire::verify_hybrid_signature(&self.me.public, &[], payload, &decode(&body["signature"])?)?;
        peer.stamp = stamp;
        devices.seen.insert(nonce);
        Ok(())
    }

    fn sync(&self, state: &mut State, from: &str, body: &str) -> Result<()> {
        let (raw_body, body) = (body, serde_json::from_str::<Value>(body)?);
        let me = &self.me;
        if !state.devices.peers.contains_key(from) {
            // Un dispositivo appena aggiunto, o la coda di quando Piuma era chiusa: decide l'elenco aggiornato.
            if state.devices.early.is_empty() {
                self.tell(json!({"type": "device.list"}));
            }
            if state.devices.early.len() < LOG {
                state.devices.early.push((from.into(), raw_body.into()));
            }
            return Ok(());
        }
        match body["kind"].as_str() {
            Some("sync.pq.offer") => {
                let (ek, nonce, stamp) = (decode(&body["ephKemEk"])?, decode(&body["handshakeNonce"])?, body["sessionTimestamp"].as_u64().unwrap_or(0));
                self.genuine(&mut state.devices, from, &body, &offer_payload(&me.id, from, &ek, &nonce, stamp))?;
                let peer = state.devices.peers.get_mut(from).context("dispositivo")?;
                // Se ci si è salutati insieme, vale il saluto di uno solo.
                if let Some(offer) = peer.offer.as_ref().filter(|_| peer.key.is_none() && me.device.as_str() < from) {
                    self.send_sync(from, "handshake", offer.frame.clone());
                    return Ok(());
                }
                let (mine, theirs) = (random::<16>()?, text(&body["handshakeNonce"]));
                let info = session_info(&me.id, from, &me.device, &theirs, &encode(&mine));
                let (ct, secret) = HybridKemKeypair::encapsulate(&ek, info.as_bytes())?;
                (peer.key, peer.offer) = (Some(derive(b"tacitus/device-sync-salt/v5", &secret[..], info.as_bytes())?), None);
                let stamp = self.stamp(&mut state.devices);
                let signature = me.sign(&answer_payload(&me.id, &me.device, from, &ct, &nonce, &mine, stamp))?;
                let answer = json!({"kind": "sync.pq.answer", "ephKemCt": encode(&ct), "offerNonce": theirs, "handshakeNonce": encode(&mine), "sessionTimestamp": stamp, "signature": encode(&signature)});
                self.send_sync(from, "handshake", answer.to_string());
                self.caught_up(state, from);
                self.ask_portraits(state, from);
            }
            Some("sync.pq.answer") => {
                let (ct, theirs, stamp) = (decode(&body["ephKemCt"])?, decode(&body["handshakeNonce"])?, body["sessionTimestamp"].as_u64().unwrap_or(0));
                let mine = text(&body["offerNonce"]);
                if state.devices.peers.get(from).and_then(|p| p.offer.as_ref()).is_none_or(|o| o.nonce != mine) {
                    return Ok(());
                }
                self.genuine(&mut state.devices, from, &body, &answer_payload(&me.id, from, &me.device, &ct, &decode(&body["offerNonce"])?, &theirs, stamp))?;
                let peer = state.devices.peers.get_mut(from).context("dispositivo")?;
                let offer = peer.offer.take().context("saluto")?;
                let info = session_info(&me.id, &me.device, from, &mine, &text(&body["handshakeNonce"]));
                let secret = offer.kem.decapsulate(&ct, info.as_bytes())?;
                peer.key = Some(derive(b"tacitus/device-sync-salt/v5", &secret[..], info.as_bytes())?);
                self.caught_up(state, from);
                self.ask_portraits(state, from);
            }
            _ => {
                let envelope = if body["v"] == "acct1" {
                    unclose(&account_key(me)?, format!("{}|{from}|{}", me.id, me.device).as_bytes(), &body)?
                } else {
                    let key = state.devices.peers.get(from).and_then(|p| p.key).context("nessuna chiave con questo dispositivo")?;
                    unclose(&key, FRAME, &body)?
                };
                self.told_by(state, from, &envelope)?;
            }
        }
        Ok(())
    }

    /// Manda qualcosa a un altro dispositivo: sul canale aperto, oppure con la chiave comune se non è collegato.
    pub(super) fn pass(&self, devices: &Devices, to: &str, envelope: &Value) {
        let Some(peer) = devices.peers.get(to) else { return };
        let sealed = match peer.key.filter(|_| peer.online) {
            Some(key) => close(&key, json!(1), FRAME, envelope),
            None => account_key(&self.me).and_then(|key| close(&key, json!("acct1"), format!("{}|{}|{to}", self.me.id, self.me.device).as_bytes(), envelope)),
        };
        match sealed {
            Ok(body) => self.send_sync(to, "delta", body),
            Err(e) => eprintln!("tacitus: dispositivo: {e:#}"),
        }
    }

    /// Appena c'è una chiave ci si dice fin dove si è arrivati, così ognuno manda ciò che manca all'altro.
    fn caught_up(&self, state: &mut State, with: &str) {
        let devices = &mut state.devices;
        let mut seen = devices.diary.seen.clone();
        if devices.diary.seq > 0 {
            seen.insert(self.me.device.clone(), devices.diary.seq);
        }
        self.pass(devices, with, &json!({"kind": "sync.vector", "vector": seen}));
        if !devices.diary.copied || !devices.diary.habits || !devices.diary.consents {
            self.pass(devices, with, &json!({"kind": "sync.snapshot_request"}));
            (devices.diary.habits, devices.diary.consents) = (true, true);
            self.keep_diary(devices);
        }
    }

    /// Racconta agli altri dispositivi una cosa fatta qui.
    pub(super) fn share(&self, op: Value, attachment: Option<Value>) {
        let mut state = self.state();
        let devices = &mut state.devices;
        if !devices.diary.linked {
            return;
        }
        let diary = &mut devices.diary;
        let now = now_ms();
        (diary.wall, diary.counter) = if now > diary.wall { (now, 0) } else { (diary.wall, diary.counter + 1) };
        diary.seq += 1;
        let entry = json!({"originDeviceId": self.me.device, "seq": diary.seq, "hlc": {"wallMs": diary.wall, "counter": diary.counter, "deviceId": self.me.device}, "op": op});
        let deed = Deed { entry, attachment };
        let (seq, packed) = (diary.seq, serde_json::to_string(&deed).unwrap_or_default());
        self.save(|c| {
            keep(c, &self.account, "deed", &format!("{seq:012}"), &packed)?;
            c.execute("DELETE FROM tacitus WHERE account=?1 AND kind='deed' AND id<=?2", rusqlite::params![self.account, format!("{:012}", seq.saturating_sub(LOG as u64))]).map(drop)
        });
        self.keep_diary(devices);
        for to in devices.peers.keys() {
            self.pass(devices, to, &wrap(&[&deed]));
        }
    }

    /// Un messaggio di cui gli altri dispositivi non sanno ancora niente, o che è cambiato. `at` è l'ora di uno appena nato.
    pub(super) fn share_message(&self, chat: &str, id: &str, at: Option<u64>, voter: Option<&str>) {
        let (store, account) = (&self.hub.store, self.account.as_str());
        let Some(mut msg) = store.message(account, chat, id) else { return };
        let group = {
            let state = self.state();
            if !state.devices.diary.linked {
                return;
            }
            state.groups.get(chat).map(|g| g.members.get(&msg.sender).map(|p| p.nickname.clone()))
        };
        let nickname = if msg.from_me { self.me.nickname() } else { group.clone().flatten().unwrap_or_default() };
        let author = group.as_ref().map(|_| (if msg.from_me { self.me.id.as_str() } else { msg.sender.as_str() }, nickname.as_str()));
        if author.is_some_and(|(_, nickname)| nickname.is_empty()) {
            return;
        }
        msg.raw = store.raw(account, chat, id).unwrap_or_default();
        let vote = voter.map(|voter| {
            let picked = store.votes_of(account, chat, id, voter);
            let picks = store.poll_options(account, chat, id).iter().enumerate().filter(|(_, o)| picked.contains(&o.name)).map(|(n, _)| n).collect();
            (if voter == ME { self.me.id.as_str() } else { voter }, picks)
        });
        let (said, attachment) = told(&msg, at.unwrap_or(msg.ts as u64 * 1000), author, vote);
        let op = if chat == NOTES { json!({"kind": "messaggio.salvato", "messaggio": said}) } else if group.is_some() { json!({"kind": "messaggio.gruppo", "groupId": chat, "messaggio": said}) } else { json!({"kind": "messaggio.contatto", "contattoId": chat, "messaggio": said}) };
        self.share(op, attachment);
    }

    /// Ciò che è appena arrivato qui, e che un dispositivo spento potrebbe non ricevere mai.
    pub(super) fn share_heard(&self) {
        let heard = std::mem::take(&mut *self.heard.lock().unwrap_or_else(|e| e.into_inner()));
        for Heard { chat, id, news } in heard {
            match news {
                News::Message(at) => self.share_message(&chat, &id, Some(at), None),
                News::Edit => self.share_message(&chat, &id, None, None),
                News::Vote(who) => self.share_message(&chat, &id, None, Some(&who)),
                News::Reaction(who, emoji) => self.share_reaction(&chat, &id, &who, &emoji),
                News::Pin(who, at) => self.share_pin(&chat, &id, &who, at),
            }
        }
    }

    pub(super) fn share_pin(&self, chat: &str, id: &str, who: &str, at: Option<u64>) {
        let scope = self.scope(chat);
        self.share(json!({"kind": "messaggio.fissa", "scopeKind": scope, "scopeId": chat, "targetMessageId": id, "fissato": at.is_some(), "fissatoIl": at.unwrap_or_else(now_ms), "fissatoDa": who}), None);
    }

    /// I messaggi fissati che un altro dispositivo aveva già.
    pub(super) fn pins_told(&self, chat: &str, pins: &Value) -> Result<()> {
        self.hub.store.batch(|c| {
            pins.as_array().into_iter().flatten().try_for_each(|pin| match pin["fissatoIl"].as_u64() {
                Some(at) => store::pin_message(c, &self.account, chat, &text(&pin["messageId"]), Some(at)),
                None => Ok(()),
            })
        })
    }

    pub(super) fn share_reaction(&self, chat: &str, id: &str, who: &str, emoji: &str) {
        let scope = self.scope(chat);
        let emoji = if emoji.is_empty() { Value::Null } else { json!(emoji) };
        self.share(json!({"kind": "reazione.imposta", "scopeKind": scope, "scopeId": chat, "targetMessageId": content::first_of_album(id), "autoreId": who, "emoji": emoji}), None);
    }

    pub(super) fn share_read(&self, chat: &str) {
        if chat == NOTES {
            return;
        }
        let last = self.hub.store.read("SELECT COALESCE(MAX(ts),0) FROM messages WHERE account=?1 AND chat=?2", [&self.account[..], chat], |r| r.get::<_, i64>(0));
        if let Some(ts) = last.ok().and_then(|l| l.first().copied()).filter(|ts| *ts > 0) {
            // Piuma ricorda i secondi: si arriva fino alla fine di quello dell'ultimo messaggio.
            self.share(json!({"kind": "lettura.avanza", "scopeKind": self.scope(chat), "scopeId": chat, "lettoFinoA": ts * 1000 + 999}), None);
        }
    }

    fn scope(&self, chat: &str) -> &'static str {
        match chat {
            NOTES => NOTES,
            _ if self.state().groups.contains_key(chat) => "gruppo",
            _ => "contatto",
        }
    }

    /// Ciò che un altro dispositivo non ha ancora visto.
    fn repeat(&self, state: &mut State, to: &str, seen: u64) -> Result<()> {
        let mut deeds: Vec<(String, Deed)> = Vec::new();
        for (id, value) in kept(&self.hub.store, &self.account, "deed")? {
            if id.parse::<u64>().is_ok_and(|seq| seq > seen) {
                deeds.push((id, serde_json::from_str(&value)?));
            }
        }
        deeds.sort_by(|a, b| a.0.cmp(&b.0));
        let mut piece: Vec<&Deed> = Vec::new();
        let mut size = 0;
        for (_, deed) in &deeds {
            let weight = deed.entry.to_string().len();
            // Un file viaggia da solo, con la sua descrizione.
            if !piece.is_empty() && (piece.len() == ENTRIES || size + weight > PIECE || deed.attachment.is_some() || piece[0].attachment.is_some()) {
                self.pass(&state.devices, to, &wrap(&piece));
                piece.clear();
                size = 0;
            }
            piece.push(deed);
            size += weight;
        }
        if !piece.is_empty() {
            self.pass(&state.devices, to, &wrap(&piece));
        }
        Ok(())
    }

    fn told_by(&self, state: &mut State, from: &str, envelope: &Value) -> Result<()> {
        let kind = envelope["kind"].as_str().unwrap_or_default();
        if kind.starts_with("sync.snapshot_") && kind != "sync.snapshot_request" {
            state.devices.copying = Some(Instant::now());
        }
        match kind {
            "sync.vector" => self.repeat(state, from, envelope["vector"][&self.me.device].as_u64().unwrap_or(0))?,
            "sync.snapshot_request" => self.repeat(state, from, 0)?,
            "sync.delta" => {
                let mut attachment = Some(&envelope["attachment"]).filter(|a| a.is_object());
                for entry in envelope["entries"].as_array().into_iter().flatten() {
                    let (origin, seq) = (text(&entry["originDeviceId"]), entry["seq"].as_u64().unwrap_or(0));
                    if origin == self.me.device {
                        continue;
                    }
                    if let Err(e) = self.repeat_here(state, &entry["op"], attachment.take()) {
                        eprintln!("tacitus: da un altro dispositivo: {e:#}");
                    }
                    let last = state.devices.diary.seen.entry(origin).or_default();
                    *last = seq.max(*last);
                }
                self.keep_diary(&state.devices);
            }
            "sync.snapshot_identity" => self.renamed(&text(&envelope["nickname"])),
            "sync.snapshot_profile" => {
                let who = text(&envelope["ownerId"]);
                if let Some(portrait) = Portrait::read(&envelope["foto"]).filter(|_| who == self.me.id || state.contacts.contains_key(&who)) {
                    self.hang(state, &who, portrait)?;
                }
            }
            "sync.profile_request" => self.portraits_asked(state, from, &envelope["known"]),
            "sync.snapshot_contacts" => {
                for contact in envelope["contatti"].as_array().into_iter().flatten() {
                    self.introduce(state, contact)?;
                }
            }
            "sync.snapshot_conv" => {
                let chat = text(&envelope["tacitusId"]);
                raw(&chat)?;
                for said in envelope["messaggi"].as_array().into_iter().flatten() {
                    self.recall(&chat, false, said, None, false)?;
                }
                self.pins_told(&chat, &envelope["messaggiFissati"])?;
            }
            "sync.snapshot_group" => {
                let chat = text(&envelope["groupId"]);
                raw(&chat)?;
                self.group_told(state, &chat, envelope)?;
                for said in envelope["messaggi"].as_array().into_iter().flatten() {
                    self.recall(&chat, true, said, None, false)?;
                }
                self.pins_told(&chat, &envelope["messaggiFissati"])?;
            }
            "sync.snapshot_saved" => self.notes_told(envelope)?,
            "sync.snapshot_pinned" => self.habit_told("chat.fissate", envelope)?,
            "sync.snapshot_archived" => self.habit_told("chat.archiviate", envelope)?,
            "sync.snapshot_preferences" => self.consents_told(envelope)?,
            "sync.snapshot_read" => {
                let first = !state.devices.diary.copied;
                for cursor in envelope["cursori"].as_array().into_iter().flatten() {
                    self.read_until(cursor, first)?;
                }
            }
            "sync.asset_blob" | "sync.asset_meta" | "sync.asset_chunk" | "sync.asset_status" => self.file_piece(state, from, kind, envelope)?,
            _ => {}
        }
        self.hub.changed();
        Ok(())
    }

    /// Rifà qui una cosa fatta su un altro dispositivo.
    fn repeat_here(&self, state: &mut State, op: &Value, attachment: Option<&Value>) -> Result<()> {
        let (store, account) = (&self.hub.store, self.account.as_str());
        let who = text(&op["contattoId"]);
        let group = text(&op["groupId"]);
        match op["kind"].as_str().unwrap_or_default() {
            "messaggio.contatto" => {
                raw(&who)?;
                self.recall(&who, false, &op["messaggio"], attachment, state.drained)?;
                self.answered(&who, &op["messaggio"])?;
            }
            "messaggio.gruppo" => {
                raw(&group)?;
                self.recall(&group, true, &op["messaggio"], attachment, state.drained)?;
                self.answered(&group, &op["messaggio"])?;
            }
            "reazione.imposta" => {
                let (chat, id, author) = (text(&op["scopeId"]), text(&op["targetMessageId"]), text(&op["autoreId"]));
                if store.message(account, &chat, &id).is_some() {
                    store.react(account, &chat, &id, self.author(&author), &text(&op["emoji"]))?;
                }
            }
            "messaggio.fissa" => {
                let (chat, id) = (text(&op["scopeId"]), text(&op["targetMessageId"]));
                if store.message(account, &chat, &id).is_some() {
                    store.pin_message(account, &chat, &id, op["fissatoIl"].as_u64().filter(|_| op["fissato"] == true))?;
                }
            }
            "lettura.avanza" => self.read_until(op, false)?,
            "relazione.imposta" => self.introduce(state, &op["contatto"])?,
            "contatto.rimuovi" => {
                if let Some(contact) = state.contacts.get_mut(&who) {
                    contact.active = false;
                    self.save(|c| self.keep_contact(c, &who, contact));
                }
                self.hub.update_live(account, &who, |live| (live.online, live.contact) = (false, false));
            }
            "contatto.blocco" => {
                let on = op["bloccato"] == true;
                raw(&who)?;
                self.shut_out(state, &who, on)?;
            }
            "contatto.nickname_locale" => {
                if let Some(name) = op["nicknameLocale"].as_str().filter(|n| !n.is_empty()) {
                    store.batch(|c| {
                        store::put_name(c, account, &who, name, 2)?;
                        c.execute("UPDATE chats SET title=?3 WHERE account=?1 AND id=?2", [account, &who, name]).map(drop)
                    })?;
                }
            }
            "identita.nickname" => self.renamed(&text(&op["nickname"])),
            "gruppo.stato" => {
                raw(&group)?;
                self.group_told(state, &group, op)?;
            }
            "messaggio.salvato" => {
                self.open_notes();
                self.recall(NOTES, false, &op["messaggio"], attachment, false)?;
            }
            kind @ ("chat.fissate" | "chat.archiviate" | "gruppo.mute") => self.habit_told(kind, op)?,
            "preferenze.aggiorna" => self.consents_told(op)?,
            "gruppo.rimosso" => state.devices.lose(&group),
            _ => {}
        }
        Ok(())
    }

    fn author<'a>(&self, who: &'a str) -> &'a str {
        if who == self.me.id { ME } else { who }
    }

    pub(super) fn renamed(&self, nickname: &str) {
        let Ok(nickname) = wire::normalize_nickname(nickname) else { return };
        if self.me.nickname() == nickname {
            return;
        }
        self.me.rename(&nickname);
        let saved = kept(&self.hub.store, &self.account, "me").ok().and_then(|mut k| k.pop()).and_then(|(_, keys)| serde_json::from_str::<super::Keys>(&keys).ok());
        if let Some(mut keys) = saved {
            keys.nickname = nickname;
            let packed = serde_json::to_string(&keys).unwrap_or_default();
            self.save(|c| keep(c, &self.account, "me", "", &packed));
        }
    }

    /// Una persona già conosciuta altrove. Se il contatto è ancora valido lo dirà il server.
    fn introduce(&self, state: &mut State, about: &Value) -> Result<()> {
        let account = self.account.as_str();
        let (who, nickname) = (text(&about["tacitusId"]), text(&about["nickname"]));
        raw(&who)?;
        let contact = state.contacts.entry(who.clone()).or_default();
        let receipt = &about["ricevutaRiconnessione"];
        let fresh = receipt.is_object() && contact.receipt.is_none();
        if fresh {
            contact.receipt = Some(Receipt { nickname: text(&receipt["nickname"]), public_key: text(&receipt["publicKey"]), signature: text(&receipt["signature"]) });
        }
        let named = about["nicknameLocale"].as_str().filter(|n| !n.is_empty());
        let since = about["aggiuntoIl"].as_i64().unwrap_or(0) / 1000;
        self.save(|c| {
            self.keep_contact(c, &who, contact)?;
            store::put_name(c, account, &who, &nickname, 1)?;
            if let Some(name) = named {
                store::put_name(c, account, &who, name, 2)?;
            }
            store::put_chat(c, account, &who, Some(named.unwrap_or(&nickname)), since, None)?;
            store::put_role(c, account, &who, role::PLAIN, "")
        });
        if fresh && let Some(receipt) = &contact.receipt {
            let known = json!({"tacitus_id": who, "nickname": receipt.nickname, "public_key": receipt.public_key, "signature": receipt.signature});
            self.tell(json!({"type": "contact.reconnect.sync", "contacts": [known]}));
        }
        Ok(())
    }

    pub(super) fn shut_out(&self, state: &mut State, who: &str, on: bool) -> Result<()> {
        if on {
            state.blocked.insert(who.into());
        } else {
            state.blocked.remove(who);
        }
        self.reshut(state);
        self.hub.store.batch(|c| if on { keep(c, &self.account, "blocked", who, "") } else { super::forget(c, &self.account, "blocked", who) })?;
        self.hub.update_live(&self.account, who, |live| live.blocked = on);
        Ok(())
    }

    /// Un messaggio visto altrove. Se qui c'è già, si aggiorna solo ciò che è cambiato.
    pub(super) fn recall(&self, chat: &str, group: bool, said: &Value, attachment: Option<&Value>, alert: bool) -> Result<()> {
        let (store, account) = (&self.hub.store, self.account.as_str());
        let id = text(&said["id"]);
        if id.is_empty() || id.len() > 128 {
            bail!("messaggio senza numero");
        }
        let mine = said["direzione"] == "inviato";
        let writer = if group { text(&said["mittenteId"]) } else { chat.to_string() };
        let sender = if mine { ME } else { writer.as_str() };
        let ts = (said["creatoIl"].as_u64().unwrap_or(0) / 1000).min(now() as u64 + 60) as i64;
        let known = store.message(account, chat, &id);
        if known.as_ref().is_some_and(|old| old.from_me != mine || !mine && old.sender != sender) {
            return Ok(());
        }
        let changed = said["modificatoIl"].is_u64();
        let mut messages = heard(said, attachment);
        for (n, msg) in messages.iter_mut().enumerate() {
            msg.id = if n == 0 { id.clone() } else { format!("{id}-{n}") };
            (msg.ts, msg.from_me, msg.sender) = (ts, mine, sender.into());
            msg.status = if mine { delivery::SENT } else { delivery::DELIVERED };
            if msg.quote_sender == self.me.id || store.message(account, chat, &msg.quote_id).is_some_and(|q| q.from_me) {
                msg.quote_sender = ME.into();
            }
        }
        // Un file già descritto per intero non si sostituisce con uno di cui si sa solo il nome.
        let better = attachment.is_some() && known.as_ref().is_some_and(|old| old.kind != Kind::Text);
        let new = known.is_none();
        store.batch(|c| {
            if group && !mine {
                store::put_name(c, account, &writer, &text(&said["mittenteNickname"]), 1)?;
            }
            if new || better {
                messages.iter().enumerate().try_for_each(|(n, msg)| store::put_message(c, account, chat, msg, alert && n == 0))?;
            }
            if changed {
                store::edit(c, account, chat, &id, &text(&said["testo"]))?;
            }
            for (who, emoji) in said["reazioni"].as_object().into_iter().flatten() {
                store::react(c, account, chat, &id, self.author(who), &text(emoji))?;
            }
            Ok(())
        })?;
        for (who, vote) in said["sondaggio"]["voti"].as_object().into_iter().flatten() {
            let names = store.poll_options(account, chat, &id);
            let more = vote["altreScelte"].as_array().into_iter().flatten();
            let picks = std::iter::once(&vote["scelta"]).chain(more).filter_map(|n| n.as_u64()).filter_map(|n| names.get(n as usize)).map(|o| o.name.clone()).collect::<Vec<_>>();
            store.vote(account, chat, &id, self.author(who), &picks)?;
        }
        for who in said["sondaggio"]["ritiri"].as_object().into_iter().flatten().map(|(who, _)| who) {
            store.vote(account, chat, &id, self.author(who), &[])?;
        }
        if alert && new && !mine && let Some(msg) = messages.first() {
            self.hub.incoming(account, chat, &msg.id, msg.ts, &store.name(account, sender), &msg.summary());
        }
        Ok(())
    }

    /// Altrove si è letto fino a qui. Solo mentre arriva la cronologia i messaggi da leggere possono aumentare.
    fn read_until(&self, cursor: &Value, first: bool) -> Result<()> {
        let (store, account, chat) = (&self.hub.store, self.account.as_str(), text(&cursor["scopeId"]));
        let Some(row) = store.chat(account, &chat) else { return Ok(()) };
        let until = cursor["lettoFinoA"].as_i64().unwrap_or(0) / 1000;
        let left = store.read(
            "SELECT COUNT(*) FROM messages WHERE account=?1 AND chat=?2 AND NOT from_me AND NOT loose AND ts>CAST(?3 AS INTEGER)",
            [account, &chat, &until.to_string()],
            |r| r.get::<_, i64>(0),
        )?;
        let left = left.first().copied().unwrap_or(0);
        if first || left < row.unread {
            store.set_unread(account, &chat, left)?;
        }
        Ok(())
    }

    /// Chi ha risposto da un altro dispositivo aveva letto fin lì.
    fn answered(&self, chat: &str, said: &Value) -> Result<()> {
        if said["direzione"] != "inviato" {
            return Ok(());
        }
        self.read_until(&json!({"scopeId": chat, "lettoFinoA": said["creatoIl"].as_i64().unwrap_or(0)}), false)
    }

    /// Ogni tanto: riprova i saluti rimasti a metà e si accorge quando la cronologia è finita.
    pub(super) fn mend_devices(&self, state: &mut State) {
        let devices = &mut state.devices;
        let stuck: Vec<String> = devices.peers.iter().filter(|(_, p)| p.online && p.key.is_none() && p.offer.as_ref().is_none_or(|o| o.at.elapsed() > STALLED)).map(|(id, _)| id.clone()).collect();
        for id in stuck {
            if let Err(e) = self.offer(devices, &id) {
                eprintln!("tacitus: saluto a un dispositivo: {e:#}");
            }
        }
        if !devices.diary.copied && devices.copying.is_some_and(|at| at.elapsed() > QUIET) {
            devices.diary.copied = true;
            self.keep_diary(devices);
        }
    }

    /// I gruppi arrivati da altri dispositivi in cui presentarsi, e quelli da lasciare.
    pub(super) fn to_settle(&self) -> (Vec<String>, Vec<String>) {
        let mut state = self.state();
        (std::mem::take(&mut state.devices.joining), std::mem::take(&mut state.devices.losing))
    }

    /// Chiede un vecchio file agli altri dispositivi: sul server resta solo per qualche giorno.
    pub(super) async fn fetch(&self, chat: &str, about: &Value) -> Result<Vec<Vec<u8>>> {
        let nobody = || t!("per recuperare questo file apri Tacitus sull'altro dispositivo e riprova", "to get this file, open Tacitus on your other device and try again");
        let album = about["sizes"].is_array();
        let id = text(&about["id"]);
        let asset = format!("{chat}/{id}");
        let got = {
            let mut state = self.state();
            let ready: Vec<String> = state.devices.peers.iter().filter(|(_, p)| p.online && p.key.is_some()).map(|(id, _)| id.clone()).collect();
            if ready.is_empty() {
                bail!(nobody());
            }
            let (tell, told) = oneshot::channel();
            state.devices.files.insert(asset.clone(), tell);
            let wanted = json!({"kind": "sync.asset_request", "assetKind": if album { "album" } else { "file" }, "scopeId": chat, "assetId": id});
            for to in ready {
                self.pass(&state.devices, &to, &wanted);
            }
            told
        };
        let got = tokio::time::timeout(FILE, got).await;
        self.state().devices.files.remove(&asset);
        let data = got.ok().and_then(Result::ok).context(nobody())??;
        if album { Ok(unpack(&data)?.into_iter().map(<[u8]>::to_vec).collect()) } else { Ok(vec![data]) }
    }

    fn file_piece(&self, state: &mut State, from: &str, kind: &str, envelope: &Value) -> Result<()> {
        let devices = &mut state.devices;
        let asset = format!("{}/{}", text(&envelope["scopeId"]), text(&envelope["assetId"]));
        let transfer = text(&envelope["transferId"]);
        match kind {
            "sync.asset_blob" => {
                let Some(waiting) = devices.files.remove(&asset) else { return Ok(()) };
                let (url, bearer) = (self.media_url(&format!("sync/{}", crate::actions::safe_name(&text(&envelope["blobId"])))), state.token.clone());
                let about = envelope.clone();
                tokio::spawn(async move {
                    let got = super::files::media("GET", url, bearer, None, 6 * 1024 * 1024).await.and_then(|sealed| super::files::open(&sealed, &about));
                    let _ = waiting.send(got);
                });
            }
            "sync.asset_meta" if devices.files.contains_key(&asset) => {
                let (size, pieces) = (envelope["totalBytes"].as_u64().unwrap_or(0) as usize, envelope["totalChunks"].as_u64().unwrap_or(0) as usize);
                if size == 0 || size > LARGEST || pieces == 0 {
                    bail!("file troppo grande");
                }
                devices.arriving.insert(transfer, Arriving { asset, from: from.into(), sha256: text(&envelope["sha256"]), size, pieces, next: 0, data: Vec::new() });
            }
            "sync.asset_chunk" => {
                let Some(file) = devices.arriving.get_mut(&transfer).filter(|f| f.from == from) else { return Ok(()) };
                let index = envelope["index"].as_u64().unwrap_or(0) as usize;
                if index != file.next {
                    return Ok(());
                }
                file.data.extend(decode(&envelope["data"])?);
                file.next += 1;
                let (done, broken) = (file.next == file.pieces, file.data.len() > file.size);
                self.pass(devices, from, &json!({"kind": "sync.asset_ack", "transferId": transfer, "ackedIndex": index}));
                if (done || broken) && let Some(file) = devices.arriving.remove(&transfer) {
                    let good = !broken && encode(&Sha256::digest(&file.data)) == file.sha256;
                    if let Some(waiting) = devices.files.remove(&file.asset) {
                        let _ = waiting.send(if good { Ok(file.data) } else { Err(anyhow!(t!("il file ricevuto è rovinato", "the received file is damaged"))) });
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }
}

fn wrap(deeds: &[&Deed]) -> Value {
    let mut envelope = json!({"kind": "sync.delta", "entries": deeds.iter().map(|d| &d.entry).collect::<Vec<_>>()});
    if let Some(attachment) = deeds.first().and_then(|d| d.attachment.as_ref()) {
        envelope["attachment"] = attachment.clone();
    }
    envelope
}
