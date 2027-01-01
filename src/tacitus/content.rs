//! Che cosa c'è dentro un messaggio di Tacitus, dopo averlo decifrato.

use serde_json::{Value, json};
use tacitus_protocol::DecryptedMessage;

use super::portraits::Portrait;
use super::{encode, text, texts};
use crate::store::{Kind, Msg, PollOption};

/// Caratteri in un messaggio.
pub const LONGEST: usize = 4000;
const EXCERPT: usize = 120;

pub enum Body {
    Text(String),
    /// Tutto ciò che non è solo testo, in JSON.
    Content(String),
}

pub enum Item {
    /// Più di uno quando arrivano varie foto insieme.
    Messages(Vec<Msg>),
    Edit { target: String, text: String },
    React { target: String, emoji: String },
    Vote { target: String, picks: Vec<usize> },
    /// Senza un'ora, il messaggio non è più fissato.
    Pin { target: String, at: Option<u64> },
    /// La firma, e quale nostra foto del profilo conosce: niente se non sa che cosa siano, vuoto se non ne ha.
    Receipt(String, Option<String>),
    Portrait(Portrait),
    /// La risposta a una foto o a un file mandato da qui.
    Answer { target: String, accepted: bool },
    /// Qualcosa che Piuma non mostra.
    Other,
}

pub fn read(plain: &DecryptedMessage) -> Item {
    match &plain.content {
        Some(content) => understand(content),
        None => Item::Messages(vec![Msg { text: plain.text.clone(), ..Default::default() }]),
    }
}

pub fn understand(content: &str) -> Item {
    let Ok(value) = serde_json::from_str::<Value>(content) else { return Item::Other };
    let target = text(&value["targetMessageId"]);
    let one = |msg: Msg| Item::Messages(vec![Msg { raw: content.as_bytes().to_vec(), ..msg }]);
    match value["type"].as_str().unwrap_or_default() {
        "chat.reply" => {
            let to = &value["replyTo"];
            Item::Messages(vec![Msg {
                text: text(&value["text"]),
                quote_id: text(&to["messageId"]),
                quote_sender: text(&to["senderId"]),
                quote_text: text(&to["excerpt"]),
                ..Default::default()
            }])
        }
        "chat.mention" => Item::Messages(vec![Msg { text: text(&value["text"]), ..Default::default() }]),
        "chat.contact" => one(Msg { kind: Kind::Contact, text: format!("{}\n{}", text(&value["nickname"]), text(&value["tacitusId"])), ..Default::default() }),
        "chat.voice" => {
            let seconds = value["durationMs"].as_u64().unwrap_or(0).div_ceil(1000);
            one(Msg { kind: Kind::Voice, text: format!("{}:{:02}", seconds / 60, seconds % 60), ..Default::default() })
        }
        "chat.attachment" => attachment(&value, content),
        "group.poll" => one(Msg {
            kind: Kind::Poll,
            text: text(&value["question"]),
            poll: texts(&value["options"]).into_iter().map(|name| PollOption { name, ..Default::default() }).collect(),
            ..Default::default()
        }),
        "chat.edit" => Item::Edit { target, text: text(&value["text"]) },
        "chat.reaction" => Item::React { target, emoji: text(&value["emoji"]) },
        "chat.pin" => match (value["pinned"].as_bool(), value["pinnedAt"].as_u64()) {
            (Some(on), Some(at)) => Item::Pin { target, at: on.then_some(at) },
            _ => Item::Other,
        },
        "group.vote" => {
            let more = value["additionalOptions"].as_array().into_iter().flatten();
            let picks = std::iter::once(&value["option"]).chain(more).filter_map(|n| n.as_u64().map(|n| n as usize)).collect();
            Item::Vote { target, picks }
        }
        "group.vote.clear" => Item::Vote { target, picks: Vec::new() },
        "reconnect.receipt" => Item::Receipt(text(&value["signature"]), value.get("profilePhoto").map(text)),
        "profile.photo" => Portrait::read(&value["foto"]).map_or(Item::Other, Item::Portrait),
        "file.answer" | "album.answer" => Item::Answer { target: text(&value["id"]), accepted: value["accepted"] == true },
        _ => Item::Other,
    }
}

/// Un file, oppure un gruppo di foto: qui ogni foto è un messaggio, e il testo sta sotto la prima.
fn attachment(value: &Value, content: &str) -> Item {
    let caption = text(&value["caption"]);
    let raw = content.as_bytes().to_vec();
    let id = value["id"].as_str().filter(|id| is_uuid(id)).unwrap_or_default().to_string();
    if let Some(sizes) = value["sizes"].as_array() {
        let photo = |n: usize| {
            let mut value = value.clone();
            value["index"] = json!(n);
            Msg { id: id.clone(), kind: Kind::Image, text: if n == 0 { caption.clone() } else { String::new() }, raw: value.to_string().into_bytes(), ..Default::default() }
        };
        return Item::Messages((0..sizes.len().min(10)).map(photo).collect());
    }
    let file = &value["file"];
    let mime = file["mimeType"].as_str().unwrap_or_default();
    let kind = match file["kind"].as_str() {
        Some("sticker") => Kind::Sticker,
        Some("gif") => Kind::Gif,
        Some("video") => Kind::Video,
        Some("document") => Kind::Document,
        _ if mime == "image/gif" => Kind::Gif,
        _ if mime.starts_with("video/") => Kind::Video,
        _ if mime.starts_with("audio/") => Kind::Audio,
        _ => Kind::Document,
    };
    let text = if kind == Kind::Document && caption.is_empty() { text(&file["name"]) } else { caption };
    Item::Messages(vec![Msg { id, kind, text, raw, ..Default::default() }])
}

pub fn reply(words: &str, original: &Msg, sender: &str) -> Value {
    let excerpt: String = original.summary().chars().take(EXCERPT).collect();
    json!({"type": "chat.reply", "text": words, "replyTo": {"messageId": first_of_album(&original.id), "senderId": sender, "excerpt": excerpt}})
}

pub fn vote(target: &str, picks: &[usize]) -> Value {
    match picks {
        [] => json!({"type": "group.vote.clear", "targetMessageId": target}),
        [one] => json!({"type": "group.vote", "targetMessageId": target, "option": one}),
        [one, more @ ..] => json!({"type": "group.vote", "targetMessageId": target, "option": one, "additionalOptions": more}),
    }
}

/// I due modi in cui è scritto un numero: quello dei messaggi e, per foto e file, un UUID.
const PLAIN: usize = 22;
const UUID: usize = 36;

pub fn is_uuid(id: &str) -> bool {
    id.len() == UUID && id.bytes().enumerate().all(|(n, b)| if matches!(n, 8 | 13 | 18 | 23) { b == b'-' } else { b.is_ascii_hexdigit() })
}

/// Per gli altri un gruppo di foto è un messaggio solo.
pub fn first_of_album(id: &str) -> &str {
    if let Some(first) = id.get(..UUID).filter(|first| is_uuid(first)) {
        return first;
    }
    // Il numero può contenere trattini: conta la lunghezza.
    if id.len() > PLAIN { id.get(..PLAIN).unwrap_or(id) } else { id }
}

/// Vero se il contenuto è di quel tipo.
pub fn is(content: &str, kind: &str) -> bool {
    serde_json::from_str::<Value>(content).is_ok_and(|c| c["type"] == kind)
}

/// La busta vuole un numero scritto alla maniera dei messaggi: da un UUID si ricava sempre lo stesso.
pub fn envelope(id: &str) -> String {
    if !is_uuid(id) {
        return id.into();
    }
    let digits = id.replace('-', "");
    let bytes: Vec<u8> = (0..digits.len()).step_by(2).filter_map(|n| u8::from_str_radix(&digits[n..n + 2], 16).ok()).collect();
    encode(&bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn i_numeri_di_foto_e_messaggi() {
        let photo = "3f2b8c1e-94d7-4a60-8e15-7bd0c6a9f214";
        let plain = "Pyy-HpTXSmCOFXvQxqnyFA";
        assert!(is_uuid(photo) && !is_uuid(plain));
        assert_eq!(first_of_album(&format!("{photo}-3")), photo);
        assert_eq!(first_of_album(photo), photo);
        assert_eq!(first_of_album(&format!("{plain}-3")), plain);
        assert_eq!(first_of_album(plain), plain);
        assert_eq!(envelope(plain), plain);
        assert_eq!(envelope(photo), "PyuMHpTXSmCOFXvQxqnyFA");
    }
}
