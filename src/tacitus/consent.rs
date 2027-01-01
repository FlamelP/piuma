//! Da chi si accettano foto, video e file.

use anyhow::Result;
use serde_json::{Value, json};

use super::{Line, Place, State, keep, kept, now_ms, text};
use crate::hub::{Consent, Hub};
use crate::store::{ChatRow, Kind, Msg, role};

/// La scelta che vale per tutti, sotto il nome che le dà Tacitus.
const EVERYONE: &str = "abilitate";

/// Ciò che si vede aprendo la chat, anche se è stato mandato come file. Gli adesivi e le GIF non si chiedono.
fn visual(kind: Kind, about: &Value) -> bool {
    let (mime, name) = (text(&about["file"]["mimeType"]).to_lowercase(), text(&about["file"]["name"]).to_lowercase());
    match kind {
        Kind::Image | Kind::Video => true,
        Kind::Sticker => !matches!(mime.as_str(), "image/png" | "image/webp"),
        Kind::Gif => mime != "image/gif",
        Kind::Voice => false,
        _ => {
            const KNOWN: [&str; 22] = [
                "jpg", "jpeg", "jfif", "png", "webp", "heic", "heif", "avif", "bmp", "tif", "tiff", "dng", "mp4", "mov", "webm", "ogv", "avi", "mkv", "m4v", "3gp", "mpeg", "mpg",
            ];
            mime.starts_with("video/") || mime.starts_with("image/") && mime != "image/gif" || name.rsplit_once('.').is_some_and(|(_, end)| KNOWN.contains(&end))
        }
    }
}

/// Se il file di questo messaggio si può scaricare. Nei gruppi non si chiede, come sul sito.
pub fn consent(hub: &Hub, chat: &ChatRow, msg: &Msg) -> Consent {
    if msg.from_me || !msg.kind.has_file() || msg.kind == Kind::Voice {
        return Consent::Allow;
    }
    let group = chat.role == role::TACITUS_GROUP;
    let chosen = hub.live(&chat.account, if group { &msg.sender } else { &chat.id }).files;
    if chosen == Consent::Block || hub.live(&chat.account, "").files == Consent::Block {
        Consent::Block
    } else if group || chosen == Consent::Allow || !visual(msg.kind, &details(hub, chat, msg)) {
        Consent::Allow
    } else {
        Consent::Ask
    }
}

/// Che cosa dice Tacitus del file. I messaggi presi in elenco non lo portano con sé.
fn details(hub: &Hub, chat: &ChatRow, msg: &Msg) -> Value {
    hub.store.raw(&chat.account, &chat.id, &msg.id).and_then(|raw| serde_json::from_slice(&raw).ok()).unwrap_or_default()
}

/// Vero se c'è qualcosa che aspetta un sì o un no.
pub fn asks(hub: &Hub, chat: &ChatRow, messages: &[Msg]) -> bool {
    chat.role == role::PLAIN && messages.iter().any(|m| m.file.is_empty() && consent(hub, chat, m) == Consent::Ask)
}

impl Line {
    /// Le scelte fatte finora, da quando parte l'account.
    pub(super) fn recall_consents(&self) -> Result<()> {
        for (who, kept) in kept(&self.hub.store, &self.account, "files")? {
            self.show_consent(&who, parse(&kept).0);
        }
        Ok(())
    }

    fn show_consent(&self, who: &str, consent: Consent) {
        self.hub.update_live(&self.account, if who == EVERYONE { "" } else { who }, |live| live.files = consent);
    }

    /// `chat` vuota vale per tutti.
    pub(super) fn choose_consent(&self, chat: &str, consent: Consent) -> Result<()> {
        let who = if chat.is_empty() { EVERYONE } else { chat };
        let old = kept(&self.hub.store, &self.account, "files")?.into_iter().find(|(id, _)| id == who).map(|(_, kept)| parse(&kept));
        let at = now_ms().max(old.map_or(0, |(_, at)| at + 1));
        self.hub.store.batch(|c| keep(c, &self.account, "files", who, &write(consent, at)))?;
        self.show_consent(who, consent);
        self.share(
            if chat.is_empty() {
                json!({"kind": "preferenze.aggiorna", "albumAbilitate": consent != Consent::Block, "aggiornatoIl": at})
            } else {
                json!({"kind": "preferenze.aggiorna", "consensoFotoContatti": {chat: consent}, "aggiornatoIl": at})
            },
            None,
        );
        if !chat.is_empty() && consent != Consent::Ask {
            self.answer_files(chat, consent == Consent::Allow)?;
        }
        Ok(())
    }

    /// Chi ha mandato le foto in attesa viene a sapere che cosa si è deciso, se è in linea.
    fn answer_files(&self, who: &str, accepted: bool) -> Result<()> {
        let Some(chat) = self.hub.store.chat(&self.account, who).filter(|c| c.role == role::PLAIN) else { return Ok(()) };
        let mut told = Vec::new();
        for msg in self.hub.store.messages(&self.account, who, 100)?.iter().filter(|m| !m.from_me && m.file.is_empty() && m.kind.has_file()) {
            let about = details(&self.hub, &chat, msg);
            if !visual(msg.kind, &about) {
                continue;
            }
            let answer = json!({"type": if about["file"].is_object() { "file.answer" } else { "album.answer" }, "id": about["id"], "accepted": accepted});
            if about["id"].is_string() && !told.contains(&answer) {
                told.push(answer);
            }
        }
        let mut state = self.state();
        for place in self.reachable(&state, &chat.id) {
            for answer in &told {
                self.whisper(&mut state, &place, answer)?;
            }
        }
        Ok(())
    }

    fn reachable(&self, state: &State, who: &str) -> Vec<Place> {
        let Some(contact) = state.contacts.get(who).filter(|c| c.active && c.online && !state.blocked.contains(who)) else { return Vec::new() };
        contact.devices.iter().map(|device| (who.to_string(), device.clone())).collect()
    }

    /// Scelte fatte su un altro dispositivo: per ciascuna vale la più recente, e a pari tempo la più prudente.
    pub(super) fn consents_told(&self, about: &Value) -> Result<()> {
        let known = kept(&self.hub.store, &self.account, "files")?;
        let time = |who: &str| if about["aggiornamentiAlbum"].is_object() { &about["aggiornamentiAlbum"][who] } else { &about["aggiornatoIl"] }.as_u64().unwrap_or(0);
        let everyone = about["albumAbilitate"].as_bool().map(|on| (EVERYONE.to_string(), if on { Consent::Allow } else { Consent::Block }));
        let each = about["consensoFotoContatti"].as_object().into_iter().flatten().filter_map(|(who, said)| Some((who.clone(), serde_json::from_value(said.clone()).ok()?)));
        for (who, said) in everyone.into_iter().chain(each) {
            let at = time(&who);
            let old = known.iter().find(|(id, _)| *id == who).map(|(_, kept)| parse(kept));
            if old.is_some_and(|(old, then)| at < then || at == then && old >= said) {
                continue;
            }
            self.hub.store.batch(|c| keep(c, &self.account, "files", &who, &write(said, at)))?;
            self.show_consent(&who, said);
        }
        Ok(())
    }
}

fn write(consent: Consent, at: u64) -> String {
    json!([consent, at]).to_string()
}

fn parse(kept: &str) -> (Consent, u64) {
    serde_json::from_str(kept).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn si_chiede_per_cio_che_si_vede_anche_se_mandato_come_file() {
        let file = |kind, mime: &str, name: &str| visual(kind, &json!({"file": {"mimeType": mime, "name": name}}));
        assert!(visual(Kind::Image, &Value::Null));
        assert!(file(Kind::Video, "video/mp4", "a.mp4"));
        assert!(file(Kind::Document, "image/png", "a.png"));
        assert!(file(Kind::Document, "application/octet-stream", "Mare.JPG"));
        assert!(!file(Kind::Document, "application/pdf", "relazione.pdf"));
        assert!(!file(Kind::Sticker, "image/webp", "a.webp"));
        assert!(file(Kind::Sticker, "image/jpeg", "a.jpg"));
        assert!(!file(Kind::Gif, "image/gif", "a.gif"));
        assert!(file(Kind::Gif, "video/mp4", "a.gif"));
    }
}
