//! Che cosa c'è dentro un messaggio di Tacitus, dopo averlo decifrato.

use serde_json::{Value, json};
use tacitus_protocol::DecryptedMessage;

use super::{text, texts};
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
    Receipt(String),
    /// Qualcosa che Piuma non mostra.
    Other,
}

pub fn read(plain: &DecryptedMessage) -> Item {
    let Some(content) = &plain.content else {
        return Item::Messages(vec![Msg { text: plain.text.clone(), ..Default::default() }]);
    };
    let Ok(value) = serde_json::from_str::<Value>(content) else { return Item::Other };
    let target = text(&value["targetMessageId"]);
    let one = |msg: Msg| Item::Messages(vec![Msg { raw: content.clone().into_bytes(), ..msg }]);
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
        "group.vote" => {
            let more = value["additionalOptions"].as_array().into_iter().flatten();
            let picks = std::iter::once(&value["option"]).chain(more).filter_map(|n| n.as_u64().map(|n| n as usize)).collect();
            Item::Vote { target, picks }
        }
        "group.vote.clear" => Item::Vote { target, picks: Vec::new() },
        "reconnect.receipt" => Item::Receipt(text(&value["signature"])),
        _ => Item::Other,
    }
}

/// Un file, oppure un gruppo di foto: qui ogni foto è un messaggio, e il testo sta sotto la prima.
fn attachment(value: &Value, content: &str) -> Item {
    let caption = text(&value["caption"]);
    let raw = content.as_bytes().to_vec();
    if let Some(sizes) = value["sizes"].as_array() {
        let photo = |n: usize| {
            let mut value = value.clone();
            value["index"] = json!(n);
            Msg { kind: Kind::Image, text: if n == 0 { caption.clone() } else { String::new() }, raw: value.to_string().into_bytes(), ..Default::default() }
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
    Item::Messages(vec![Msg { kind, text, raw, ..Default::default() }])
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

/// Per gli altri un gruppo di foto è un messaggio solo.
pub fn first_of_album(id: &str) -> &str {
    // Il numero vero è lungo 22 caratteri e può contenere trattini.
    if id.len() > 22 { id.get(..22).unwrap_or(id) } else { id }
}
