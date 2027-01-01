//! Il collegamento diretto con un dispositivo durante una chiamata. `str0m` fa il WebRTC; qui ci sono le prese di rete
//! e la cifratura in più di Tacitus (SFrame), per cui nemmeno chi fa da ponte può ascoltare.

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use str0m::change::{SdpAnswer, SdpOffer, SdpPendingOffer};
use str0m::format::Codec;
use str0m::media::{Direction, Frequency, KeyframeRequestKind, MediaKind, MediaTime, Mid, Pt};
use str0m::net::{Protocol, Receive};
use str0m::rtp::{Extension, ExtensionMap};
use str0m::{Candidate, Event, IceConnectionState, Input, Output, Rtc};
use tacitus_protocol::{SFrameReceiver, SFrameSender, derive_peer_media_epoch_secret};
use tokio::net::UdpSocket;
use tokio::sync::mpsc;

use super::relay::{Found, Scout, Server};
use super::{decode, encode};

/// Quanto può essere grande una descrizione della chiamata, una volta aperta.
const LARGEST: u64 = 256 * 1024;
const PACKED: &str = "z1:";
/// Il primo byte dopo l'intestazione di un pezzo d'immagine cifrato: serve ai lettori WebRTC per non scartarlo.
const MARK: u8 = 0x80;

/// Le descrizioni viaggiano compresse.
pub fn pack_sdp(sdp: &str) -> String {
    let mut out = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
    match out.write_all(sdp.as_bytes()).and_then(|()| out.finish()) {
        Ok(small) => format!("{PACKED}{}", encode(&small)),
        Err(_) => sdp.into(),
    }
}

pub fn open_sdp(sdp: &str) -> Result<String> {
    let Some(small) = sdp.strip_prefix(PACKED) else { return Ok(sdp.into()) };
    let mut out = String::new();
    let small = decode(&small.into())?;
    flate2::read::DeflateDecoder::new(&small[..]).take(LARGEST + 1).read_to_string(&mut out)?;
    if out.len() as u64 > LARGEST {
        bail!("descrizione troppo grande");
    }
    Ok(out)
}

/// Le impronte dei certificati, scritte sempre allo stesso modo per poterle confrontare.
pub fn fingerprints(sdp: &str) -> String {
    let mut found: Vec<String> = sdp
        .lines()
        .filter_map(|line| line.trim().strip_prefix("a=fingerprint:")?.split_once(' '))
        .map(|(kind, value)| format!("{} {}", kind.trim().to_lowercase(), value.trim().to_uppercase()))
        .collect();
    found.sort();
    found.dedup();
    found.join("|")
}

/// Le parti di un fotogramma, ciascuna con il suo codice di inizio.
fn parts(frame: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut at = 0;
    while at + 3 <= frame.len() {
        if frame[at..at + 3] == [0, 0, 1] {
            starts.push(at);
            at += 3;
        } else {
            at += 1;
        }
    }
    let ends = starts.iter().enumerate().skip(1).map(|(n, start)| {
        // Uno zero in più davanti è del codice, non della parte prima.
        let long = *start > starts[n - 1] + 3 && frame[start - 1] == 0;
        start - usize::from(long)
    });
    let ends: Vec<usize> = ends.chain([frame.len()]).collect();
    starts.iter().zip(ends).map(|(start, end)| &frame[start + 3..end]).filter(|part| !part.is_empty()).collect()
}

/// Nei dati non può comparire per caso un codice di inizio.
fn guard(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 8);
    let mut zeros = 0;
    for byte in data {
        if zeros == 2 && *byte <= 3 {
            out.push(3);
            zeros = 0;
        }
        out.push(*byte);
        zeros = if *byte == 0 { zeros + 1 } else { 0 };
    }
    if zeros == 2 {
        out.push(3);
    }
    out
}

fn unguard(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut zeros = 0;
    for byte in data {
        if zeros == 2 && *byte == 3 {
            zeros = 0;
            continue;
        }
        out.push(*byte);
        zeros = if *byte == 0 { zeros + 1 } else { 0 };
    }
    out
}

/// Cifra (o apre) solo le immagini: il resto serve in chiaro a chi trasporta il video.
fn each_part(frame: &[u8], mut change: impl FnMut(&[u8]) -> Result<Vec<u8>>) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(frame.len() + 128);
    for part in parts(frame) {
        out.extend([0, 0, 0, 1, part[0]]);
        if matches!(part[0] & 31, 1..=5) { out.extend(change(&part[1..])?) } else { out.extend(&part[1..]) }
    }
    if out.is_empty() {
        bail!("fotogramma senza inizio");
    }
    Ok(out)
}

fn hide_picture(key: &mut SFrameSender, frame: &[u8]) -> Result<Vec<u8>> {
    each_part(frame, |data| Ok([&[MARK][..], &guard(&key.encrypt_frame(data)?)].concat()))
}

fn show_picture(key: &mut SFrameReceiver, frame: &[u8]) -> Result<Vec<u8>> {
    each_part(frame, |data| Ok(key.decrypt_frame(&unguard(data.strip_prefix(&[MARK]).context("manca il segno")?))?))
}

/// Chi parla e che cosa mostra hanno chiavi diverse, tutte dallo stesso segreto.
struct Mine {
    voice: SFrameSender,
    camera: SFrameSender,
    screen: SFrameSender,
}

struct Theirs {
    voice: SFrameReceiver,
    camera: SFrameReceiver,
    screen: SFrameReceiver,
}

type Secret = [u8; 32];

/// Un pacchetto appena arrivato su una delle prese.
#[derive(Debug)]
pub struct Packet {
    home: SocketAddr,
    from: SocketAddr,
    data: Vec<u8>,
}

/// Una presa di rete e chi la ascolta.
struct Plug {
    home: SocketAddr,
    socket: Arc<UdpSocket>,
    reader: tokio::task::AbortHandle,
    scouts: Vec<Scout>,
}

impl Drop for Plug {
    fn drop(&mut self) {
        for scout in &mut self.scouts {
            if let Some(packet) = scout.farewell(Instant::now()) {
                let _ = self.socket.try_send_to(&packet, scout.address());
            }
        }
        self.reader.abort();
    }
}

/// Gli indirizzi con cui questo computer esce in rete. Chiedere la strada non manda niente.
fn homes() -> Vec<IpAddr> {
    let way = |bind: &str, towards: &str| {
        let socket = std::net::UdpSocket::bind(bind).ok()?;
        socket.connect(towards).ok()?;
        Some(socket.local_addr().ok()?.ip()).filter(|ip| !ip.is_loopback() && !ip.is_unspecified())
    };
    let found: Vec<IpAddr> = [way("0.0.0.0:0", "192.0.2.1:9"), way("[::]:0", "[2001:4860:4860::8888]:9")].into_iter().flatten().collect();
    // Senza rete ci si può ancora parlare tra programmi dello stesso computer.
    if found.is_empty() { vec![IpAddr::from([127, 0, 0, 1])] } else { found }
}

#[derive(Debug)]
pub enum News {
    /// Un modo in cui l'altro può raggiungerci.
    Candidate(String),
    Connected,
    /// La strada si è interrotta, o è tornata.
    Cut,
    Back,
    Voice(Vec<u8>),
    Picture { screen: bool, data: Vec<u8>, turn: u8 },
    /// L'altro ha bisogno di un'immagine completa per ripartire.
    Refresh { screen: bool },
}

pub struct Link {
    rtc: Rtc,
    plugs: Vec<Plug>,
    pending: Option<SdpPendingOffer>,
    started: Instant,
    /// Quanti campioni di voce sono già partiti.
    spoken: u64,
    mine: Option<Mine>,
    theirs: Option<Theirs>,
    /// L'altro programma non conosce la cifratura in più: resta quella del collegamento, di cui si è verificata l'impronta.
    plain: bool,
    /// Le righe della descrizione che l'altro ha dichiarato: fotocamera e schermo.
    pub camera: Option<String>,
    pub screen: Option<String>,
    /// La riga su cui va il proprio schermo, che si aggiunge la prima volta che si condivide.
    shared: Option<Mid>,
    videos: Vec<Mid>,
    /// Le righe di una proposta non ancora accettata: la libreria annuncia solo quelle aggiunte dall'altro.
    promised: Vec<(MediaKind, Mid)>,
    voices: Vec<Mid>,
    asked: Option<Instant>,
    news: VecDeque<News>,
    next: Instant,
}

impl Link {
    pub fn open<T: Clone + Send + 'static>(who: T, servers: &[Server], post: &mpsc::UnboundedSender<(T, Packet)>) -> Result<Self> {
        let now = Instant::now();
        let mut ways = ExtensionMap::empty();
        for (id, way) in [(1, Extension::AudioLevel), (2, Extension::AbsoluteSendTime), (3, Extension::TransportSequenceNumber), (4, Extension::RtpMid), (13, Extension::VideoOrientation)] {
            ways.set(id, way);
        }
        let mut setup = Rtc::builder().clear_codecs().enable_opus(true, false).set_extension_map(ways);
        // Solo il profilo che hanno tutti: con gli altri Chrome sul Mac usa un codificatore che a volte si blocca.
        setup.codec_config().add_h264(108.into(), Some(109.into()), true, 0x42e01f);
        let mut rtc = setup.build(now);
        let mut plugs = Vec::new();
        for ip in homes() {
            let socket = std::net::UdpSocket::bind((ip, 0))?;
            socket.set_nonblocking(true)?;
            let socket = Arc::new(UdpSocket::from_std(socket)?);
            let home = socket.local_addr()?;
            // Questo è già scritto nella proposta; gli altri, che si scoprono dopo, si annunciano uno alla volta.
            rtc.add_local_candidate(Candidate::host(home, "udp")?);
            let (ear, who, post) = (socket.clone(), who.clone(), post.clone());
            let reader = tokio::spawn(async move {
                let mut buffer = vec![0; 2000];
                loop {
                    match ear.recv_from(&mut buffer).await {
                        Ok((size, from)) if post.send((who.clone(), Packet { home, from, data: buffer[..size].to_vec() })).is_err() => return,
                        Ok(_) => {}
                        // Su Windows un pacchetto rifiutato dall'altra parte torna come errore: non è la fine.
                        Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
                    }
                }
            })
            .abort_handle();
            let scouts = servers.iter().filter(|s| s.address.is_ipv4() == home.is_ipv4()).map(|s| Scout::new(s.clone(), now)).collect();
            plugs.push(Plug { home, socket, reader, scouts });
        }
        Ok(Self { rtc, plugs, pending: None, started: now, spoken: 0, mine: None, theirs: None, plain: false, camera: None, screen: None, shared: None, videos: Vec::new(), voices: Vec::new(), promised: Vec::new(), asked: None, news: VecDeque::new(), next: now })
    }

    /// Cambia la chiave con cui si cifra da qui in poi.
    pub fn lock(&mut self, secret: &Secret, number: u8) -> Result<()> {
        let key = |kind| anyhow::Ok(SFrameSender::new(&derive_peer_media_epoch_secret(secret, kind)?, number));
        self.mine = Some(Mine { voice: key("audio")?, camera: key("video")?, screen: key("screen")? });
        Ok(())
    }

    /// La chiave dell'altro. Quella di prima vale ancora per i pacchetti in viaggio.
    pub fn unlock(&mut self, secret: &Secret, number: u8) -> Result<()> {
        let key = |kind| derive_peer_media_epoch_secret(secret, kind);
        match &mut self.theirs {
            Some(theirs) => {
                theirs.voice.set_epoch_key(&key("audio")?, number);
                theirs.camera.set_epoch_key(&key("video")?, number);
                theirs.screen.set_epoch_key(&key("screen")?, number);
            }
            None => self.theirs = Some(Theirs { voice: SFrameReceiver::new(&key("audio")?, number), camera: SFrameReceiver::new(&key("video")?, number), screen: SFrameReceiver::new(&key("screen")?, number) }),
        }
        Ok(())
    }

    /// Lo decide l'altro programma nel messaggio cifrato, mai chi trasporta la chiamata.
    pub fn go_plain(&mut self) {
        self.plain = true;
    }

    pub fn waiting(&self) -> bool {
        self.pending.is_some()
    }

    /// Una proposta: la prima volta con voce e video, così accendere la fotocamera dopo non richiede altro.
    pub fn offer(&mut self, restart: bool, share: bool) -> Option<String> {
        let camera = self.camera_line();
        let (voices, ready, shared) = (self.voices.is_empty(), self.can_film(), self.shared);
        let mut promised = Vec::new();
        let mut change = self.rtc.sdp_api();
        if voices {
            promised.push((MediaKind::Audio, change.add_media(MediaKind::Audio, Direction::SendRecv, Some("piuma".into()), None, None)));
        }
        match camera {
            Some(mid) if !ready => change.set_direction(mid, Direction::SendRecv),
            Some(_) => {}
            None => promised.push((MediaKind::Video, change.add_media(MediaKind::Video, Direction::SendRecv, Some("piuma".into()), None, None))),
        }
        match shared {
            None if share => {
                let mid = change.add_media(MediaKind::Video, Direction::SendOnly, Some("piuma-schermo".into()), None, None);
                self.shared = Some(mid);
                promised.push((MediaKind::Video, mid));
            }
            // L'altro l'aveva spenta: si riaccende.
            Some(mid) if share => change.set_direction(mid, Direction::SendOnly),
            _ => {}
        }
        if restart {
            change.ice_restart(true);
        }
        let (offer, pending) = change.apply()?;
        (self.pending, self.promised) = (Some(pending), promised);
        self.next = Instant::now();
        Some(offer.to_sdp_string())
    }

    /// Accetta una proposta; quella propria rimasta in sospeso decade.
    pub fn answer(&mut self, sdp: &str) -> Result<String> {
        self.give_up();
        self.next = Instant::now();
        let answer = self.rtc.sdp_api().accept_offer(SdpOffer::from_sdp_string(sdp)?)?;
        let answer = answer.to_sdp_string();
        // Così si sa già su quale riga va la fotocamera.
        self.drive()?;
        Ok(answer)
    }

    /// Nessuno ha risposto alla proposta: si resta com'era.
    pub fn give_up(&mut self) {
        self.pending = None;
        // Una riga mai accettata non esiste.
        self.shared = self.shared.filter(|mid| !self.promised.iter().any(|p| p.1 == *mid));
        self.promised.clear();
    }

    pub fn accept(&mut self, sdp: &str) -> Result<()> {
        let pending = self.pending.take().context("nessuna proposta in sospeso")?;
        self.next = Instant::now();
        self.rtc.sdp_api().accept_answer(pending, SdpAnswer::from_sdp_string(sdp)?)?;
        for (kind, mid) in std::mem::take(&mut self.promised) {
            self.added(kind, mid);
        }
        Ok(())
    }

    pub fn candidate(&mut self, line: &str) {
        // I nomi ".local" e il TCP non servono: da qui si parte comunque verso l'altro.
        let Ok(candidate) = Candidate::from_sdp_string(line.trim().trim_start_matches("a=")) else { return };
        let now = Instant::now();
        for scout in self.plugs.iter_mut().flat_map(|p| &mut p.scouts) {
            scout.allow(candidate.addr().ip(), now);
        }
        self.rtc.add_remote_candidate(candidate);
        self.next = now;
    }

    /// La riga su cui va la propria fotocamera.
    fn camera_line(&self) -> Option<Mid> {
        let named = |name: &Option<String>| self.videos.iter().copied().find(|mid| name.as_deref() == Some(&mid.to_string()));
        let screen = named(&self.screen);
        let free = |mid: &Mid| Some(*mid) != screen && Some(*mid) != self.shared;
        named(&self.camera).filter(free).or_else(|| self.videos.iter().copied().find(free))
    }

    pub fn camera_name(&self) -> Option<String> {
        self.camera_line().or(self.promised.iter().find(|p| p.0 == MediaKind::Video && Some(p.1) != self.shared).map(|p| p.1)).map(|mid| mid.to_string())
    }

    /// C'è già una riga su cui mandare la fotocamera, senza doversi riaccordare.
    pub fn can_film(&self) -> bool {
        self.camera_line().and_then(|mid| self.rtc.media(mid)).is_some_and(|m| m.direction().is_sending())
    }

    pub fn screen_name(&self) -> Option<String> {
        self.shared.map(|mid| mid.to_string())
    }

    pub fn can_share(&self) -> bool {
        self.shared.and_then(|mid| self.rtc.media(mid)).is_some_and(|m| m.direction().is_sending())
    }

    /// Un pacchetto di voce, e quanti campioni a 48 kHz dura.
    pub fn speak(&mut self, packet: &[u8], lasts: u64) -> Result<()> {
        // Il tempo passa anche per chi non è ancora collegato.
        self.spoken += lasts;
        let Some(mid) = self.voices.first().copied().filter(|_| self.rtc.is_connected()) else { return Ok(()) };
        let data = if self.plain { packet.to_vec() } else { self.mine.as_mut().context("chiave mancante")?.voice.encrypt_frame(packet)? };
        let Some(writer) = self.rtc.writer(mid) else { return Ok(()) };
        let Some(pt) = writer.payload_params().find(|p| p.spec().codec == Codec::Opus).map(|p| p.pt()) else { return Ok(()) };
        writer.write(pt, Instant::now(), MediaTime::new(self.spoken, Frequency::FORTY_EIGHT_KHZ), data)?;
        self.next = Instant::now();
        Ok(())
    }

    /// Un fotogramma della fotocamera, o dello schermo: ognuno ha la sua riga e la sua chiave.
    pub fn film(&mut self, frame: &[u8], screen: bool) -> Result<()> {
        let (line, ready) = if screen { (self.shared, self.can_share()) } else { (self.camera_line(), self.can_film()) };
        let Some(mid) = line.filter(|_| ready && self.rtc.is_connected()) else { return Ok(()) };
        let Some(writer) = self.rtc.writer(mid) else { return Ok(()) };
        let Some(pt) = h264(writer.payload_params().map(|p| (p.pt(), p.spec()))) else { return Ok(()) };
        let data = if self.plain {
            frame.to_vec()
        } else {
            let mine = self.mine.as_mut().context("chiave mancante")?;
            hide_picture(if screen { &mut mine.screen } else { &mut mine.camera }, frame)?
        };
        let at = MediaTime::new(self.started.elapsed().as_micros() as u64 * 9 / 100, Frequency::NINETY_KHZ);
        writer.write(pt, Instant::now(), at, data)?;
        self.next = Instant::now();
        Ok(())
    }

    /// Chiede un'immagine completa, ma non a ogni fotogramma perso.
    pub fn ask_refresh(&mut self) {
        if self.asked.is_some_and(|at| at.elapsed() < Duration::from_secs(1)) {
            return;
        }
        self.asked = Some(Instant::now());
        for mid in self.videos.clone() {
            if let Some(mut writer) = self.rtc.writer(mid) {
                let _ = writer.request_keyframe(None, KeyframeRequestKind::Pli);
            }
        }
        self.next = Instant::now();
    }

    pub fn receive(&mut self, packet: &Packet) -> Result<()> {
        let now = Instant::now();
        self.next = now;
        let Some(plug) = self.plugs.iter_mut().find(|p| p.home == packet.home) else { return Ok(()) };
        for scout in &mut plug.scouts {
            let Some(found) = scout.read(packet.from, &packet.data, now) else { continue };
            for found in found {
                let new = match found {
                    Found::Outside(address) => Candidate::server_reflexive(address, plug.home, "udp"),
                    Found::Bridge(address) => Candidate::relayed(address, plug.home, "udp"),
                    Found::Data { from, bridge, data } => {
                        if let Ok(inside) = Receive::new(Protocol::Udp, from, bridge, &data) {
                            self.rtc.handle_input(Input::Receive(now, inside))?;
                        }
                        continue;
                    }
                };
                // Lo stesso indirizzo di casa non è una strada in più.
                if let Some(known) = new.ok().filter(|c| c.addr() != plug.home).and_then(|c| self.rtc.add_local_candidate(c)) {
                    self.news.push_back(News::Candidate(known.to_sdp_string()));
                }
            }
            return Ok(());
        }
        // Un pacchetto che non si capisce non è di questa chiamata.
        if let Ok(inside) = Receive::new(Protocol::Udp, packet.from, packet.home, &packet.data) {
            self.rtc.handle_input(Input::Receive(now, inside))?;
        }
        Ok(())
    }

    /// Spedisce ciò che è pronto e dice quando tornare.
    pub fn drive(&mut self) -> Result<Instant> {
        let now = Instant::now();
        if self.next > now {
            return Ok(self.next);
        }
        self.rtc.handle_input(Input::Timeout(now))?;
        let mut next = loop {
            match self.rtc.poll_output()? {
                Output::Timeout(at) => break at,
                Output::Transmit(out) => self.send(out.source, out.destination, &out.contents),
                Output::Event(event) => self.heard(event),
            }
        };
        for plug in &mut self.plugs {
            for scout in &mut plug.scouts {
                let (ready, due) = scout.due(now);
                for packet in ready {
                    let _ = plug.socket.try_send_to(&packet, scout.address());
                }
                next = due.map_or(next, |due| due.min(next));
            }
        }
        // Mai fermi del tutto, e mai in un giro continuo.
        self.next = next.clamp(now + Duration::from_millis(1), now + Duration::from_secs(1));
        Ok(self.next)
    }

    fn send(&self, source: SocketAddr, to: SocketAddr, data: &[u8]) {
        for plug in &self.plugs {
            if plug.home == source {
                let _ = plug.socket.try_send_to(data, to);
                return;
            }
            if let Some(scout) = plug.scouts.iter().find(|s| s.bridge() == Some(source)) {
                let _ = plug.socket.try_send_to(&scout.carry(to, data), scout.address());
                return;
            }
        }
    }

    fn added(&mut self, kind: MediaKind, mid: Mid) {
        let lines = if kind == MediaKind::Audio { &mut self.voices } else { &mut self.videos };
        if !lines.contains(&mid) {
            lines.push(mid);
        }
    }

    fn heard(&mut self, event: Event) {
        match event {
            Event::Connected => self.news.push_back(News::Connected),
            Event::IceConnectionStateChange(IceConnectionState::Disconnected) => self.news.push_back(News::Cut),
            Event::IceConnectionStateChange(IceConnectionState::Connected | IceConnectionState::Completed) => self.news.push_back(News::Back),
            Event::MediaAdded(new) => self.added(new.kind, new.mid),
            Event::KeyframeRequest(request) => self.news.push_back(News::Refresh { screen: Some(request.mid) == self.shared }),
            Event::MediaData(got) if self.voices.contains(&got.mid) => {
                let opened = if self.plain { Some(got.data.to_vec()) } else { self.theirs.as_mut().and_then(|t| t.voice.decrypt_frame(&got.data).ok()) };
                self.news.extend(opened.map(News::Voice));
            }
            Event::MediaData(got) => {
                let screen = self.screen.as_deref() == Some(&got.mid.to_string());
                let opened = if self.plain {
                    Some(got.data.to_vec())
                } else {
                    self.theirs.as_mut().and_then(|t| show_picture(if screen { &mut t.screen } else { &mut t.camera }, &got.data).ok())
                };
                if opened.is_none() || !got.contiguous {
                    self.ask_refresh();
                }
                let turn = got.ext_vals.video_orientation.map_or(0, |o| o as u8);
                self.news.extend(opened.map(|data| News::Picture { screen, data, turn }));
            }
            _ => {}
        }
    }

    pub fn take_news(&mut self) -> VecDeque<News> {
        std::mem::take(&mut self.news)
    }
}

/// Il formato più vicino a quello che esce dalla fotocamera di Piuma.
fn h264(formats: impl Iterator<Item = (Pt, str0m::format::CodecSpec)>) -> Option<Pt> {
    formats
        .filter(|(_, spec)| spec.codec == Codec::H264 && spec.format.packetization_mode == Some(1))
        .max_by_key(|(_, spec)| spec.format.profile_level_id.map(|id| id >> 8) == Some(0x42e0))
        .map(|(pt, _)| pt)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn le_descrizioni_si_comprimono_e_tornano() {
        let sdp = "v=0\r\na=fingerprint:SHA-256 ab:cd\r\nm=audio 9\r\na=fingerprint:sha-256 AB:CD\r\na=fingerprint:sha-1 01:02\r\n".repeat(20);
        let small = pack_sdp(&sdp);
        assert!(small.starts_with("z1:") && small.len() < sdp.len() / 4);
        assert_eq!(open_sdp(&small).unwrap(), sdp);
        assert_eq!(open_sdp("v=0").unwrap(), "v=0");
        assert!(open_sdp(&pack_sdp(&"a".repeat(300 * 1024))).is_err(), "una bomba compressa non si apre");
        assert_eq!(fingerprints(&sdp), "sha-1 01:02|sha-256 AB:CD");
    }

    #[test]
    fn nei_dati_non_compaiono_codici_di_inizio() {
        for data in [&[0, 0, 0, 0, 0, 1][..], &[0, 0, 1, 0, 0], &[0, 0, 3, 0, 0, 3], &[5, 0, 0, 2, 9], &[0, 0], &[7]] {
            let safe = guard(data);
            assert!(!safe.windows(3).any(|w| w[..2] == [0, 0] && w[2] < 3) && !safe.ends_with(&[0, 0]), "{data:?} {safe:?}");
            assert_eq!(unguard(&safe), data, "{data:?}");
        }
    }

    /// Le parti che descrivono il video restano leggibili, le immagini no; e l'altro rivede esattamente lo stesso fotogramma.
    #[test]
    fn le_immagini_si_cifrano_una_per_una() {
        let secret = [7; 32];
        let (mut from, mut to) = (SFrameSender::new(&secret, 3), SFrameReceiver::new(&secret, 3));
        let frame = [&[0, 0, 0, 1, 0x67, 66, 1, 2][..], &[0, 0, 1, 0x68, 9], &[0, 0, 0, 1, 0x65, 1, 2, 3, 0, 0, 0, 0, 1, 0x41, 8, 8]].concat();
        let hidden = hide_picture(&mut from, &frame).unwrap();
        let seen = parts(&hidden);
        assert_eq!((seen.len(), seen[0], seen[1]), (4, &[0x67, 66, 1, 2][..], &[0x68, 9][..]));
        assert!(seen[2][..2] == [0x65, MARK] && seen[3][..2] == [0x41, MARK]);
        let shown = show_picture(&mut to, &hidden).unwrap();
        assert_eq!(parts(&shown), parts(&frame));
        assert!(show_picture(&mut SFrameReceiver::new(&[8; 32], 3), &hidden).is_err());
        assert!(hide_picture(&mut from, &[1, 2, 3]).is_err());
    }
}
