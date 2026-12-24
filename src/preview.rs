//! Anteprime dei link, chieste al sito. Per quelli ricevuti si può limitarle a YouTube e Vimeo: chi manda un link
//! a un sito suo potrebbe sapere da dove e quando lo si legge. I link personali non si aprono mai da soli.

use std::collections::HashMap;
use std::io::Cursor;
use std::net::{IpAddr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use anyhow::{Result, bail};
use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::whatsapp::LinkCard;

const PAGE: u64 = 768 * 1024;
const PICTURE: u64 = 5 * 1024 * 1024;
/// Richieste insieme: scorrendo una chat piena di link non devono partire tutte.
const TOGETHER: usize = 4;

type Answer = (String, Option<LinkCard>);

pub struct Previews {
    /// `None` mentre si aspetta; dentro, `None` se il sito non ne ha una.
    known: HashMap<String, Option<Option<Rc<LinkCard>>>>,
    channel: (Sender<Answer>, Receiver<Answer>),
}

impl Default for Previews {
    fn default() -> Self {
        Self { known: HashMap::new(), channel: channel() }
    }
}

impl Previews {
    /// La prima volta parte la richiesta; `folder` conserva le risposte.
    pub fn get(&mut self, url: &str, folder: &Path, done: impl FnOnce() + Send + 'static) -> Option<Rc<LinkCard>> {
        while let Ok((url, card)) = self.channel.1.try_recv() {
            self.known.insert(url, Some(card.map(Rc::new)));
        }
        if let Some(state) = self.known.get(url) {
            return state.clone().flatten();
        }
        if self.known.values().filter(|state| state.is_none()).count() >= TOGETHER {
            return None;
        }
        if self.known.len() > 300 {
            self.known.clear();
        }
        self.known.insert(url.into(), None);
        let (sender, url, folder) = (self.channel.0.clone(), url.to_string(), folder.to_path_buf());
        std::thread::spawn(move || {
            let card = kept(&url, &folder).or_else(|| match ask(&url) {
                Ok(card) => {
                    keep(&url, &folder, &card);
                    Some(card)
                }
                Err(_) => None,
            });
            let _ = sender.send((url, card));
            done();
        });
        None
    }
}

fn file(url: &str, folder: &Path) -> PathBuf {
    let name: String = Sha256::digest(url.as_bytes()).iter().take(16).map(|b| format!("{b:02x}")).collect();
    folder.join(format!("{name}.json"))
}

fn kept(url: &str, folder: &Path) -> Option<LinkCard> {
    let value: Value = serde_json::from_slice(&std::fs::read(file(url, folder)).ok()?).ok()?;
    let text = |key: &str| value[key].as_str().unwrap_or_default().to_string();
    let image = BASE64_STANDARD.decode(text("image")).ok().filter(|b| !b.is_empty()).map(Arc::new);
    Some(LinkCard { title: text("title"), about: text("about"), image, ..Default::default() })
}

fn keep(url: &str, folder: &Path, card: &LinkCard) {
    let image = card.image.as_ref().map(|b| BASE64_STANDARD.encode(b.as_slice())).unwrap_or_default();
    let _ = std::fs::create_dir_all(folder);
    let _ = std::fs::write(file(url, folder), json!({ "title": card.title, "about": card.about, "image": image }).to_string());
}

/// Il sito vero di un indirizzo, senza "www." e senza chi prova a nasconderlo con una chiocciola.
pub fn host(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let host = rest.split(['/', '?', '#', '\\']).next().unwrap_or_default().rsplit('@').next().unwrap_or_default();
    host.split(':').next().unwrap_or_default().trim_start_matches("www.").to_lowercase()
}

pub fn is_video_site(url: &str) -> bool {
    ["youtube.com", "m.youtube.com", "music.youtube.com", "youtu.be", "vimeo.com"].contains(&host(url).as_str())
}

/// Solo siti pubblici: niente indirizzi numerici né computer della rete di casa.
fn is_public(url: &str) -> bool {
    let host = host(url);
    let last = host.rsplit('.').next().unwrap_or_default();
    host.contains('.') && !host.contains('[') && last.chars().all(|c| c.is_alphanumeric() || c == '-') && !last.chars().all(|c| c.is_ascii_digit())
        && !["local", "localhost", "internal", "lan", "home"].contains(&last)
}

/// Un link che riguarda solo chi lo riceve, come "conferma l'indirizzo" o un invito: aprirlo potrebbe usarlo.
pub fn is_personal(url: &str) -> bool {
    const WORDS: [&str; 26] = [
        "token", "confirm", "conferma", "verify", "verif", "reset", "password", "unsubscribe", "disiscri", "invite", "invito", "login", "signin", "auth",
        "oauth", "magic", "otp", "code", "key", "secret", "session", "activate", "attiva", "sign", "signature", "pay",
    ];
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let Some(at) = rest.find(['/', '?', '#']) else { return false };
    rest[at..].split(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_').any(|part| {
        let word = part.to_ascii_lowercase();
        // Una sigla lunga e senza senso è quasi sempre una chiave; un titolo ha i trattini.
        let longest = part.split(['-', '_']).max_by_key(|p| p.len()).unwrap_or_default();
        let mixed = longest.bytes().any(|b| b.is_ascii_digit()) && longest.bytes().any(|b| b.is_ascii_alphabetic());
        (longest.len() >= 20 && mixed) || word.split(['-', '_']).any(|w| WORDS.contains(&w))
    })
}

/// Falso per la rete di casa, questo computer e gli indirizzi riservati.
fn is_outside(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [a, b, c, _] = ip.octets();
            !(ip.is_private()
                || ip.is_loopback()
                || ip.is_link_local()
                || ip.is_broadcast()
                || ip.is_documentation()
                || ip.is_multicast()
                || a == 0
                || a >= 240
                || (a == 100 && (64..128).contains(&b))
                || (a == 198 && (18..20).contains(&b))
                || (a, b, c) == (192, 0, 0))
        }
        IpAddr::V6(ip) => {
            let first = ip.segments()[0];
            // Gli indirizzi pubblici stanno tutti in 2000::/3; alcuni ne nascondono uno IPv4 dentro.
            let hidden = first == 0x2002 || ip.segments()[..2] == [0x2001, 0];
            ip != Ipv6Addr::UNSPECIFIED && first & 0xE000 == 0x2000 && !hidden && ip.segments()[..2] != [0x2001, 0x0db8]
        }
    }
}

/// Un nome pubblico può puntare al router di casa, e un sito può rimandare lì: si guarda l'indirizzo vero, a ogni passaggio.
#[derive(Debug, Default)]
struct Outside(ureq::unversioned::resolver::DefaultResolver);

impl ureq::unversioned::resolver::Resolver for Outside {
    fn resolve(
        &self,
        uri: &ureq::http::Uri,
        config: &ureq::config::Config,
        timeout: ureq::unversioned::transport::NextTimeout,
    ) -> Result<ureq::unversioned::resolver::ResolvedSocketAddrs, ureq::Error> {
        let found = self.0.resolve(uri, config, timeout)?;
        if found.iter().any(|a| !is_outside(a.ip())) { Err(ureq::Error::HostNotFound) } else { Ok(found) }
    }
}

fn get(url: &str, limit: u64) -> Result<Vec<u8>> {
    if !url.starts_with("https://") || !is_public(url) {
        bail!(t!("indirizzo non adatto", "unsuitable address"));
    }
    // Con un proxy il nome lo risolverebbe lui, e il controllo qui sopra non varrebbe.
    let config = ureq::Agent::config_builder().https_only(true).proxy(None).timeout_global(Some(Duration::from_secs(8))).build();
    let agent = ureq::Agent::with_parts(config, ureq::unversioned::transport::DefaultConnector::default(), Outside::default());
    let mut answer = agent
        .get(url)
        .header("User-Agent", "Mozilla/5.0 (compatible; LinkPreview/1.0)")
        .header("Accept-Language", "it,en;q=0.7")
        .call()?;
    // Di una pagina lunga basta l'inizio: titolo e immagine stanno in testa.
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(&mut std::io::Read::take(answer.body_mut().as_reader(), limit), &mut bytes)?;
    Ok(bytes)
}

fn ask(url: &str) -> Result<LinkCard> {
    let film = is_video_site(url);
    let (title, about, picture) = if film {
        let service = if host(url) == "vimeo.com" { "https://vimeo.com/api/oembed.json?url=" } else { "https://www.youtube.com/oembed?format=json&url=" };
        let answer: Value = serde_json::from_slice(&get(&format!("{service}{}", escape(url)), PAGE)?)?;
        let text = |key: &str| answer[key].as_str().unwrap_or_default().to_string();
        (text("title"), text("author_name"), text("thumbnail_url"))
    } else {
        let page = get(url, PAGE)?;
        read_page(&String::from_utf8_lossy(&page))
    };
    if title.is_empty() {
        bail!(t!("nessun titolo", "no title"));
    }
    let short = |t: String| t.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(200).collect();
    let image = if picture.is_empty() { None } else { get(&picture, PICTURE).and_then(|b| shrink(&b, film)).ok().map(Arc::new) };
    Ok(LinkCard { title: short(title), about: short(about), image, ..Default::default() })
}

fn escape(url: &str) -> String {
    url.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

/// Una miniatura leggera, che può anche viaggiare dentro il messaggio.
fn shrink(bytes: &[u8], film: bool) -> Result<Vec<u8>> {
    let mut reader = image::ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    let mut image = reader.decode()?;
    // YouTube aggiunge due strisce nere sopra e sotto.
    let wide = image.width() * 9 / 16;
    if film && image.height() > wide {
        image = image.crop_imm(0, (image.height() - wide) / 2, image.width(), wide);
    }
    let mut out = Cursor::new(Vec::new());
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 78).encode_image(&image.thumbnail(480, 480).to_rgb8())?;
    Ok(out.into_inner())
}

/// Titolo, descrizione e immagine dichiarati dalla pagina.
fn read_page(page: &str) -> (String, String, String) {
    let mut found: HashMap<String, String> = HashMap::new();
    let lower = page.to_ascii_lowercase();
    for (at, _) in lower.match_indices("<meta") {
        let Some(end) = lower[at..].find('>') else { break };
        let tag = &page[at..at + end];
        if let (Some(key), Some(value)) = (attribute(tag, "property").or_else(|| attribute(tag, "name")), attribute(tag, "content")) {
            found.entry(key.to_lowercase()).or_insert(value);
        }
    }
    let mut first = |keys: &[&str]| keys.iter().find_map(|k| found.remove(*k).filter(|v| !v.trim().is_empty())).unwrap_or_default();
    let mut title = first(&["og:title", "twitter:title"]);
    if title.is_empty()
        && let Some(start) = lower.find("<title").and_then(|at| lower[at..].find('>').map(|end| at + end + 1))
        && let Some(end) = lower[start..].find("</title")
    {
        title = plain(&page[start..start + end]);
    }
    (title, first(&["og:description", "twitter:description", "description"]), first(&["og:image:secure_url", "og:image", "twitter:image"]))
}

fn attribute(tag: &str, name: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    let (at, _) = lower.match_indices(name).find(|(at, _)| {
        lower[..*at].ends_with(|c: char| c.is_whitespace()) && lower[at + name.len()..].trim_start().starts_with('=')
    })?;
    let value = tag[at + name.len()..].trim_start().strip_prefix('=')?.trim_start();
    let quote = value.chars().next().filter(|c| matches!(c, '"' | '\''))?;
    Some(plain(value[1..].split(quote).next()?))
}

/// Toglie le sigle dell'HTML, come &amp; e &#39;.
fn plain(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let end = rest.char_indices().take(10).find(|(_, c)| *c == ';').map(|(i, _)| i);
        let sign = end.and_then(|end| match &rest[1..end] {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some(' '),
            code => {
                let code = code.strip_prefix('#')?;
                let number = code.strip_prefix(['x', 'X']).map_or_else(|| code.parse().ok(), |hex| u32::from_str_radix(hex, 16).ok());
                number.and_then(char::from_u32).filter(|c| !c.is_control())
            }
        });
        match (sign, end) {
            (Some(sign), Some(end)) => {
                out.push(sign);
                rest = &rest[end + 1..];
            }
            _ => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out.trim().into()
}

/// Aggiunge titolo e miniatura a un messaggio che contiene un link.
pub fn attach(url: &str, card: &LinkCard, text: String) -> whatsapp_rust::waproto::whatsapp::Message {
    crate::whatsapp::link_message(text, url, &card.title, &card.about, card.image.as_ref().map(|b| b.to_vec()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legge_titolo_e_immagine_di_una_pagina() {
        let page = r#"<html><head><title>No</title><meta charset="utf-8"><META content='L&#39;orto &amp; la "casa"' property="og:title">
            <meta name="description" content="Che cosa piantare"><meta property="og:image" content="https://esempio.it/a.jpg"></head>"#;
        assert_eq!(read_page(page), ("L'orto & la \"casa\"".into(), "Che cosa piantare".into(), "https://esempio.it/a.jpg".into()));
        assert_eq!(read_page("<title>Solo & questo</title>").0, "Solo & questo");
        assert_eq!(read_page("<meta property=og:title è<title").0, "");
    }

    #[test]
    fn non_si_chiede_nulla_alla_rete_di_casa() {
        for url in ["https://192.168.1.1/a", "https://router.local", "https://localhost:80", "https://[::1]/", "https://a.it@127.0.0.1/"] {
            assert!(!is_public(url), "{url}");
        }
        assert!(is_public("https://www.esempio.it/x"));
        assert!(is_video_site("https://youtu.be/abc") && !is_video_site("https://youtube.com.falso.it/x") && !is_video_site("https://youtube.com@falso.it"));
    }

    #[test]
    fn nemmeno_se_il_nome_e_pubblico() {
        for ip in ["127.0.0.1", "10.0.0.1", "192.168.1.1", "172.16.3.4", "169.254.169.254", "100.64.0.1", "0.0.0.0", "::1", "fe80::1", "fd00::1", "::ffff:192.168.1.1", "2002:c0a8:0101::1"] {
            assert!(!is_outside(ip.parse().unwrap()), "{ip}");
        }
        for ip in ["1.1.1.1", "93.184.216.34", "2606:4700:4700::1111", "2a00:1450:4002:402::200e"] {
            assert!(is_outside(ip.parse().unwrap()), "{ip}");
        }
    }

    #[test]
    fn i_link_personali_non_si_aprono_da_soli() {
        for url in [
            "https://a.it/verify?x=1",
            "https://a.it/reset-password/abc",
            "https://a.it/p?token=abc",
            "https://a.it/unsubscribe",
            "https://a.it/s/8f3k2j5h6g7d8s9a0q1w2e3r",
            "https://meet.a.it/invite/xyz",
        ] {
            assert!(is_personal(url), "{url}");
        }
        for url in [
            "https://www.repubblica.it",
            "https://www.ilpost.it/2026/12/24/una-notizia-molto-lunga-di-natale-2026/",
            "https://it.wikipedia.org/wiki/Natale",
            "https://github.com/FlamelP/piuma",
            "https://www.amazon.it/dp/B0C1234567",
            "https://login.it/notizie",
        ] {
            assert!(!is_personal(url), "{url}");
        }
    }

    #[test]
    fn l_anteprima_viaggia_con_il_messaggio() {
        use whatsapp_rust::prelude::*;
        let card = LinkCard { title: "Titolo".into(), about: "Chi".into(), image: Some(Arc::new(vec![1, 2, 3])), ..Default::default() };
        let raw = attach("https://youtu.be/abc", &card, "Guarda https://youtu.be/abc".into()).encode_to_vec();
        let back = crate::whatsapp::link_card(&raw).unwrap();
        assert_eq!((back.title.as_str(), back.about.as_str(), back.small), ("Titolo", "Chi", true));
        assert_eq!(crate::whatsapp::thumbnail(&raw), Some(vec![1, 2, 3]));
    }

    /// Chiede davvero a YouTube: si lancia a mano.
    #[test]
    #[ignore]
    fn anteprima_vera() {
        for url in ["https://youtu.be/dQw4w9WgXcQ", "https://www.rust-lang.org/", "https://it.wikipedia.org/wiki/Natale", "https://github.com/FlamelP/piuma", "https://www.ilpost.it/"] {
            let card = ask(url).unwrap();
            println!("{} | {} | {:?}", card.title, card.about, card.image.map(|b| b.len()));
        }
        // Un nome pubblico che punta a questo computer.
        assert!(get("https://localtest.me/", PAGE).is_err());
    }
}
