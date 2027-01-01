//! Come farsi raggiungere da fuori: si chiede a un server STUN il proprio indirizzo pubblico e, se c'è, a un server TURN di fare da ponte.
//! È il minimo che serve alle chiamate (RFC 8489 e 8656), solo su UDP.

use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant};

use hmac::{Hmac, KeyInit, Mac};
use md5::Md5;
use serde_json::Value;
use sha1::Sha1;
use sha2::Digest;

const COOKIE: u32 = 0x2112_A442;
const BINDING: u16 = 0x0001;
const ALLOCATE: u16 = 0x0003;
const REFRESH: u16 = 0x0004;
const PERMIT: u16 = 0x0008;
const SEND: u16 = 0x0016;
const DATA: u16 = 0x0017;
const SUCCESS: u16 = 0x0100;
const FAILURE: u16 = 0x0110;

const USERNAME: u16 = 0x0006;
const INTEGRITY: u16 = 0x0008;
const ERROR: u16 = 0x0009;
const LIFETIME: u16 = 0x000D;
const PEER: u16 = 0x0012;
const PAYLOAD: u16 = 0x0013;
const REALM: u16 = 0x0014;
const NONCE: u16 = 0x0015;
const RELAYED: u16 = 0x0016;
const TRANSPORT: u16 = 0x0019;
const MAPPED: u16 = 0x0020;

/// Quante volte si ripete una domanda senza risposta.
const TRIES: u8 = 6;
/// Un permesso dura cinque minuti.
const PERMITTED: Duration = Duration::from_secs(240);

/// Un server già tradotto in indirizzo. Con nome e parola d'ordine fa anche da ponte.
#[derive(Clone, Debug, PartialEq)]
pub struct Server {
    pub address: SocketAddr,
    pub login: Option<(String, String)>,
}

/// I server indicati da Tacitus, in ordine: nome, porta e accesso. Quelli che non parlano UDP non servono.
pub fn listed(list: &Value) -> Vec<(String, Option<(String, String)>)> {
    let mut found = Vec::new();
    for entry in list.as_array().into_iter().flatten() {
        let login = entry["username"].as_str().zip(entry["credential"].as_str()).map(|(u, c)| (u.to_string(), c.to_string()));
        for url in entry["urls"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            let Some((scheme, rest)) = url.split_once(':') else { continue };
            let (host, options) = rest.split_once('?').unwrap_or((rest, ""));
            if options.contains("transport=tcp") || host.is_empty() {
                continue;
            }
            let bare = !host.contains(':') || host.ends_with(']');
            let host = if bare { format!("{host}:3478") } else { host.to_string() };
            match scheme {
                "stun" => found.push((host, None)),
                "turn" if login.is_some() => found.push((host, login.clone())),
                _ => {}
            }
        }
    }
    found
}

/// Traduce i nomi in indirizzi, tutti insieme e senza aspettare troppo.
pub async fn resolve(list: Vec<(String, Option<(String, String)>)>) -> Vec<Server> {
    let asked = list.into_iter().map(|(host, login)| async move {
        let found = tokio::time::timeout(Duration::from_secs(3), tokio::net::lookup_host(host)).await;
        let found: Vec<SocketAddr> = found.ok().and_then(Result::ok).map(Iterator::collect).unwrap_or_default();
        // Uno per famiglia di indirizzi: la presa di casa ne usa una sola.
        let four = found.iter().find(|a| a.is_ipv4());
        let six = found.iter().find(|a| a.is_ipv6());
        four.into_iter().chain(six).map(|a| Server { address: *a, login: login.clone() }).collect::<Vec<_>>()
    });
    futures_util::future::join_all(asked).await.into_iter().flatten().collect()
}

struct Message {
    kind: u16,
    id: [u8; 12],
    parts: Vec<(u16, Vec<u8>)>,
}

impl Message {
    fn new(kind: u16) -> Self {
        let mut id = [0; 12];
        let _ = getrandom::fill(&mut id);
        Self { kind, id, parts: Vec::new() }
    }

    fn with(mut self, kind: u16, value: impl Into<Vec<u8>>) -> Self {
        self.parts.push((kind, value.into()));
        self
    }

    fn part(&self, kind: u16) -> Option<&[u8]> {
        self.parts.iter().find(|(k, _)| *k == kind).map(|(_, v)| v.as_slice())
    }

    fn address(&self, kind: u16) -> Option<SocketAddr> {
        unmix(self.part(kind)?, &self.id)
    }

    /// Con una chiave, in fondo c'è la firma.
    fn pack(&self, key: Option<&[u8]>) -> Vec<u8> {
        let mut out = Vec::with_capacity(64);
        out.extend(self.kind.to_be_bytes());
        out.extend([0, 0]);
        out.extend(COOKIE.to_be_bytes());
        out.extend(self.id);
        for (kind, value) in &self.parts {
            put(&mut out, *kind, value);
        }
        if let Some(key) = key {
            let long = (out.len() - 20 + 24) as u16;
            out[2..4].copy_from_slice(&long.to_be_bytes());
            let mut mac = Hmac::<Sha1>::new_from_slice(key).expect("ogni lunghezza va bene");
            mac.update(&out);
            put(&mut out, INTEGRITY, &mac.finalize().into_bytes());
        }
        let long = (out.len() - 20) as u16;
        out[2..4].copy_from_slice(&long.to_be_bytes());
        out
    }

    fn read(data: &[u8]) -> Option<Self> {
        if data.len() < 20 || data[0] > 3 || data[4..8] != COOKIE.to_be_bytes() {
            return None;
        }
        let kind = u16::from_be_bytes([data[0], data[1]]);
        let long = usize::from(u16::from_be_bytes([data[2], data[3]]));
        let mut rest = data.get(20..20 + long)?;
        let mut parts = Vec::new();
        while rest.len() >= 4 {
            let (kind, size) = (u16::from_be_bytes([rest[0], rest[1]]), usize::from(u16::from_be_bytes([rest[2], rest[3]])));
            parts.push((kind, rest.get(4..4 + size)?.to_vec()));
            rest = rest.get(4 + size.next_multiple_of(4)..).unwrap_or_default();
        }
        Some(Self { kind, id: data[8..20].try_into().ok()?, parts })
    }
}

fn put(out: &mut Vec<u8>, kind: u16, value: &[u8]) {
    out.extend(kind.to_be_bytes());
    out.extend((value.len() as u16).to_be_bytes());
    out.extend(value);
    out.resize(out.len().next_multiple_of(4), 0);
}

/// Gli indirizzi viaggiano mescolati con il numero del messaggio, così i router non li riscrivono.
fn mix(address: SocketAddr, id: &[u8; 12]) -> Vec<u8> {
    let cookie = COOKIE.to_be_bytes();
    let mut out = vec![0, if address.is_ipv4() { 1 } else { 2 }];
    out.extend((address.port() ^ (COOKIE >> 16) as u16).to_be_bytes());
    let mask = cookie.iter().chain(id);
    match address.ip() {
        IpAddr::V4(ip) => out.extend(ip.octets().iter().zip(mask).map(|(a, b)| a ^ b)),
        IpAddr::V6(ip) => out.extend(ip.octets().iter().zip(mask).map(|(a, b)| a ^ b)),
    }
    out
}

fn unmix(value: &[u8], id: &[u8; 12]) -> Option<SocketAddr> {
    let port = u16::from_be_bytes([*value.get(2)?, *value.get(3)?]) ^ (COOKIE >> 16) as u16;
    let cookie = COOKIE.to_be_bytes();
    let plain: Vec<u8> = value[4..].iter().zip(cookie.iter().chain(id)).map(|(a, b)| a ^ b).collect();
    let ip: IpAddr = match value[1] {
        1 => <[u8; 4]>::try_from(plain).ok()?.into(),
        2 => <[u8; 16]>::try_from(plain).ok()?.into(),
        _ => return None,
    };
    Some(SocketAddr::new(ip, port))
}

/// Ciò che si è scoperto.
#[derive(Debug, PartialEq)]
pub enum Found {
    /// Il proprio indirizzo visto da fuori.
    Outside(SocketAddr),
    /// L'indirizzo in prestito dal ponte.
    Bridge(SocketAddr),
    /// Dati arrivati attraverso il ponte.
    Data { from: SocketAddr, bridge: SocketAddr, data: Vec<u8> },
}

struct Question {
    id: [u8; 12],
    kind: u16,
    packet: Vec<u8>,
    tries: u8,
    due: Instant,
}

/// Le domande a un server, da una presa sola.
pub struct Scout {
    server: Server,
    open: Vec<Question>,
    /// Dati con cui il server vuole la firma.
    realm: Option<(Vec<u8>, Vec<u8>)>,
    bridge: Option<SocketAddr>,
    renew: Option<Instant>,
    allowed: Vec<(IpAddr, Instant)>,
    refused: bool,
}

impl Scout {
    pub fn new(server: Server, now: Instant) -> Self {
        let mut scout = Self { server, open: Vec::new(), realm: None, bridge: None, renew: None, allowed: Vec::new(), refused: false };
        if scout.server.login.is_some() { scout.allocate(now) } else { scout.question(Message::new(BINDING), now) }
        scout
    }

    pub fn bridge(&self) -> Option<SocketAddr> {
        self.bridge
    }

    fn key(&self) -> Option<Vec<u8>> {
        let ((user, pass), (realm, _)) = self.server.login.as_ref().zip(self.realm.as_ref())?;
        Some(Md5::digest([user.as_bytes(), b":", realm, b":", pass.as_bytes()].concat()).to_vec())
    }

    fn question(&mut self, mut message: Message, now: Instant) {
        let key = self.key();
        if let (Some((realm, nonce)), Some((user, _))) = (&self.realm, &self.server.login) {
            message = message.with(USERNAME, user.as_bytes()).with(REALM, realm.clone()).with(NONCE, nonce.clone());
        }
        self.open.push(Question { id: message.id, kind: message.kind, packet: message.pack(key.as_deref()), tries: 0, due: now });
    }

    fn allocate(&mut self, now: Instant) {
        self.question(Message::new(ALLOCATE).with(TRANSPORT, [17, 0, 0, 0]), now);
    }

    fn permit(&mut self, ip: IpAddr, now: Instant) {
        let message = Message::new(PERMIT);
        let peer = mix(SocketAddr::new(ip, 0), &message.id);
        self.question(message.with(PEER, peer), now);
    }

    /// Il ponte lascia passare solo gli indirizzi annunciati.
    pub fn allow(&mut self, ip: IpAddr, now: Instant) {
        if self.server.login.is_none() || self.refused || ip.is_ipv4() != self.server.address.is_ipv4() || self.allowed.iter().any(|(known, _)| *known == ip) {
            return;
        }
        self.allowed.push((ip, now + PERMITTED));
        if self.bridge.is_some() {
            self.permit(ip, now);
        }
    }

    /// Da spedire al server adesso, e quando tornare a chiedere.
    pub fn due(&mut self, now: Instant) -> (Vec<Vec<u8>>, Option<Instant>) {
        if self.renew.is_some_and(|at| at <= now) {
            self.renew = Some(now + Duration::from_secs(60));
            self.question(Message::new(REFRESH), now);
        }
        if self.bridge.is_some() {
            let old: Vec<IpAddr> = self.allowed.iter_mut().filter(|(_, until)| *until <= now).map(|(ip, until)| (*until = now + PERMITTED, *ip).1).collect();
            old.into_iter().for_each(|ip| self.permit(ip, now));
        }
        let mut ready = Vec::new();
        for question in self.open.iter_mut().filter(|q| q.due <= now) {
            ready.push(question.packet.clone());
            question.due = now + Duration::from_millis(400) * 2u32.pow(question.tries.into());
            question.tries += 1;
        }
        self.open.retain(|q| q.tries <= TRIES);
        let next = self.open.iter().map(|q| q.due).chain(self.renew).chain(self.allowed.iter().filter(|_| self.bridge.is_some()).map(|a| a.1)).min();
        (ready, next)
    }

    /// Un pacchetto arrivato dal server; `None` se non è per questa domanda.
    pub fn read(&mut self, from: SocketAddr, data: &[u8], now: Instant) -> Option<Vec<Found>> {
        if from != self.server.address {
            return None;
        }
        let message = Message::read(data)?;
        if message.kind == DATA {
            let bridge = self.bridge?;
            return Some(message.address(PEER).zip(message.part(PAYLOAD)).map(|(from, data)| Found::Data { from, bridge, data: data.to_vec() }).into_iter().collect());
        }
        let question = self.open.swap_remove(self.open.iter().position(|q| q.id == message.id)?);
        let mut found = Vec::new();
        if message.kind == question.kind | SUCCESS {
            match question.kind {
                BINDING => found.extend(message.address(MAPPED).map(Found::Outside)),
                ALLOCATE => {
                    found.extend(message.address(MAPPED).map(Found::Outside));
                    self.bridge = message.address(RELAYED);
                    found.extend(self.bridge.map(Found::Bridge));
                    self.schedule(&message, now);
                    for ip in self.allowed.iter().map(|a| a.0).collect::<Vec<_>>() {
                        self.permit(ip, now);
                    }
                }
                REFRESH => self.schedule(&message, now),
                _ => {}
            }
        } else if message.kind == question.kind | FAILURE {
            let code = message.part(ERROR).filter(|e| e.len() >= 4).map_or(0, |e| u16::from(e[2] & 7) * 100 + u16::from(e[3]));
            let fresh = message.part(REALM).or(self.realm.as_ref().map(|r| r.0.as_slice())).map(<[u8]>::to_vec).zip(message.part(NONCE).map(<[u8]>::to_vec));
            // 401 la prima volta è normale: dice con che cosa firmare. 438 vuol dire che quel dato è scaduto.
            if let Some(fresh) = fresh.filter(|_| code == 438 || code == 401 && self.realm.is_none()) {
                self.realm = Some(fresh);
                match question.kind {
                    ALLOCATE => self.allocate(now),
                    REFRESH => self.question(Message::new(REFRESH), now),
                    _ => self.allowed.iter().map(|a| a.0).collect::<Vec<_>>().into_iter().for_each(|ip| self.permit(ip, now)),
                }
            } else if question.kind == ALLOCATE {
                eprintln!("tacitus: il ponte per le chiamate ha rifiutato ({code})");
                self.refused = true;
            }
        }
        Some(found)
    }

    fn schedule(&mut self, message: &Message, now: Instant) {
        let lasts = message.part(LIFETIME).and_then(|v| v.try_into().ok()).map_or(600, u32::from_be_bytes);
        self.renew = Some(now + Duration::from_secs(u64::from(lasts.clamp(60, 3600)) / 2));
    }

    /// Un pacchetto per `to`, da consegnare attraverso il ponte.
    pub fn carry(&self, to: SocketAddr, data: &[u8]) -> Vec<u8> {
        let message = Message::new(SEND);
        let peer = mix(to, &message.id);
        message.with(PEER, peer).with(PAYLOAD, data).pack(None)
    }

    pub fn address(&self) -> SocketAddr {
        self.server.address
    }

    /// Restituisce l'indirizzo in prestito, così il server lo può dare ad altri.
    pub fn farewell(&mut self, now: Instant) -> Option<Vec<u8>> {
        self.bridge.take()?;
        self.question(Message::new(REFRESH).with(LIFETIME, [0; 4]), now);
        self.open.pop().map(|q| q.packet)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn gli_indirizzi_mescolati_tornano_uguali() {
        let id = [7; 12];
        for address in ["192.0.2.1:32853", "[2001:db8:1234:5678:11:2233:4455:6677]:32853"] {
            let address: SocketAddr = address.parse().unwrap();
            assert_eq!(unmix(&mix(address, &id), &id), Some(address));
        }
        assert_eq!(unmix(&[0, 1, 0], &id), None);
    }

    /// L'esempio firmato della RFC 5769 (2.4), con accesso a lungo termine.
    #[test]
    fn la_firma_e_quella_delle_regole() {
        let user = "\u{30DE}\u{30C8}\u{30EA}\u{30C3}\u{30AF}\u{30B9}";
        let key = Md5::digest(format!("{user}:example.org:TheMatrIX")).to_vec();
        let id = [0x78, 0xad, 0x34, 0x33, 0xc6, 0xad, 0x72, 0xc0, 0x29, 0xda, 0x41, 0x2e];
        let message = Message { kind: BINDING, id, parts: vec![(USERNAME, user.into()), (NONCE, "f//499k954d6OL34oL9FSTvy64sA".into()), (REALM, "example.org".into())] };
        let packed = message.pack(Some(&key));
        let signature = [0xf6, 0x70, 0x24, 0x65, 0x6d, 0xd6, 0x4a, 0x3e, 0x02, 0xb8, 0xe0, 0x71, 0x2e, 0x85, 0xc9, 0xa2, 0x8c, 0xa8, 0x96, 0x66];
        assert_eq!(packed[packed.len() - 20..], signature);
        assert_eq!(usize::from(u16::from_be_bytes([packed[2], packed[3]])), packed.len() - 20);
    }

    #[test]
    fn i_server_che_servono() {
        let list = json!([
            {"urls": ["stun:stun.example.com:19302", "stun:altro.example.com"]},
            {"urls": ["turn:t.example.com:3478?transport=udp", "turn:t.example.com:3478?transport=tcp", "turns:t.example.com:5349"], "username": "u", "credential": "c"},
            {"urls": ["turn:senza.example.com"]}
        ]);
        let hosts: Vec<_> = listed(&list).into_iter().map(|(h, l)| (h, l.is_some())).collect();
        assert_eq!(hosts, [("stun.example.com:19302".into(), false), ("altro.example.com:3478".into(), false), ("t.example.com:3478".into(), true)]);
        assert!(listed(&Value::Null).is_empty());
    }

    /// Un server finto: chiede la firma, presta un indirizzo e passa i pacchetti.
    #[test]
    fn il_ponte_dalla_richiesta_ai_dati() {
        let now = Instant::now();
        let address: SocketAddr = "192.0.2.10:3478".parse().unwrap();
        let (peer, bridge): (SocketAddr, SocketAddr) = ("198.51.100.7:5000".parse().unwrap(), "192.0.2.10:50000".parse().unwrap());
        let mut scout = Scout::new(Server { address, login: Some(("u".into(), "p".into())) }, now);
        scout.allow(peer.ip(), now);
        let first = Message::read(&scout.due(now).0[0]).unwrap();
        assert!(first.kind == ALLOCATE && first.part(INTEGRITY).is_none());
        let reply = |to: &Message, kind: u16| Message { kind: to.kind | kind, id: to.id, parts: Vec::new() };
        let refusal = reply(&first, FAILURE).with(ERROR, [0, 0, 4, 1]).with(REALM, "r").with(NONCE, "n");
        assert_eq!(scout.read(address, &refusal.pack(None), now), Some(vec![]));
        let second = Message::read(&scout.due(now).0[0]).unwrap();
        assert!(second.part(INTEGRITY).is_some() && second.part(NONCE) == Some(b"n"));
        let granted = reply(&second, SUCCESS).with(RELAYED, mix(bridge, &second.id)).with(LIFETIME, 600u32.to_be_bytes());
        assert_eq!(scout.read(address, &granted.pack(None), now), Some(vec![Found::Bridge(bridge)]));
        let permission = Message::read(&scout.due(now).0[0]).unwrap();
        assert_eq!((permission.kind, permission.address(PEER).map(|a| a.ip())), (PERMIT, Some(peer.ip())));
        let sent = Message::read(&scout.carry(peer, b"ciao")).unwrap();
        assert_eq!((sent.address(PEER), sent.part(PAYLOAD)), (Some(peer), Some(&b"ciao"[..])));
        let data = Message::new(DATA);
        let from = mix(peer, &data.id);
        let data = data.with(PEER, from).with(PAYLOAD, "eco");
        assert_eq!(scout.read(address, &data.pack(None), now), Some(vec![Found::Data { from: peer, bridge, data: b"eco".to_vec() }]));
        // Da qualcun altro non si accetta niente, e a metà tempo si rinnova.
        assert!(scout.read(peer, &data.pack(None), now).is_none());
        let later = now + Duration::from_secs(301);
        assert!(scout.due(later).0.iter().any(|p| Message::read(p).unwrap().kind == REFRESH));
        assert!(scout.farewell(later).is_some() && scout.bridge().is_none());
    }
}
