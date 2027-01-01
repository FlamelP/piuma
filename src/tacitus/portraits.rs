//! La foto del profilo. Il server non la vede: ognuno la manda, cifrata, ai dispositivi dei propri contatti.

use std::path::Path;

use anyhow::{Context, Result, bail};
use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use serde_json::{Value, json};

use super::content::Body;
use super::{Line, Place, State, addressed, keep, kept, message_id, now_ms, place_key, place_of, seal, text, uuid};
use crate::actions;

/// Oltre, gli altri la rifiutano.
const LARGEST: usize = 16_000;
const SIDE: u32 = 192;

/// Vale quella con i numeri più alti, così una foto vecchia arrivata in ritardo non torna al suo posto.
#[derive(Clone, PartialEq, Debug, serde::Serialize, serde::Deserialize)]
pub struct Portrait {
    #[serde(rename = "epoca")]
    epoch: u64,
    #[serde(rename = "numero")]
    number: u64,
    id: String,
    /// Niente quando la foto è stata tolta.
    webp: Option<String>,
}

impl Portrait {
    pub fn read(value: &Value) -> Option<Self> {
        let given: Self = serde_json::from_value(value.clone()).ok()?;
        let good = super::content::is_uuid(&given.id)
            && match &given.webp {
                Some(webp) => given.number > 0 && webp.len() <= LARGEST.div_ceil(3) * 4 && picture(webp).is_ok(),
                None => given.epoch > 0 && given.number == 0,
            };
        good.then_some(given)
    }

    fn after(old: Option<&Self>, webp: Option<String>) -> Result<Self> {
        let (epoch, number) = old.map_or((0, 0), |o| (o.epoch, o.number));
        let id = uuid()?;
        Ok(match webp {
            Some(_) => Self { epoch, number: number + 1, id, webp },
            None => Self { epoch: epoch + 1, number: 0, id, webp },
        })
    }

    pub fn id(&self) -> String {
        self.id.clone()
    }

    fn newer_than(&self, old: &Self) -> bool {
        (self.epoch, self.number, &self.id) > (old.epoch, old.number, &old.id)
    }
}

/// Dice quanto è grande prima di aprirla: un'immagine ricevuta non deve poter occupare la memoria.
fn picture(webp: &str) -> Result<image::DynamicImage> {
    let bytes = BASE64_STANDARD.decode(webp)?;
    let reader = || image::ImageReader::with_format(std::io::Cursor::new(&bytes), image::ImageFormat::WebP);
    let (width, height) = reader().into_dimensions()?;
    if bytes.len() > LARGEST || width != height || width > SIDE {
        bail!("foto del profilo fuori misura");
    }
    Ok(reader().decode()?)
}

fn shrink(path: &Path) -> Result<String> {
    let image = super::files::upright(path)?;
    [192, 144, 108, 80]
        .into_iter()
        .map(|side| {
            let small = image.resize_to_fill(side, side, image::imageops::FilterType::Lanczos3).to_rgb8();
            webp::Encoder::from_rgb(&small, side, side).encode(84.0).to_vec()
        })
        .find(|data| data.len() <= LARGEST)
        .map(|data| BASE64_STANDARD.encode(data))
        .context(t!("la foto è troppo grande", "the photo is too large"))
}

impl Line {
    pub(super) fn portrait_of(&self, who: &str) -> Option<Portrait> {
        let value = self.hub.store.read("SELECT value FROM tacitus WHERE account=?1 AND kind='portrait' AND id=?2", [&self.account[..], who], |r| r.get::<_, String>(0)).ok()?.pop()?;
        serde_json::from_str(&value).ok()
    }

    /// Cambia la propria foto, o la toglie.
    pub(super) async fn new_portrait(&self, path: Option<std::path::PathBuf>) -> Result<()> {
        let webp = match path {
            Some(path) => Some(tokio::task::spawn_blocking(move || shrink(&path)).await??),
            None => None,
        };
        let portrait = Portrait::after(self.portrait_of(&self.me.id).as_ref(), webp)?;
        let mut state = self.state();
        self.hang(&mut state, &self.me.id, portrait)
    }

    /// Una foto arrivata dal suo proprietario o da un altro proprio dispositivo.
    pub(super) fn hang(&self, state: &mut State, who: &str, portrait: Portrait) -> Result<()> {
        if self.portrait_of(who).is_some_and(|old| !portrait.newer_than(&old)) {
            return Ok(());
        }
        let file = actions::picture_path(&self.hub, &self.account, who)?;
        match &portrait.webp {
            Some(webp) => picture(webp)?.to_rgb8().save(&file)?,
            None => match std::fs::remove_file(&file) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            },
        }
        let _ = std::fs::remove_file(actions::portrait_path(&self.hub, &self.account, who)?);
        self.hub.store.batch(|c| keep(c, &self.account, "portrait", who, &serde_json::to_string(&portrait).unwrap_or_default()))?;
        self.hub.redrawn(&file);
        if who == self.me.id {
            self.show_portrait(state);
        }
        for device in state.devices.siblings() {
            self.pass(&state.devices, &device, &json!({"kind": "sync.snapshot_profile", "ownerId": who, "foto": portrait}));
        }
        Ok(())
    }

    /// Manda la propria foto a chi non ha ancora questa.
    pub(super) fn show_portrait(&self, state: &mut State) {
        for (key, known) in kept(&self.hub.store, &self.account, "shown").unwrap_or_default() {
            if let Some(place) = place_of(&key) {
                self.show_to(state, &place, &known);
            }
        }
    }

    fn show_to(&self, state: &mut State, place: &Place, known: &str) {
        let Some(mine) = self.portrait_of(&self.me.id).filter(|mine| mine.id != known) else { return };
        let Some(contact) = state.contacts.get(&place.0).filter(|c| c.active && !state.blocked.contains(&place.0)) else { return };
        if !contact.online && !contact.can("offline_delivery") {
            return;
        }
        let sent = self.whisper(state, place, &json!({"type": "profile.photo", "foto": mine}));
        self.hub.save(&self.account, sent.map(drop));
    }

    /// Un dispositivo ha detto quale nostra foto conosce. Chi non lo dice non saprebbe che cosa farsene.
    pub(super) fn portrait_known(&self, state: &mut State, place: &Place, known: &str) {
        self.save(|c| keep(c, &self.account, "shown", &place_key(place), known));
        self.show_to(state, place, known);
    }

    /// Dice a un contatto appena collegato quale sua foto abbiamo: se ne ha una nuova, la manda.
    pub(super) fn announce(&self, state: &mut State, who: &str) {
        let Some(contact) = state.contacts.get(who).filter(|c| state.drained && c.active && c.online && !state.blocked.contains(who)) else { return };
        let here: Vec<Place> = contact.devices.iter().map(|device| (who.to_string(), device.clone())).filter(|place| state.sessions.get(place).is_some_and(|s| s.is_ready())).collect();
        for place in here {
            if let Err(e) = self.receipt(state, &place) {
                eprintln!("tacitus: ricevuta: {e:#}");
            }
        }
    }

    /// Qualcosa che non è un messaggio, per un dispositivo solo. Le chiavi avanzano sul disco prima che parta.
    pub(super) fn whisper(&self, state: &mut State, place: &Place, content: &Value) -> Result<()> {
        let Some(session) = state.sessions.get_mut(place).filter(|s| s.is_ready()) else { return Ok(()) };
        let body = seal(session, &Body::Content(content.to_string()), now_ms(), &message_id())?;
        let saved = session.export_state_json()?;
        self.hub.store.batch(|c| keep(c, &self.account, "session", &place_key(place), &saved))?;
        self.tell(addressed("message.send", place, &body));
        Ok(())
    }

    /// Chiede a un proprio dispositivo le foto che qui mancano.
    pub(super) fn ask_portraits(&self, state: &State, with: &str) {
        let everyone = std::iter::once(&self.me.id).chain(state.contacts.keys());
        let known: Vec<Value> = everyone
            .map(|who| match self.portrait_of(who) {
                Some(portrait) => json!({"ownerId": who, "id": portrait.id}),
                None => json!({"ownerId": who}),
            })
            .collect();
        for some in known.chunks(25) {
            self.pass(&state.devices, with, &json!({"kind": "sync.profile_request", "known": some}));
        }
    }

    pub(super) fn portraits_asked(&self, state: &State, from: &str, known: &Value) {
        for entry in known.as_array().into_iter().flatten() {
            let who = text(&entry["ownerId"]);
            if let Some(portrait) = self.portrait_of(&who).filter(|p| entry["id"] != p.id.as_str()) {
                self.pass(&state.devices, from, &json!({"kind": "sync.snapshot_profile", "ownerId": who, "foto": portrait}));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn la_foto_del_profilo_rispetta_le_misure_e_l_ordine() {
        let path = std::env::temp_dir().join(format!("piuma-profilo-{}.png", std::process::id()));
        image::RgbImage::from_fn(900, 500, |x, y| image::Rgb([(x * 7 % 256) as u8, (y * 13 % 256) as u8, (x * y % 256) as u8])).save(&path).unwrap();
        let first = Portrait::after(None, Some(shrink(&path).unwrap())).unwrap();
        std::fs::remove_file(path).unwrap();
        let sent = serde_json::to_value(&first).unwrap();
        assert_eq!((&sent["epoca"], &sent["numero"]), (&json!(0), &json!(1)));
        assert_eq!(Portrait::read(&sent).as_ref(), Some(&first));

        let gone = Portrait::after(Some(&first), None).unwrap();
        assert!(gone.newer_than(&first) && !first.newer_than(&gone));
        assert!(Portrait::read(&serde_json::to_value(&gone).unwrap()).is_some());
        assert!(Portrait::after(Some(&gone), first.webp.clone()).unwrap().newer_than(&gone));

        let mut wrong = sent.clone();
        wrong["webp"] = json!("AAAA");
        assert!(Portrait::read(&wrong).is_none());
        let wide = webp::Encoder::from_rgb(&[0; 200 * 100 * 3], 200, 100).encode(50.0).to_vec();
        wrong["webp"] = json!(BASE64_STANDARD.encode(wide));
        assert!(Portrait::read(&wrong).is_none());
    }
}
