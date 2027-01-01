//! I gruppi. Ognuno cifra con una sua chiave e la consegna agli altri, uno per uno, su sessioni private.
//! Quando qualcuno entra o esce la chiave cambia. Chi fa parte del gruppo lo dicono firme che si controllano qui.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use rusqlite::Connection;
use serde_json::{Value, json};
use tacitus_protocol as wire;
use tacitus_protocol::{GroupReceiverKey, GroupSenderKey, IdentityDocument, PeerSession};

use super::content::{self, Body};
use super::{B64, Denied, Line, Me, NAMELESS, NotYet, Place, State, decode, encode, forget, greet, keep, kept, now, now_ms, place_key, place_of, raw, shake, text, texts};
use crate::hub::{GroupInfo, Member as Shown, Notice};
use crate::queue::Refused;
use crate::store::{self, Msg, Store, delivery, role};

/// Quanto si aspetta che tutti abbiano la chiave nuova prima di scrivere.
const SPREADING: Duration = Duration::from_secs(5);
/// Chiavi ricevute da tenere per ogni dispositivo: quella in uso e la precedente.
const KEYS: usize = 2;
const ROLE_CHANGES: u64 = 128;
/// Messaggi arrivati prima della chiave che li apre.
const EARLY: usize = 64;
/// Ciò che riguarda un altro messaggio non si rimanda: arriverebbe dopo cambiamenti più recenti.
const PASSING: [&str; 5] = ["chat.edit", "chat.reaction", "chat.pin", "group.vote", "group.vote.clear"];
/// Dopo trenta giorni un messaggio non si rimanda più.
const TOO_OLD: u64 = 30 * 24 * 3600 * 1000;

/// Un messaggio già partito che qualcuno del gruppo non ha potuto leggere, perché non aveva ancora la chiave.
#[derive(serde::Serialize, serde::Deserialize)]
struct Owed {
    id: String,
    at: u64,
    content: bool,
    body: String,
    missing: BTreeSet<String>,
}

impl Owed {
    fn key(&self, gid: &str) -> String {
        format!("{gid} {}", self.id)
    }
}

/// Un'identità, come serve per controllarne le firme.
#[derive(Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
struct Doc {
    id: String,
    born: String,
    public_key: String,
}

impl Doc {
    fn document(&self) -> Result<IdentityDocument> {
        let document = IdentityDocument::new(&self.born, B64.decode(&self.public_key)?)?;
        if wire::format_tacitus_id(document.id()) != self.id {
            bail!("identità non corrispondente");
        }
        Ok(document)
    }
}

#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct Person {
    pub nickname: String,
    epoch: u64,
    #[serde(skip)]
    online: bool,
    #[serde(skip)]
    devices: Vec<String>,
}

#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
struct Roles {
    revision: u64,
    /// Vuoto finché il gruppo resta di chi l'ha creato.
    owner: String,
    admins: HashMap<String, u64>,
    docs: HashMap<String, Doc>,
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct Group {
    name: String,
    founder: String,
    /// Chi ha firmato il mio ingresso.
    issuer: Doc,
    issuer_nickname: String,
    epoch: u64,
    signature: String,
    /// Falso finché è solo un invito.
    pub active: bool,
    pub members: BTreeMap<String, Person>,
    revoked: HashMap<String, u64>,
    /// L'ultimo ingresso di ciascuno: il successivo deve avere un numero più alto.
    epochs: HashMap<String, u64>,
    roles: Roles,
    #[serde(skip)]
    keys: Keys,
    /// Il server ha già detto almeno una volta chi c'è: prima di allora nessuno è "appena arrivato".
    #[serde(default)]
    counted: bool,
    /// Mancano ancora delle espulsioni da leggere: nel frattempo non si danno chiavi a nessuno.
    #[serde(skip)]
    partial: bool,
    #[serde(skip)]
    early: Vec<Value>,
    /// Chi ho bloccato: non riceve le mie chiavi, e i suoi messaggi non si leggono.
    #[serde(skip)]
    shut: HashSet<String>,
}

#[derive(Default)]
struct Keys {
    pairs: HashMap<Place, PeerSession>,
    greeted: HashMap<Place, Instant>,
    mine: Option<GroupSenderKey>,
    /// Chi ha già la mia chiave attuale.
    given: HashSet<Place>,
    theirs: HashMap<Place, Vec<GroupReceiverKey>>,
    peers: BTreeSet<String>,
    wait: Option<Instant>,
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
struct SavedKeys {
    pairs: Vec<(String, String)>,
    mine: Option<String>,
    given: Vec<String>,
    theirs: Vec<(String, Vec<String>)>,
    peers: BTreeSet<String>,
}

impl Keys {
    fn pack(&self) -> Result<String> {
        let ready = self.pairs.iter().filter(|(_, s)| s.is_ready());
        Ok(serde_json::to_string(&SavedKeys {
            pairs: ready.map(|(p, s)| Ok((place_key(p), s.export_state_json()?))).collect::<Result<_>>()?,
            mine: self.mine.as_ref().map(|k| k.export_state_json()).transpose()?,
            given: self.given.iter().map(place_key).collect(),
            theirs: self
                .theirs
                .iter()
                .map(|(p, keys)| Ok((place_key(p), keys.iter().map(|k| Ok(k.export_state_json()?)).collect::<Result<_>>()?)))
                .collect::<Result<_>>()?,
            peers: self.peers.clone(),
        })?)
    }

    fn unpack(me: &Me, gid: &str, packed: &str) -> Result<Self> {
        let saved: SavedKeys = serde_json::from_str(packed)?;
        let gid = raw(gid)?;
        let mut keys = Keys { peers: saved.peers, given: saved.given.iter().filter_map(|k| place_of(k)).collect(), ..Default::default() };
        keys.mine = saved.mine.map(|k| GroupSenderKey::import_state_json(&gid, &raw(&me.id)?, &k).map_err(anyhow::Error::from)).transpose()?;
        for (place, session) in saved.pairs {
            let Some(place) = place_of(&place) else { continue };
            let session = PeerSession::import_state_json(me.document()?, &raw(&place.0)?, &session)?;
            keys.pairs.insert(place, session);
        }
        for (place, received) in saved.theirs {
            let Some(place) = place_of(&place) else { continue };
            let who = raw(&place.0)?;
            let received = received.iter().map(|k| Ok(GroupReceiverKey::import_state_json(&gid, &who, k)?)).collect::<Result<_>>()?;
            keys.theirs.insert(place, received);
        }
        Ok(keys)
    }

    /// Le persone che hanno la mia chiave attuale su almeno un dispositivo.
    fn reached(&self) -> BTreeSet<&str> {
        self.given.iter().map(|p| p.0.as_str()).collect()
    }

    /// Tutti quelli in linea hanno la chiave, oppure si è aspettato abbastanza e almeno uno ce l'ha.
    fn ready(&self, online: &[Place]) -> bool {
        !self.given.is_empty() && (self.wait.is_none_or(|until| Instant::now() >= until) || online.iter().all(|p| self.given.contains(p)))
    }
}

impl Group {
    fn owner(&self) -> &str {
        if self.roles.owner.is_empty() { &self.founder } else { &self.roles.owner }
    }

    fn admin(&self, who: &str) -> bool {
        self.members.get(who).is_some_and(|m| self.roles.admins.get(who) == Some(&m.epoch))
    }

    fn manages(&self, who: &str) -> bool {
        self.owner() == who || self.admin(who)
    }

    fn can_remove(&self, who: &str, target: &str) -> bool {
        target != who && target != self.owner() && (self.owner() == who || self.admin(who) && !self.admin(target))
    }

    fn doc(&self, who: &str) -> Result<IdentityDocument> {
        let doc = self.roles.docs.get(who).or((self.issuer.id == who).then_some(&self.issuer)).context("firma di uno sconosciuto")?;
        doc.document()
    }

    /// I dispositivi collegati di chi fa parte del gruppo.
    fn online(&self, me: &str) -> Vec<Place> {
        let mut places = Vec::new();
        for (who, person) in self.members.iter().filter(|(who, p)| *who != me && p.online && !self.shut.contains(*who)) {
            if person.devices.is_empty() {
                places.push((who.clone(), NAMELESS.into()));
            }
            places.extend(person.devices.iter().map(|d| (who.clone(), d.clone())));
        }
        places
    }

    pub fn someone(&self, me: &str) -> bool {
        !self.online(me).is_empty()
    }

    fn revoke(&mut self, target: &str, epoch: u64) {
        let last = self.revoked.entry(target.into()).or_default();
        *last = epoch.max(*last);
        let last = self.epochs.entry(target.into()).or_default();
        *last = epoch.max(*last);
        if self.members.get(target).is_some_and(|m| m.epoch <= epoch) {
            self.members.remove(target);
        }
    }

    /// Il numero più alto usato finora nel gruppo: i nuovi ingressi e le espulsioni non possono tornare indietro.
    fn epoch_now(&self) -> u64 {
        self.epochs.values().chain(self.revoked.values()).copied().max().unwrap_or(0).max(self.epoch)
    }

    fn join_frame(&self, gid: &str) -> Value {
        json!({
            "type": "group.join", "group_id": gid, "group_name": self.name, "creator_id": self.issuer.id, "creator_nickname": self.issuer_nickname,
            "creator_identity_nickname": self.issuer.born, "creator_public_key": self.issuer.public_key,
            "member_epoch": self.epoch, "member_signature": self.signature, "revocations": [],
        })
    }
}

pub fn load(store: &Store, account: &str, me: &Me) -> Result<HashMap<String, Group>> {
    let mut groups = HashMap::new();
    for (gid, value) in kept(store, account, "group")? {
        groups.insert(gid, serde_json::from_str::<Group>(&value)?);
    }
    for (gid, value) in kept(store, account, "group_keys")? {
        if let Some(group) = groups.get_mut(&gid) {
            // Chiavi illeggibili si rifanno: il gruppo resta.
            group.keys = Keys::unpack(me, &gid, &value).inspect_err(|e| eprintln!("tacitus: chiavi del gruppo: {e:#}")).unwrap_or_default();
        }
    }
    Ok(groups)
}

fn role_payload(gid: &str, owner: &str, target: &str, action: &str, revision: u64, epoch: u64) -> Vec<u8> {
    ["tacitus/group-role/v5", gid, owner, target, action, &revision.to_string(), &epoch.to_string()].join("\0").into_bytes()
}

/// Applica i cambi di ruolo in fila, ognuno firmato da chi era proprietario in quel momento.
fn change_roles(gid: &str, group: &mut Group, changes: &[Value]) -> Result<()> {
    let mut roles = group.roles.clone();
    if roles.owner.is_empty() {
        roles.owner = group.founder.clone();
    }
    for change in changes {
        let revision = change["revision"].as_u64().unwrap_or(0);
        if revision <= group.roles.revision {
            continue;
        }
        let doc = |who: &str| Doc { id: text(&change[format!("{who}_id")]), born: text(&change[format!("{who}_identity_nickname")]), public_key: text(&change[format!("{who}_public_key")]) };
        let (owner, target) = (doc("owner"), doc("target"));
        if revision != roles.revision + 1 || revision > ROLE_CHANGES || owner.id != roles.owner || owner.id == target.id {
            bail!("cambio di ruolo fuori posto");
        }
        let (action, epoch) = (text(&change["action"]), change["member_epoch"].as_u64().unwrap_or(0));
        target.document()?;
        let payload = role_payload(gid, &owner.id, &target.id, &action, revision, epoch);
        wire::verify_hybrid_signature(owner.document()?.public_key(), &[], &payload, &decode(&change["signature"])?)?;
        match action.as_str() {
            "promote" => drop(roles.admins.insert(target.id.clone(), epoch)),
            "demote" => drop(roles.admins.remove(&target.id)),
            "transfer" => {
                roles.admins.remove(&target.id);
                roles.owner = target.id.clone();
            }
            _ => bail!("cambio di ruolo sconosciuto"),
        }
        roles.revision = revision;
        roles.docs.insert(owner.id.clone(), owner);
        roles.docs.insert(target.id.clone(), target);
    }
    group.roles = roles;
    Ok(())
}

impl Line {
    fn save_group(&self, c: &Connection, gid: &str, group: &Group) -> rusqlite::Result<()> {
        keep(c, &self.account, "group", gid, &serde_json::to_string(group).unwrap_or_default())
    }

    /// Cifra un segnale di chiamata per un dispositivo del gruppo.
    pub(super) fn seal_in_group(&self, state: &mut State, gid: &str, place: &Place, content: &str) -> Result<String> {
        let group = state.groups.get_mut(gid).filter(|g| g.active && g.members.contains_key(&place.0) && !state.blocked.contains(&place.0)).context(super::NotYet)?;
        let session = group.keys.pairs.get_mut(place).filter(|s| s.is_ready()).context(super::NotYet)?;
        let body = session.encrypt_content(content, now_ms())?;
        self.save_keys(gid, group);
        Ok(body)
    }

    pub(super) fn open_in_group(&self, state: &mut State, gid: &str, place: &Place, body: &str) -> Result<String> {
        let group = state.groups.get_mut(gid).filter(|g| g.active && g.members.contains_key(&place.0) && !state.blocked.contains(&place.0)).context("non è nel gruppo")?;
        let session = group.keys.pairs.get_mut(place).filter(|s| s.is_ready()).context(super::NotYet)?;
        let plain = session.decrypt(body)?;
        let content = plain.content.clone().unwrap_or_else(|| plain.text.clone());
        self.save_keys(gid, group);
        Ok(content)
    }

    /// La sessione con quel dispositivo si è persa da una delle due parti: se ne apre un'altra, ma non di continuo.
    pub(super) fn repair_in_group(&self, state: &mut State, gid: &str, place: &Place) {
        let Some(group) = state.groups.get_mut(gid).filter(|g| g.active && g.members.contains_key(&place.0)) else { return };
        if group.keys.greeted.get(place).is_none_or(|at| at.elapsed() > Duration::from_secs(3)) {
            self.greet_member(gid, &mut group.keys, place);
        }
    }

    fn save_keys(&self, gid: &str, group: &Group) {
        match group.keys.pack() {
            Ok(packed) => self.save(|c| {
                self.save_group(c, gid, group)?;
                keep(c, &self.account, "group_keys", gid, &packed)
            }),
            Err(e) => eprintln!("tacitus: chiavi del gruppo: {e:#}"),
        }
    }

    /// A ogni collegamento bisogna ripresentarsi nei propri gruppi.
    pub(super) async fn join_groups(&self) {
        let mine: Vec<String> = self.state().groups.iter().filter(|(_, g)| g.active).map(|(gid, _)| gid.clone()).collect();
        for gid in mine {
            self.join_group(&gid).await;
        }
    }

    pub(super) async fn join_group(&self, gid: &str) {
        let Some(frame) = self.state().groups.get(gid).map(|g| g.join_frame(gid)) else { return };
        match self.ask(frame).await {
            Ok(state) => {
                if let Err(e) = self.settle(gid, &state).await {
                    eprintln!("tacitus: gruppo: {e:#}");
                }
                self.repay(gid).await;
            }
            Err(e) => match e.downcast_ref::<Denied>().map(|d| d.0.as_str()) {
                Some("group_dissolved" | "group_member_revoked") => self.lose_group(gid),
                _ => eprintln!("tacitus: gruppo: {e:#}"),
            },
        }
    }

    /// Un gruppo di cui si fa parte su un altro dispositivo. La firma d'ingresso si controlla come per un invito.
    pub(super) fn group_told(&self, state: &mut State, gid: &str, about: &Value) -> Result<()> {
        let account = self.account.as_str();
        let (name, seal) = (text(&about["nome"]), &about["certificatoMembro"]);
        if name.is_empty() {
            return Ok(());
        }
        let living = about["stato"].as_str().is_none_or(|s| s == "attivo");
        if !living && state.groups.contains_key(gid) {
            state.devices.lose(gid);
        }
        let known = state.groups.get(gid).is_some_and(|g| g.active && g.epoch >= seal["epoca"].as_u64().unwrap_or(0));
        if known || !living || !seal.is_object() {
            // Di un gruppo finito, o di cui arrivano solo i messaggi, resta la conversazione.
            return self.hub.store.batch(|c| {
                store::put_chat(c, account, gid, Some(&name), 0, None)?;
                store::put_role(c, account, gid, role::TACITUS_GROUP, "")
            });
        }
        let nickname = text(&seal["creatoreNickname"]);
        let issuer = Doc { id: text(&about["creatoreId"]), born: seal["creatoreIdentityNickname"].as_str().unwrap_or(&nickname).into(), public_key: text(&seal["creatorePublicKey"]) };
        let (epoch, signature) = (seal["epoca"].as_u64().unwrap_or(0), text(&seal["firma"]));
        wire::verify_group_member(&raw(gid)?, &issuer.document()?, &raw(&self.me.id)?, epoch, &name, &B64.decode(&signature)?)?;
        let founder = seal["fondatoreId"].as_str().unwrap_or(&issuer.id).to_string();
        let mut group = Group { name: name.clone(), founder, issuer, issuer_nickname: nickname, epoch, signature, active: true, partial: true, ..Default::default() };
        for (who, person) in about["membri"].as_object().into_iter().flatten() {
            group.members.insert(who.clone(), Person { nickname: text(&person["nickname"]), epoch: person["epoca"].as_u64().unwrap_or(0), ..Default::default() });
        }
        self.save(|c| {
            self.save_group(c, gid, &group)?;
            for (who, person) in &group.members {
                store::put_name(c, account, who, &person.nickname, 1)?;
            }
            store::put_chat(c, account, gid, Some(&name), about["creatoIl"].as_i64().unwrap_or(0) / 1000, None)?;
            store::put_role(c, account, gid, role::TACITUS_GROUP, "")
        });
        state.groups.insert(gid.into(), group);
        state.devices.join_later(gid);
        Ok(())
    }

    /// Racconta agli altri dispositivi un gruppo in cui si è entrati da qui.
    fn share_group(&self, gid: &str) {
        let told = {
            let state = self.state();
            let Some(group) = state.groups.get(gid).filter(|g| g.active) else { return };
            let members: serde_json::Map<String, Value> =
                group.members.iter().map(|(who, p)| (who.clone(), json!({"tacitusId": who, "nickname": p.nickname, "epoca": p.epoch.max(1)}))).collect();
            let mut seal = json!({
                "creatoreNickname": group.issuer_nickname, "creatoreIdentityNickname": group.issuer.born, "creatorePublicKey": group.issuer.public_key,
                "epoca": group.epoch, "firma": group.signature,
            });
            if group.founder != group.issuer.id {
                seal["fondatoreId"] = json!(group.founder);
            }
            json!({
                "kind": "gruppo.stato", "groupId": gid, "nome": group.name, "creatoreId": group.issuer.id, "stato": "attivo", "epocaCorrente": group.epoch_now().max(1),
                "certificatoMembro": seal, "membri": members, "invitatiInAttesa": {}, "revoche": {}, "creatoIl": now_ms(),
            })
        };
        self.share(told, None);
    }

    /// Dopo lo stato del gruppo, legge le espulsioni che non ci stavano: solo allora si distribuiscono chiavi.
    async fn settle(&self, gid: &str, state: &Value) -> Result<()> {
        let mut offset = state["revocations"].as_array().map_or(0, Vec::len);
        let total = state["total_revocations"].as_u64().unwrap_or(0) as usize;
        while offset < total {
            let page = self.ask(json!({"type": "group.revocations.sync", "group_id": gid, "offset": offset, "revocations": []})).await?;
            let got = page["revocations"].as_array().map_or(0, Vec::len);
            if got == 0 {
                bail!("espulsioni mancanti");
            }
            offset += got;
        }
        let mut state = self.state();
        let state = &mut *state;
        if let Some(group) = state.groups.get_mut(gid).filter(|g| g.active) {
            group.shut.clone_from(&state.blocked);
            group.partial = false;
            self.spread(gid, group);
        }
        Ok(())
    }

    /// Il gruppo non c'è più, o non ne faccio più parte: la chat resta da leggere.
    pub(super) fn lose_group(&self, gid: &str) {
        self.state().groups.remove(gid);
        self.save(|c| {
            forget(c, &self.account, "group", gid)?;
            c.execute("DELETE FROM tacitus WHERE account=?1 AND kind='owed' AND id LIKE ?2", [&self.account, &format!("{gid} %")])?;
            forget(c, &self.account, "group_keys", gid)
        });
        self.hub.update_live(&self.account, gid, |live| live.group = None);
    }

    pub(super) fn group_frame(&self, kind: &str, frame: &Value) -> Result<()> {
        let gid = text(&frame["group_id"]);
        let who = text(&frame["tacitus_id"]);
        let account = self.account.as_str();
        let mut lost = false;
        {
            let mut state = self.state();
            let state = &mut *state;
            if kind == "group.invite.received" {
                return self.invited(state, &gid, frame);
            }
            let Some(group) = state.groups.get_mut(&gid) else { return Ok(()) };
            group.shut.clone_from(&state.blocked);
            match kind {
                "group.roles.updated" => {
                    change_roles(&gid, group, frame["changes"].as_array().map(Vec::as_slice).unwrap_or_default())?;
                    self.save(|c| self.save_group(c, &gid, group));
                    self.show_group(&gid, group);
                }
                "group.state" => {
                    self.group_state(&gid, group, frame)?;
                    lost = !group.active;
                }
                "group.revocations.synced" => {
                    self.expel(&gid, group, frame["revocations"].as_array().map(Vec::as_slice).unwrap_or_default())?;
                    lost = !group.active;
                }
                "group.member.online" => {
                    let known = group.members.get(&who).map(|m| m.epoch);
                    let person = group.members.entry(who.clone()).or_default();
                    let epoch = frame["member_epoch"].as_u64().unwrap_or(0);
                    if group.revoked.get(&who).is_some_and(|r| *r >= epoch) {
                        group.members.remove(&who);
                        return Ok(());
                    }
                    (person.nickname, person.epoch, person.online) = (text(&frame["nickname"]), epoch, true);
                    if !frame["device_ids"].is_null() {
                        person.devices = texts(&frame["device_ids"]);
                    } else if let Some(device) = frame["device_id"].as_str().filter(|d| !person.devices.iter().any(|x| x == d)) {
                        person.devices.push(device.into());
                    }
                    let last = group.epochs.entry(who.clone()).or_default();
                    *last = epoch.max(*last);
                    let nickname = text(&frame["nickname"]);
                    self.save(|c| store::put_name(c, account, &who, &nickname, 1));
                    if group.counted && known != Some(epoch) {
                        self.arrived(&gid, group, &who, epoch);
                    }
                    self.spread(&gid, group);
                    self.show_group(&gid, group);
                }
                "group.member.offline" => {
                    if let Some(person) = group.members.get_mut(&who) {
                        if !frame["device_ids"].is_null() {
                            person.devices = texts(&frame["device_ids"]);
                        } else {
                            person.devices.retain(|d| Some(d.as_str()) != frame["device_id"].as_str());
                        }
                        person.online = frame["online"] == true || !person.devices.is_empty();
                        group.keys.pairs.retain(|(id, _), s| *id != who || s.is_ready());
                    }
                    self.show_group(&gid, group);
                }
                "group.member.left" => {
                    group.members.remove(&who);
                    self.spread(&gid, group);
                    self.show_group(&gid, group);
                }
                "group.member.removed" => {
                    let target = text(&frame["target_id"]);
                    let signer = frame["issuer_id"].as_str().unwrap_or(&group.founder).to_string();
                    if !group.can_remove(&signer, &target) {
                        bail!("espulsione non autorizzata");
                    }
                    let one = json!({"target_id": target, "epoch": frame["epoch"], "issuer_id": signer, "revocation_signature": frame["revocation_signature"]});
                    self.expel(&gid, group, &[one])?;
                    self.spread(&gid, group);
                    self.show_group(&gid, group);
                    lost = !group.active;
                }
                "group.member.nickname.updated" => {
                    let nickname = text(&frame["nickname"]);
                    if let Some(person) = group.members.get_mut(&who) {
                        person.nickname = nickname.clone();
                    }
                    self.save(|c| store::put_name(c, account, &who, &nickname, 1));
                }
                "group.dissolved" => {
                    wire::verify_group_dissolve(&raw(&gid)?, &group.doc(group.owner())?, &decode(&frame["dissolution_signature"])?)?;
                    lost = true;
                }
                "group.invite.accepted" => {
                    let last = group.epochs.entry(text(&frame["target_id"])).or_default();
                    *last = frame["member_epoch"].as_u64().unwrap_or(0).max(*last);
                }
                "group.invite.cancelled" if text(&frame["target_id"]) == self.me.id && !group.active => {
                    lost = true;
                    self.hub.save(account, self.hub.store.clear_chat(account, &gid, true));
                }
                "group.call.state" | "group.call.participant_joined" | "group.call.participant_left" => self.gathering(&mut state.calls, kind, &gid, frame, state.drained),
                "group.call.signal" => state.calls.pass(&gid, frame),
                "group.pairwise.received" => self.pairwise(&gid, group, frame, state.drained)?,
                "group.message.received" => self.group_letter(&gid, group, frame, state.drained)?,
                _ => {}
            }
        }
        if lost {
            self.lose_group(&gid);
        }
        Ok(())
    }

    fn invited(&self, state: &mut State, gid: &str, frame: &Value) -> Result<()> {
        let account = self.account.as_str();
        let issuer = Doc {
            id: text(&frame["creator_id"]),
            born: text(if frame["creator_identity_nickname"].is_null() { &frame["creator_nickname"] } else { &frame["creator_identity_nickname"] }),
            public_key: text(&frame["creator_public_key"]),
        };
        let founder = frame["founder_id"].as_str().unwrap_or(&issuer.id).to_string();
        let (name, epoch, signature) = (text(&frame["group_name"]), frame["member_epoch"].as_u64().unwrap_or(0), text(&frame["member_signature"]));
        if issuer.id == self.me.id || state.blocked.contains(&issuer.id) || state.blocked.contains(&founder) {
            return Ok(());
        }
        if state.groups.get(gid).is_some_and(|g| g.active || g.epoch >= epoch || g.founder != founder) {
            return Ok(());
        }
        wire::verify_group_member(&raw(gid)?, &issuer.document()?, &raw(&self.me.id)?, epoch, &name, &B64.decode(&signature)?)?;
        let group = Group { name: name.clone(), founder, issuer, issuer_nickname: text(&frame["creator_nickname"]), epoch, signature, ..Default::default() };
        let host = group.issuer_nickname.clone();
        self.save(|c| {
            self.save_group(c, gid, &group)?;
            store::put_name(c, account, &group.issuer.id, &host, 1)?;
            store::put_chat(c, account, gid, Some(&name), now(), Some(1))?;
            store::put_role(c, account, gid, role::TACITUS_INVITE, "")
        });
        state.groups.insert(gid.into(), group);
        if state.drained {
            self.hub.incoming(account, gid, "", now(), "", &tf!("{host} ti invita nel gruppo", "{host} invites you to the group"));
        }
        Ok(())
    }

    fn group_state(&self, gid: &str, group: &mut Group, frame: &Value) -> Result<()> {
        if frame["role_revision"].as_u64().unwrap_or(0) != group.roles.revision {
            bail!("ruoli non aggiornati");
        }
        self.expel(gid, group, frame["revocations"].as_array().map(Vec::as_slice).unwrap_or_default())?;
        if group.revoked.get(&self.me.id).is_some_and(|r| *r >= group.epoch) {
            return Ok(());
        }
        let account = self.account.as_str();
        let mut members = BTreeMap::new();
        for entry in frame["members"].as_array().into_iter().flatten() {
            let (who, epoch) = (text(&entry["tacitus_id"]), entry["member_epoch"].as_u64().unwrap_or(0));
            if group.revoked.get(&who).is_some_and(|r| *r >= epoch) {
                continue;
            }
            let last = group.epochs.entry(who.clone()).or_default();
            *last = epoch.max(*last);
            members.insert(who, Person { nickname: text(&entry["nickname"]), epoch, online: entry["online"] != false, devices: texts(&entry["device_ids"]) });
        }
        let before = std::mem::replace(&mut group.members, members);
        let counted = std::mem::replace(&mut group.counted, true);
        group.active = true;
        group.partial = true;
        // Un gruppo già in elenco (invito, o arrivato da un altro dispositivo) tiene la sua ora.
        let known = self.hub.store.chat(account, gid);
        let fresh = known.is_none();
        let settled = known.is_some_and(|c| c.role == role::TACITUS_INVITE).then_some(0);
        self.save(|c| {
            self.save_group(c, gid, group)?;
            for (who, person) in &group.members {
                store::put_name(c, account, who, &person.nickname, 1)?;
            }
            store::put_chat(c, account, gid, Some(&group.name), if fresh { now() } else { 0 }, settled)?;
            store::put_role(c, account, gid, role::TACITUS_GROUP, "")
        });
        // Chi c'era già quando si entra non è un arrivo, e l'elenco avuto da un altro dispositivo può essere incompleto.
        for (who, person) in group.members.iter().filter(|(who, p)| counted && **who != self.me.id && before.get(*who).map(|b| b.epoch) != Some(p.epoch)) {
            self.arrived(gid, group, who, person.epoch);
        }
        self.show_group(gid, group);
        Ok(())
    }

    /// L'elenco di chi fa parte del gruppo lo tiene il server: chi entra si annota nella chat, così non passa inosservato.
    fn arrived(&self, gid: &str, group: &Group, who: &str, epoch: u64) {
        let name = self.hub.store.name(&self.account, who);
        let text = tf!("{name} ora fa parte del gruppo", "{name} is now in the group");
        let msg = Msg { id: format!("ingresso-{who}-{epoch}"), ts: now(), sender: gid.into(), text, status: delivery::DELIVERED, ..Default::default() };
        self.save(|c| {
            store::put_name(c, &self.account, gid, &group.name, 1)?;
            store::put_message(c, &self.account, gid, &msg, true).map(drop)
        });
    }

    /// Bloccare o sbloccare qualcuno cambia la chiave dei gruppi in comune.
    pub(super) fn reshut(&self, state: &mut State) {
        for (gid, group) in state.groups.iter_mut().filter(|(_, g)| g.active) {
            let freed: Vec<String> = group.shut.difference(&state.blocked).cloned().collect();
            group.shut.clone_from(&state.blocked);
            self.spread(gid, group);
            // Chi era bloccato non lo sa e crede valida la vecchia sessione: deve cominciare chi ha sbloccato.
            for place in group.online(&self.me.id) {
                if freed.contains(&place.0) && !group.keys.pairs.contains_key(&place) {
                    self.greet_member(gid, &mut group.keys, &place);
                }
            }
        }
    }

    /// Le espulsioni valgono solo se firmate da chi le ha decise.
    fn expel(&self, gid: &str, group: &mut Group, list: &[Value]) -> Result<()> {
        for one in list {
            let (target, epoch) = (text(&one["target_id"]), one["epoch"].as_u64().unwrap_or(0));
            let signer = one["issuer_id"].as_str().unwrap_or(&group.founder);
            wire::verify_group_revoke(&raw(gid)?, &group.doc(signer)?, &raw(&target)?, epoch, &decode(&one["revocation_signature"])?)?;
            group.revoke(&target, epoch);
            if target == self.me.id && epoch >= group.epoch {
                group.active = false;
            }
        }
        self.save(|c| self.save_group(c, gid, group));
        Ok(())
    }

    /// Mette in pari le chiavi con chi c'è: via chi è uscito, chiave nuova se il gruppo è cambiato, e consegna a chi manca.
    fn spread(&self, gid: &str, group: &mut Group) {
        if !group.active || group.partial {
            return;
        }
        let me = self.me.id.as_str();
        let peers: BTreeSet<String> = group.members.keys().filter(|who| *who != me && !group.shut.contains(*who)).cloned().collect();
        let online = group.online(me);
        let keys = &mut group.keys;
        let changed = keys.peers != peers;
        if changed {
            keys.pairs.retain(|p, _| peers.contains(&p.0));
            keys.theirs.retain(|p, _| peers.contains(&p.0));
            keys.peers = peers.clone();
        }
        if changed || keys.mine.is_none() {
            keys.given.clear();
            keys.mine = None;
            if !peers.is_empty() {
                let made = raw(gid).and_then(|gid| Ok(GroupSenderKey::new(&gid, &raw(me)?)?));
                keys.mine = made.inspect_err(|e| eprintln!("tacitus: chiave del gruppo: {e:#}")).ok();
                keys.wait = Some(Instant::now() + SPREADING);
            }
        }
        for place in &online {
            if self.me.leads(&place.0) && !keys.pairs.contains_key(place) {
                self.greet_member(gid, keys, place);
            }
        }
        for place in keys.pairs.iter().filter(|(p, s)| s.is_ready() && !keys.given.contains(*p)).map(|(p, _)| p.clone()).collect::<Vec<_>>() {
            self.give_key(gid, keys, &place);
        }
        self.save_keys(gid, group);
        self.hub.ring();
    }

    fn send_pair(&self, gid: &str, place: &Place, kind: &str, body: &str) {
        let mut frame = json!({"type": "group.pairwise.send", "group_id": gid, "to_id": place.0, "kind": kind, "body": body});
        if place.1 != NAMELESS {
            frame["to_device_id"] = json!(place.1);
        }
        self.tell(frame);
    }

    fn greet_member(&self, gid: &str, keys: &mut Keys, place: &Place) {
        keys.given.remove(place);
        keys.greeted.insert(place.clone(), Instant::now());
        match greet(&self.me, &mut keys.pairs, place) {
            Ok(Some(body)) => self.send_pair(gid, place, "handshake", &body),
            Ok(None) => {}
            Err(e) => eprintln!("tacitus: saluto nel gruppo: {e:#}"),
        }
    }

    fn give_key(&self, gid: &str, keys: &mut Keys, place: &Place) {
        let (Some(mine), Some(session)) = (&keys.mine, keys.pairs.get_mut(place)) else { return };
        match mine.distribution_json().and_then(|key| session.encrypt_content(&key, now_ms())) {
            Ok(body) => {
                self.send_pair(gid, place, "sender_key", &body);
                keys.given.insert(place.clone());
                self.due.lock().unwrap().insert(gid.into());
            }
            Err(e) => eprintln!("tacitus: consegna della chiave: {e}"),
        }
    }

    /// Riprova con chi è collegato e non ha completato la stretta di mano, chiunque dovesse cominciare.
    pub(super) fn mend_groups(&self, state: &mut State) {
        for (gid, group) in state.groups.iter_mut().filter(|(_, g)| g.active && !g.partial) {
            let online = group.online(&self.me.id);
            let keys = &mut group.keys;
            if keys.wait.is_some_and(|until| Instant::now() >= until) {
                keys.wait = None;
                self.hub.ring();
            }
            for place in &online {
                // Chi non deve cominciare dà all'altro il tempo di farlo: due saluti incrociati fanno perdere il primo messaggio.
                let waiting = keys.greeted.entry(place.clone()).or_insert_with(Instant::now).elapsed() < super::STALLED;
                if !waiting && !keys.pairs.get(place).is_some_and(|s| s.is_ready()) {
                    self.greet_member(gid, keys, place);
                }
            }
        }
    }

    fn pairwise(&self, gid: &str, group: &mut Group, frame: &Value, alert: bool) -> Result<()> {
        let place = super::sender_of(frame);
        let body = text(&frame["body"]);
        if !group.members.contains_key(&place.0) || place.0 == self.me.id || group.shut.contains(&place.0) {
            return Ok(());
        }
        let keys = &mut group.keys;
        if frame["kind"] == "handshake" {
            keys.greeted.insert(place.clone(), Instant::now());
            let offer = serde_json::from_str::<Value>(&body)?["type"] == "offer";
            let (reply, ready) = shake(&self.me, &mut keys.pairs, &place, &body)?;
            if offer && reply.is_some() {
                keys.given.remove(&place);
            }
            if let Some(body) = reply {
                self.send_pair(gid, &place, "handshake", &body);
            }
            if ready && !group.partial {
                self.give_key(gid, &mut group.keys, &place);
                self.save_keys(gid, group);
                self.hub.ring();
            }
            return Ok(());
        }
        let session = keys.pairs.get_mut(&place).filter(|s| s.is_ready()).context("nessuna sessione nel gruppo")?;
        let key = session.decrypt(&body)?.content.clone().context("chiave mancante")?;
        let key = GroupReceiverKey::from_distribution_json(&raw(gid)?, &raw(&place.0)?, &key)?;
        let received = keys.theirs.entry(place).or_default();
        match received.iter().position(|k| k.key_id() == key.key_id()) {
            // Una chiave più indietro farebbe rileggere messaggi già letti.
            Some(n) if key.iteration() <= received[n].iteration() => {}
            Some(n) => received[n] = key,
            None => {
                received.push(key);
                if received.len() > KEYS {
                    received.remove(0);
                }
            }
        }
        self.save_keys(gid, group);
        for early in std::mem::take(&mut group.early) {
            self.group_letter(gid, group, &early, alert)?;
        }
        Ok(())
    }

    fn group_letter(&self, gid: &str, group: &mut Group, frame: &Value, alert: bool) -> Result<()> {
        let place = super::sender_of(frame);
        let body = text(&frame["body"]);
        if place.0 == self.me.id || !group.members.contains_key(&place.0) || group.shut.contains(&place.0) {
            return Ok(());
        }
        let wanted = serde_json::from_str::<Value>(&body)?["header"]["key_id"].as_str().and_then(|k| B64.decode(k).ok());
        let received = group.keys.theirs.get_mut(&place).and_then(|keys| keys.iter_mut().find(|k| wanted.as_deref() == Some(&k.key_id()[..])));
        let Some(key) = received else {
            // La chiave può essere ancora in viaggio.
            if group.early.len() < EARLY {
                group.early.push(frame.clone());
            }
            let recent = group.keys.greeted.get(&place).is_some_and(|at| at.elapsed() < super::STALLED);
            if alert && !recent && !group.partial {
                self.greet_member(gid, &mut group.keys, &place);
            }
            return Ok(());
        };
        let plain = key.decrypt(&body)?;
        let packed = group.keys.pack()?;
        self.store_item(gid, &place.0, &plain.message_id, plain.created_at, content::read(&plain), alert, |c| keep(c, &self.account, "group_keys", gid, &packed))
    }

    pub(super) async fn deliver_to_group(&self, gid: &str, id: &str, body: &Body) -> Result<i64> {
        let at = now_ms();
        let missing = self.send_to_group(gid, id, at, body).await?;
        let (content, body) = match body {
            Body::Text(text) => (false, text),
            Body::Content(content) => (true, content),
        };
        if !missing.is_empty() && !(content && PASSING.iter().any(|kind| content::is(body, kind))) {
            self.owe(gid, &Owed { id: id.into(), at, content, body: body.clone(), missing });
            self.show_owed(gid);
        }
        Ok(delivery::SENT)
    }

    /// Manda al gruppo, e dice chi ne fa parte ma non ha ancora la chiave: quel messaggio non lo può leggere.
    async fn send_to_group(&self, gid: &str, id: &str, at: u64, body: &Body) -> Result<BTreeSet<String>> {
        let (packed, missing) = {
            let mut state = self.state();
            let group = state.groups.get_mut(gid).filter(|g| g.active).ok_or_else(|| anyhow!(Refused(t!("non fai più parte del gruppo", "you're no longer in this group").into())))?;
            let online = group.online(&self.me.id);
            if group.partial || !group.keys.ready(&online) {
                bail!(NotYet);
            }
            let reached = group.keys.reached();
            let missing = group.keys.peers.iter().filter(|who| !reached.contains(who.as_str())).cloned().collect();
            let mine = group.keys.mine.as_mut().context("chiave del gruppo")?;
            let id = content::envelope(id);
            let packed = match body {
                Body::Text(text) => mine.encrypt_with_id(text, at, &id)?,
                Body::Content(content) => mine.encrypt_content_with_id(content, at, &id)?,
            };
            self.save_keys(gid, group);
            (packed, missing)
        };
        self.ask(json!({"type": "group.message.send", "group_id": gid, "body": packed})).await?;
        Ok(missing)
    }

    // ---- chi non ha potuto leggere ----

    fn owe(&self, gid: &str, owed: &Owed) {
        self.save(|c| keep(c, &self.account, "owed", &owed.key(gid), &serde_json::to_string(owed).unwrap_or_default()));
    }

    fn owed(&self, gid: &str) -> Vec<Owed> {
        let rows = kept(&self.hub.store, &self.account, "owed").unwrap_or_default();
        let mut owed: Vec<Owed> = rows.iter().filter(|(key, _)| key.starts_with(gid)).filter_map(|(_, v)| serde_json::from_str(v).ok()).collect();
        owed.sort_by_key(|o| o.at);
        owed
    }

    pub(super) fn take_due(&self) -> BTreeSet<String> {
        std::mem::take(&mut self.due.lock().unwrap())
    }

    /// Rimanda i messaggi a chi ha avuto la chiave dopo che erano partiti. Il numero e l'ora restano quelli:
    /// chi li aveva già letti li riconosce e non se ne accorge.
    pub(super) async fn repay(&self, gid: &str) {
        let _turn = self.repaying.lock().await;
        for mut owed in self.owed(gid) {
            let key = owed.key(gid);
            let reached = {
                let state = self.state();
                let Some(group) = state.groups.get(gid).filter(|g| g.active && !g.partial) else { return };
                owed.missing.retain(|who| group.members.contains_key(who));
                group.keys.reached().iter().any(|who| owed.missing.contains(*who))
            };
            let old = owed.at + TOO_OLD < now_ms();
            let body = self.again(gid, &owed).filter(|_| !old && !owed.missing.is_empty());
            let Some(body) = body else {
                self.save(|c| forget(c, &self.account, "owed", &key));
                continue;
            };
            if !reached {
                continue;
            }
            match self.send_to_group(gid, &owed.id, owed.at, &body).await {
                Ok(still) => {
                    owed.missing.retain(|who| still.contains(who));
                    if owed.missing.is_empty() {
                        self.save(|c| forget(c, &self.account, "owed", &key));
                    } else {
                        self.owe(gid, &owed);
                    }
                }
                Err(e) => {
                    // Si riprova tra poco: le chiavi stanno ancora girando, o il server chiede di rallentare.
                    if e.is::<NotYet>() || e.downcast_ref::<Denied>().is_some_and(Denied::passing) {
                        self.due.lock().unwrap().insert(gid.into());
                    } else {
                        eprintln!("tacitus: messaggio da rimandare: {e:#}");
                    }
                    break;
                }
            }
        }
        self.show_owed(gid);
    }

    /// Il messaggio com'è adesso: se nel frattempo è stato corretto parte già corretto, se non c'è più non parte.
    fn again(&self, gid: &str, owed: &Owed) -> Option<Body> {
        let msg = self.hub.store.message(&self.account, gid, &owed.id).filter(|m| !m.deleted)?;
        if !owed.content {
            return Some(Body::Text(if msg.edited { msg.text } else { owed.body.clone() }));
        }
        let mut content: Value = serde_json::from_str(&owed.body).ok()?;
        if msg.edited && content["text"].is_string() {
            content["text"] = json!(msg.text);
        }
        Some(Body::Content(content.to_string()))
    }

    fn show_owed(&self, gid: &str) {
        let waiting: BTreeSet<String> = self.owed(gid).into_iter().flat_map(|o| o.missing).collect();
        let names = waiting.iter().map(|who| self.hub.store.name(&self.account, who)).collect();
        self.hub.update_live(&self.account, gid, |live| live.unreached = names);
    }

    fn show_group(&self, gid: &str, group: &Group) {
        let shown = |(who, person): (&String, &Person)| Shown {
            id: who.clone(),
            name: self.hub.store.known_name(&self.account, who).unwrap_or_else(|| person.nickname.clone()),
            admin: group.manages(who),
            me: *who == self.me.id,
            online: person.online,
            address: who.clone(),
        };
        let members: Vec<Shown> = group.members.iter().map(shown).collect();
        let info = GroupInfo { total: members.len(), members, i_am_admin: group.manages(&self.me.id), only_admins_edit: true, ..Default::default() };
        self.hub.update_live(&self.account, gid, |live| live.group = Some(info));
    }

    pub(super) fn info(&self, chat: &str) {
        let state = self.state();
        match state.groups.get(chat) {
            Some(group) => self.show_group(chat, group),
            None => {
                let blocked = state.blocked.contains(chat);
                let known = state.contacts.get(chat).is_some_and(|c| c.active);
                self.hub.update_live(&self.account, chat, |live| (live.blocked, live.contact) = (blocked, known));
            }
        }
    }

    pub(super) async fn answer_invite(&self, gid: &str, accept: bool) -> Result<()> {
        let answer = self.ask(json!({"type": "group.invite.respond", "group_id": gid, "accepted": accept})).await?;
        if !accept {
            self.lose_group(gid);
            return self.hub.store.clear_chat(&self.account, gid, true);
        }
        if answer["type"] == "group.state" {
            self.settle(gid, &answer).await?;
            self.share_group(gid);
            return Ok(());
        }
        let join = self.state().groups.get(gid).context(t!("il gruppo non è disponibile", "the group isn't available"))?.join_frame(gid);
        let state = self.ask(join).await?;
        self.settle(gid, &state).await?;
        self.share_group(gid);
        Ok(())
    }

    pub(super) async fn create_group(&self, name: &str, people: &[String]) -> Result<()> {
        let name = wire::normalize_group_name(name).map_err(|_| anyhow!(t!("il nome del gruppo va da 3 a 32 caratteri", "group names are 3 to 32 characters")))?;
        let gid = wire::generate_group_id()?;
        let mine = raw(&self.me.id)?;
        let signature = encode(&self.me.sign(&wire::group_member_payload(&raw(&gid)?, &mine, &mine, 1, &name)?)?);
        let issuer = Doc { id: self.me.id.clone(), born: self.me.born.clone(), public_key: encode(&self.me.public) };
        let group = Group { name, founder: self.me.id.clone(), issuer, issuer_nickname: self.me.nickname(), epoch: 1, signature, ..Default::default() };
        let join = group.join_frame(&gid);
        self.state().groups.insert(gid.clone(), group);
        match self.ask(join).await {
            Ok(state) => self.settle(&gid, &state).await?,
            Err(e) => {
                self.state().groups.remove(&gid);
                return Err(e);
            }
        }
        self.share_group(&gid);
        self.hub.notify(Notice::Open { account: self.account.clone(), chat: gid.clone() });
        self.invite(&gid, people).await
    }

    pub(super) async fn invite(&self, gid: &str, people: &[String]) -> Result<()> {
        for who in people {
            let frame = {
                let mut state = self.state();
                let group = state.groups.get_mut(gid).filter(|g| g.active).context(t!("il gruppo non è disponibile", "the group isn't available"))?;
                if !group.manages(&self.me.id) {
                    bail!(t!("solo chi amministra il gruppo può invitare", "only group admins can invite"));
                }
                let epoch = group.epoch_now() + u64::from(group.revoked.contains_key(who));
                group.epochs.insert(who.clone(), epoch);
                let payload = wire::group_member_payload(&raw(gid)?, &raw(&self.me.id)?, &raw(who)?, epoch, &group.name)?;
                json!({
                    "type": "group.invite.send", "group_id": gid, "group_name": group.name, "target_id": who, "creator_nickname": self.me.nickname(),
                    "creator_identity_nickname": self.me.born, "creator_public_key": encode(&self.me.public),
                    "member_epoch": epoch, "member_signature": encode(&self.me.sign(&payload)?),
                })
            };
            let name = self.hub.store.name(&self.account, who);
            self.ask(frame).await.with_context(|| tf!("{name} non si può invitare", "couldn't invite {name}"))?;
        }
        if !people.is_empty() {
            self.hub.notify(Notice::Done(t!("Inviti mandati: chi accetta entra nel gruppo", "Invites sent: whoever accepts joins the group").into()));
        }
        Ok(())
    }

    pub(super) async fn remove_member(&self, gid: &str, who: &str) -> Result<()> {
        let frame = {
            let state = self.state();
            let group = state.groups.get(gid).context(t!("il gruppo non è disponibile", "the group isn't available"))?;
            if !group.can_remove(&self.me.id, who) {
                bail!(t!("non puoi togliere questa persona", "you can't remove this person"));
            }
            let epoch = group.epoch_now() + 1;
            let payload = wire::group_revoke_payload(&raw(gid)?, &raw(&self.me.id)?, &raw(who)?, epoch)?;
            json!({"type": "group.member.remove", "group_id": gid, "target_id": who, "epoch": epoch, "revocation_signature": encode(&self.me.sign(&payload)?)})
        };
        let epoch = frame["epoch"].as_u64().unwrap_or(0);
        self.ask(frame).await?;
        let mut state = self.state();
        if let Some(group) = state.groups.get_mut(gid) {
            group.revoke(who, epoch);
            self.spread(gid, group);
            self.show_group(gid, group);
        }
        Ok(())
    }

    pub(super) async fn set_admin(&self, gid: &str, who: &str, on: bool) -> Result<()> {
        let frame = {
            let state = self.state();
            let group = state.groups.get(gid).context(t!("il gruppo non è disponibile", "the group isn't available"))?;
            if group.owner() != self.me.id {
                bail!(t!("solo chi possiede il gruppo può farlo", "only the group owner can do this"));
            }
            let epoch = group.members.get(who).context(t!("non è nel gruppo", "not in the group"))?.epoch;
            let (action, revision) = (if on { "promote" } else { "demote" }, group.roles.revision + 1);
            let signature = encode(&self.me.sign(&role_payload(gid, &self.me.id, who, action, revision, epoch))?);
            json!({"type": "group.roles.update", "group_id": gid, "target_id": who, "member_epoch": epoch, "action": action, "revision": revision, "signature": signature})
        };
        self.ask(frame).await.map(drop)
    }

    /// Chi possiede il gruppo, uscendo, lo chiude per tutti: Tacitus non permette di lasciarlo senza nessuno.
    pub(super) async fn leave_group(&self, gid: &str) -> Result<()> {
        let mine = self.state().groups.get(gid).is_some_and(|g| g.owner() == self.me.id);
        let frame = if mine {
            let payload = wire::group_dissolve_payload(&raw(gid)?, &raw(&self.me.id)?)?;
            json!({"type": "group.delete", "group_id": gid, "dissolution_signature": encode(&self.me.sign(&payload)?)})
        } else {
            json!({"type": "group.leave", "group_id": gid})
        };
        self.ask(frame).await?;
        self.lose_group(gid);
        self.share(json!({"kind": "gruppo.rimosso", "groupId": gid, "motivo": if mine { "eliminato" } else { "rimosso" }}), None);
        Ok(())
    }
}
