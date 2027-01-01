//! Foto, vocali e file: si cifrano qui, e il server ne conserva solo i pezzi illeggibili.

use std::path::Path;

use aes_gcm::aead::Aead;
use aes_gcm::{Aes256Gcm, KeyInit, Nonce};
use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use image::ImageDecoder;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::{B64, Line, content, encode, random, text, uuid};
use crate::actions::{kind_of, mime};
use crate::queue::{Letter, Refused};
use crate::store::Kind;

/// Un pezzo cifrato, con la sua firma, pesa un mebibyte esatto.
const BLOCK: usize = 1024 * 1024 - 16;
const LARGEST: usize = 32 * 1024 * 1024;
const LARGEST_IN_GROUPS: usize = 10 * 1024 * 1024;
const LARGEST_PHOTO: usize = 5 * 1024 * 1024;
const LARGEST_VOICE: usize = 2 * 1024 * 1024;
/// Punti del lato lungo di una foto.
const PHOTO: u32 = 2048;

struct Sealed {
    data: Vec<u8>,
    sha256: String,
    key: String,
    iv: String,
}

fn seal(plain: &[u8]) -> Result<Sealed> {
    let (key, iv) = (random::<32>()?, random::<12>()?);
    let cipher = Aes256Gcm::new_from_slice(&key).map_err(|e| anyhow!("{e}"))?;
    let data = cipher.encrypt(&Nonce::from(iv), plain).map_err(|e| anyhow!("{e}"))?;
    Ok(Sealed { sha256: encode(&Sha256::digest(&data)), data, key: encode(&key), iv: encode(&iv) })
}

/// Controlla che sia proprio il pezzo annunciato nel messaggio, e lo decifra.
pub fn open(data: &[u8], about: &Value) -> Result<Vec<u8>> {
    if encode(&Sha256::digest(data)) != text(&about["sha256"]) {
        bail!(t!("il file ricevuto è rovinato", "the received file is damaged"));
    }
    let part = |name: &str| B64.decode(about[name].as_str().unwrap_or_default());
    let iv: [u8; 12] = part("iv")?.try_into().map_err(|_| anyhow!("iv"))?;
    let cipher = Aes256Gcm::new_from_slice(&part("key")?).map_err(|e| anyhow!("{e}"))?;
    cipher.decrypt(&Nonce::from(iv), data).map_err(|_| anyhow!(t!("il file ricevuto è rovinato", "the received file is damaged")))
}

/// Una foto girata dal verso giusto.
pub fn upright(path: &Path) -> Result<image::DynamicImage> {
    let unreadable = || t!("immagine non leggibile", "couldn't read the image");
    let mut decoder = image::ImageReader::open(path)?.with_guessed_format()?.into_decoder().context(unreadable())?;
    let turned = decoder.orientation()?;
    let mut image = image::DynamicImage::from_decoder(decoder).context(unreadable())?;
    image.apply_orientation(turned);
    Ok(image)
}

/// Tacitus vuole le foto in WebP, senza altri dati dentro: così non parte nemmeno il luogo dello scatto.
fn photo(path: &Path) -> Result<Vec<u8>> {
    let mut image = upright(path)?;
    if image.width().max(image.height()) > PHOTO {
        image = image.resize(PHOTO, PHOTO, image::imageops::FilterType::Triangle);
    }
    let image = image.to_rgba8();
    let encoder = webp::Encoder::from_rgba(&image, image.width(), image.height());
    [88.0, 70.0, 45.0]
        .into_iter()
        .map(|quality| encoder.encode(quality).to_vec())
        .find(|data| data.len() <= LARGEST_PHOTO)
        .context(t!("la foto è troppo grande", "the photo is too large"))
}

fn extension_of(path: &Path) -> String {
    path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default()
}

fn plain_mime(extension: &str) -> &'static str {
    match extension {
        "gif" => "image/gif",
        "webp" => "image/webp",
        other => mime(other).split(';').next().unwrap_or_default(),
    }
}

/// Le estensioni dei file che Piuma sa mostrare; per gli altri vale il nome scritto da chi l'ha inviato.
fn extension_for(mime: &str, name: &str) -> String {
    let known = match mime.split(';').next().unwrap_or_default() {
        "image/webp" => "webp",
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "video/mp4" => "mp4",
        "video/quicktime" => "mov",
        "audio/mpeg" => "mp3",
        "audio/mp4" => "m4a",
        "audio/ogg" => "ogg",
        "audio/webm" | "video/webm" => "webm",
        _ => "",
    };
    if known.is_empty() { extension_of(Path::new(name)) } else { known.into() }
}

/// Una richiesta al deposito dei file. Con `body` carica, senza scarica.
pub async fn media(method: &'static str, url: String, token: String, body: Option<Vec<u8>>, limit: usize) -> Result<Vec<u8>> {
    let bearer = format!("Bearer {token}");
    tokio::task::spawn_blocking(move || {
        let agent = ureq::Agent::new_with_defaults();
        let mut answer = match body {
            Some(body) if method == "PUT" => agent.put(&url).header("Authorization", &bearer).content_type("application/octet-stream").send(&body[..])?,
            Some(body) => agent.post(&url).header("Authorization", &bearer).content_type("application/octet-stream").send(&body[..])?,
            None => agent.get(&url).header("Authorization", &bearer).call()?,
        };
        Ok(answer.body_mut().with_config().limit(limit as u64).read_to_vec()?)
    })
    .await?
}

impl Line {
    pub(super) fn media_url(&self, rest: &str) -> String {
        format!("{}/ws/media/{rest}", self.me.server)
    }

    async fn media(&self, method: &'static str, url: String, body: Option<Vec<u8>>, limit: usize) -> Result<Vec<u8>> {
        let token = self.state().token.clone();
        media(method, url, token, body, limit).await
    }

    /// Una foto parte come foto, il resto come file.
    pub(super) async fn upload(&self, letter: &Letter, path: &Path, caption: &str, as_document: bool, sticker: bool) -> Result<Value> {
        let extension = extension_of(path);
        let source = path.to_path_buf();
        if !sticker && !as_document && kind_of(&extension) == Kind::Image {
            let data = tokio::task::spawn_blocking(move || photo(&source)).await??;
            let size = data.len();
            return self.upload_blocks(letter, caption, data, |_| json!({"sizes": [size]})).await;
        }
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let kind = match extension.as_str() {
            _ if sticker => Some("sticker"),
            _ if as_document => Some("document"),
            "gif" => Some("gif"),
            "mp4" | "mov" | "m4v" => Some("video"),
            _ => None,
        };
        let data = tokio::fs::read(path).await.with_context(|| tf!("file non leggibile: {}", "couldn't read the file: {}", path.display()))?;
        // Oltre i 10 MB una GIF viaggia come un file qualsiasi.
        let kind = kind.filter(|k| *k != "gif" || data.len() <= 10 * 1024 * 1024);
        self.upload_bytes(letter, &name, plain_mime(&extension), kind, caption, data).await
    }

    pub(super) async fn upload_bytes(&self, letter: &Letter, name: &str, mime: &str, kind: Option<&str>, caption: &str, data: Vec<u8>) -> Result<Value> {
        let name: String = name.chars().filter(|c| !c.is_control() && !"/\\".contains(*c)).take(160).collect();
        let size = data.len();
        self.upload_blocks(letter, caption, data, |id| {
            let mut file = json!({"id": id, "name": name, "mimeType": mime, "size": size});
            if let Some(kind) = kind {
                file["kind"] = json!(kind);
            }
            json!({"file": file})
        })
        .await
    }

    async fn upload_blocks(&self, letter: &Letter, caption: &str, data: Vec<u8>, details: impl FnOnce(&str) -> Value) -> Result<Value> {
        let largest = if self.state().groups.contains_key(&letter.chat) { LARGEST_IN_GROUPS } else { LARGEST };
        if data.is_empty() || data.len() > largest {
            bail!(Refused(tf!("su Tacitus qui un file può pesare al massimo {} MB", "on Tacitus a file here can be at most {} MB", largest / 1024 / 1024)));
        }
        let id = if content::is_uuid(&letter.id) { letter.id.clone() } else { uuid()? };
        let mut blocks = Vec::new();
        for plain in data.chunks(BLOCK) {
            let sealed = seal(plain)?;
            blocks.push(json!({"sha256": sealed.sha256, "key": sealed.key, "iv": sealed.iv}));
            self.media("PUT", self.media_url(&format!("attachment/{}", sealed.sha256)), Some(sealed.data), 1024).await?;
        }
        let mut content = details(&id);
        content["type"] = json!("chat.attachment");
        content["id"] = json!(id);
        content["caption"] = json!(caption);
        content["blocks"] = json!(blocks);
        Ok(content)
    }

    pub(super) async fn upload_voice(&self, path: &Path, seconds: u32, waveform: &[u8]) -> Result<Value> {
        let data = tokio::fs::read(path).await.context(t!("il vocale non c'è più", "the voice message is gone"))?;
        if data.len() + 16 > LARGEST_VOICE || seconds > 300 {
            bail!(Refused(t!("su Tacitus un vocale può durare al massimo cinque minuti", "on Tacitus a voice message can last up to five minutes").into()));
        }
        let sealed = seal(&data)?;
        let size = sealed.data.len();
        let answer = self.media("POST", self.media_url("voice"), Some(sealed.data), 4096).await?;
        let blob = text(&serde_json::from_slice::<Value>(&answer)?["blob_id"]);
        let mut wave: Vec<u8> = waveform.iter().take(64).map(|v| (*v).min(100)).collect();
        if wave.is_empty() {
            wave.push(0);
        }
        Ok(json!({
            "type": "chat.voice", "blobId": blob, "key": sealed.key, "iv": sealed.iv, "sha256": sealed.sha256, "sizeBytes": size,
            "mimeType": "audio/ogg;codecs=opus", "durationMs": seconds.max(1) * 1000, "waveform": wave,
        }))
    }

    pub(super) async fn download(&self, chat: &str, id: &str) -> Result<()> {
        let store = &self.hub.store;
        let about: Value = serde_json::from_slice(&store.raw(&self.account, chat, id).unwrap_or_default()).context(t!("il file non è più disponibile", "the file is no longer available"))?;
        let voice = about["type"] == "chat.voice";
        let got = if voice { self.voice(&about).await } else { self.attachment(&about).await };
        // Dopo qualche giorno il server butta i file: può averli ancora un altro dispositivo.
        let data = match got {
            Ok(data) => data,
            Err(e) if voice => return Err(e),
            Err(_) => {
                let nth = about["index"].as_u64().unwrap_or(0) as usize;
                self.fetch(chat, &about).await?.into_iter().nth(nth).context(gone())?
            }
        };
        let extension = match &about["file"] {
            _ if voice => extension_for(&text(&about["mimeType"]), ""),
            file if file.is_object() => extension_for(&text(&file["mimeType"]), &text(&file["name"])),
            _ => "webp".into(),
        };
        let path = self.media_file(chat, id, if extension.is_empty() { "bin" } else { &extension })?;
        tokio::fs::write(&path, data).await?;
        store.set_file(&self.account, chat, id, &path.to_string_lossy())
    }

    async fn voice(&self, about: &Value) -> Result<Vec<u8>> {
        let blob = crate::actions::safe_name(&text(&about["blobId"]));
        let sealed = self.media("GET", self.media_url(&format!("voice/{blob}")), None, LARGEST_VOICE + 1024).await.context(gone())?;
        open(&sealed, about)
    }

    async fn attachment(&self, about: &Value) -> Result<Vec<u8>> {
        let blocks = about["blocks"].as_array().context(gone())?;
        let sizes: Vec<usize> = about["sizes"].as_array().map(|s| s.iter().filter_map(|n| n.as_u64().map(|n| n as usize)).collect()).unwrap_or_default();
        let nth = about["index"].as_u64().unwrap_or(0) as usize;
        let (from, size) = if sizes.is_empty() {
            (0, about["file"]["size"].as_u64().unwrap_or(0) as usize)
        } else {
            (sizes.iter().take(nth).sum(), *sizes.get(nth).context(gone())?)
        };
        if size == 0 || from + size > LARGEST * 2 {
            bail!(t!("il file ricevuto è rovinato", "the received file is damaged"));
        }
        // Di un gruppo di foto si prendono solo i pezzi di quella giusta.
        let (first, last) = (from / BLOCK, (from + size - 1) / BLOCK);
        let mut data = Vec::with_capacity(size);
        for block in blocks.get(first..=last).context(gone())? {
            let sha256 = crate::actions::safe_name(&text(&block["sha256"]));
            let sealed = self.media("GET", self.media_url(&format!("attachment/{sha256}")), None, BLOCK + 1024).await.context(gone())?;
            data.extend(open(&sealed, block)?);
        }
        let start = from - first * BLOCK;
        Ok(data.get(start..start + size).context(t!("il file ricevuto è rovinato", "the received file is damaged"))?.to_vec())
    }
}

fn gone() -> &'static str {
    t!("il file non è più sul server", "the file is no longer on the server")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn un_pezzo_cambiato_non_si_apre() {
        let sealed = seal(b"ciao").unwrap();
        let about = json!({"sha256": sealed.sha256, "key": sealed.key, "iv": sealed.iv});
        assert_eq!(open(&sealed.data, &about).unwrap(), b"ciao");
        let mut changed = sealed.data.clone();
        changed[0] ^= 1;
        assert!(open(&changed, &about).is_err());
        assert_eq!((sealed.sha256.len(), about["key"].as_str().unwrap().len(), about["iv"].as_str().unwrap().len()), (43, 43, 16));
    }

    #[test]
    fn i_file_ricevuti_hanno_un_nome_che_si_apre() {
        assert_eq!(extension_for("audio/ogg;codecs=opus", ""), "ogg");
        assert_eq!(extension_for("application/pdf", "conto.PDF"), "pdf");
        assert_eq!(plain_mime("ogg"), "audio/ogg");
    }
}
