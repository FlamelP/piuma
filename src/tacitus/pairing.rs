//! Entrare in un'identità che esiste già, per esempio nel browser: Piuma mostra un codice, l'altro dispositivo lo approva
//! e consegna le chiavi, chiuse in modo che solo questo computer possa aprirle.

use std::time::Duration;

use anyhow::{Context, Result, bail};
use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tacitus_protocol as wire;
use tacitus_protocol::{HybridKemKeypair, HybridSigningKey};
use tokio::sync::mpsc;
use tokio_websockets::Message;

use super::{ANSWER, B64, Denied, FEATURES, Keys, Me, dial, encode, forget, keep, kept, now, person_id, raw, text, uuid};
use crate::hub::{Hub, Notice, Status};
use crate::telegram::Command;

/// Ogni quanto si chiede al server se l'altro dispositivo ha approvato.
const AGAIN: Duration = Duration::from_millis(2500);
/// Il server tiene il codice dieci minuti: se ne prepara uno nuovo poco prima.
const LIFE: i64 = 570;
const LABEL: &str = "Piuma";

/// Le chiavi di prova di questo computer, finché nessuno le approva. Restano su disco: Piuma si può chiudere nel frattempo.
#[derive(serde::Serialize, serde::Deserialize)]
struct Waiting {
    server: String,
    id: String,
    device: String,
    p256: String,
    mldsa: String,
    kem: String,
    until: i64,
}

/// I campi vanno scritti in quest'ordine: l'altro dispositivo ne ricalcola l'impronta.
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct Bundle<'a> {
    v: u8,
    tacitus_id: &'a str,
    device_id: &'a str,
    label: &'a str,
    device_public_key: String,
    eph_kem_ek: String,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct Code<'a> {
    v: u8,
    tacitus_id: &'a str,
    device_id: &'a str,
    label: &'a str,
    commitment: &'a str,
}

impl Waiting {
    fn new(server: &str, id: &str) -> Result<Self> {
        let key = HybridSigningKey::generate()?;
        Ok(Self {
            server: server.into(),
            id: id.into(),
            device: wire::generate_device_id()?,
            p256: encode(key.p256_secret()),
            mldsa: encode(key.mldsa_seed()),
            kem: encode(&HybridKemKeypair::generate()?.to_secret_bytes()[..]),
            until: now() + LIFE,
        })
    }

    fn key(&self) -> Result<HybridSigningKey> {
        let part = |value: &str| -> Result<[u8; 32]> { B64.decode(value)?.try_into().ok().context("chiave") };
        Ok(HybridSigningKey::from_parts(part(&self.p256)?, part(&self.mldsa)?)?)
    }

    fn bundle(&self) -> Result<String> {
        let kem = HybridKemKeypair::from_secret_bytes(&B64.decode(&self.kem)?)?;
        Ok(serde_json::to_string(&Bundle {
            v: 3,
            tacitus_id: &self.id,
            device_id: &self.device,
            label: LABEL,
            device_public_key: encode(&self.key()?.public_key()?),
            eph_kem_ek: encode(&kem.encapsulation_key()?),
        })?)
    }

    /// Il codice da mostrare: contiene solo l'impronta delle chiavi, che intanto sono sul server.
    fn code(&self, commitment: &str) -> Result<String> {
        let code = Code { v: 3, tacitus_id: &self.id, device_id: &self.device, label: LABEL, commitment };
        Ok(format!("tacitus-pair://v3/{}", encode(&serde_json::to_vec(&code)?)))
    }

    async fn publish(&self) -> Result<String> {
        let bundle = self.bundle()?;
        let commitment: String = Sha256::digest(bundle.as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
        let frame = json!({"v": 5, "type": "device.pairing.publish", "request_id": uuid()?, "tacitus_id": self.id, "device_id": self.device, "bundle": bundle});
        let (socket, _) = dial(&self.server).await?;
        let told = exchange(socket, vec![frame], "device.pairing.published").await?;
        if text(&told["commitment"]) != commitment {
            bail!(t!("il server ha cambiato il codice", "the server changed the code"));
        }
        self.code(&commitment)
    }

    /// Prova a entrare con le chiavi di questo computer. `None` finché l'altro dispositivo non approva.
    async fn approved(&self) -> Result<Option<Keys>> {
        let (socket, challenge) = dial(&self.server).await?;
        let key = self.key()?;
        let public = key.public_key()?;
        let payload = wire::device_auth_payload(&raw(&self.id)?, &raw(&self.device)?, &public, &text(&challenge["nonce"]))?;
        let frames = vec![
            json!({
                "v": 5, "type": "auth.respond", "nickname": "tacitus", "public_key": encode(&public), "signature": encode(&key.sign_with_domain(&[], &payload)?),
                "features": FEATURES, "device_id": self.device, "label": LABEL, "tacitus_id": self.id,
            }),
            json!({"v": 5, "type": "contact.blocks.sync", "tacitus_ids": []}),
        ];
        let ready = match exchange(socket, frames, "auth.ready").await {
            Ok(ready) => ready,
            Err(e) if e.downcast_ref::<Denied>().is_some_and(|d| d.0 == "authentication_failed") => return Ok(None),
            Err(e) => return Err(e),
        };
        let sealed = ready["key_bundle"].as_str().context(t!("l'altro dispositivo non ha mandato le chiavi", "the other device didn't send the keys"))?;
        self.open(sealed).map(Some)
    }

    fn open(&self, sealed: &str) -> Result<Keys> {
        let about = format!("tacitus/device-pair/v5|{}|{}", self.id, self.device);
        let opened: Value = serde_json::from_slice(&wire::pq_open_pairing_bundle(&B64.decode(&self.kem)?, sealed, about.as_bytes())?)?;
        let pkcs8 = any_base64(&opened["identityPkcs8Base64"])?;
        let born = text(&opened["identityNickname"]);
        let keys = Keys {
            server: self.server.clone(),
            nickname: opened["nickname"].as_str().unwrap_or(&born).into(),
            born,
            p256: encode(scalar(&pkcs8)?),
            mldsa: encode(&any_base64(&opened["identityMldsa65SeedBase64"])?),
            device: self.device.clone(),
            pkcs8: encode(&pkcs8),
        };
        // Le chiavi devono essere proprio quelle dell'identità scritta da chi usa Piuma.
        if Me::new(&keys)?.id != self.id {
            bail!(t!("le chiavi ricevute non sono di questa identità", "the received keys aren't for this identity"));
        }
        Ok(keys)
    }
}

/// Il browser scrive in base64 a volte in un alfabeto e a volte nell'altro.
fn any_base64(value: &Value) -> Result<Vec<u8>> {
    let clean = text(value).replace('+', "-").replace('/', "_");
    Ok(B64.decode(clean.trim_end_matches('='))?)
}

/// La chiave vera dentro la confezione PKCS#8 del browser: 32 byte, dopo la versione della struttura interna.
fn scalar(pkcs8: &[u8]) -> Result<&[u8]> {
    const BEFORE: [u8; 5] = [2, 1, 1, 4, 32];
    let at = pkcs8.windows(BEFORE.len()).position(|w| w == BEFORE).context("PKCS#8")? + BEFORE.len();
    pkcs8.get(at..at + 32).context("PKCS#8")
}

async fn exchange(mut socket: super::Socket, frames: Vec<Value>, wanted: &str) -> Result<Value> {
    tokio::time::timeout(ANSWER, async {
        for frame in frames {
            socket.send(Message::text(frame.to_string())).await?;
        }
        loop {
            let message = socket.next().await.context(t!("il server ha chiuso il collegamento", "the server closed the connection"))??;
            let Some(frame) = message.as_text().and_then(|t| serde_json::from_str::<Value>(t).ok()) else { continue };
            if frame["type"] == "error" {
                bail!(Denied(text(&frame["code"])));
            }
            if frame["type"] == wanted {
                return Ok(frame);
            }
        }
    })
    .await
    .context(t!("il server non risponde", "the server isn't answering"))?
}

fn saved(hub: &Hub, account: &str) -> Option<Waiting> {
    let (_, waiting) = kept(&hub.store, account, "pairing").ok()?.into_iter().next()?;
    serde_json::from_str::<Waiting>(&waiting).ok().filter(|w| w.until > now())
}

/// Il server di un codice ancora valido, se Piuma è stata chiusa mentre lo mostrava.
pub(super) fn pending(hub: &Hub, account: &str) -> Option<String> {
    saved(hub, account).map(|w| w.server)
}

fn drop_saved(hub: &Hub, account: &str) -> Result<()> {
    hub.store.batch(|c| forget(c, account, "pairing", ""))
}

/// Accompagna il collegamento fino alle chiavi. `None` se si torna indietro.
pub(super) async fn link(hub: &Hub, account: &str, server: &str, commands: &mut mpsc::UnboundedReceiver<Command>) -> Result<Option<Keys>> {
    let mut waiting = match saved(hub, account) {
        Some(waiting) => waiting,
        None => match own_id(hub, account, commands).await? {
            Some(id) => Waiting::new(server, &id)?,
            None => return Ok(None),
        },
    };
    loop {
        let packed = serde_json::to_string(&waiting)?;
        hub.store.batch(|c| keep(c, account, "pairing", "", &packed))?;
        hub.set_status(account, Status::Connecting);
        let code = match waiting.publish().await {
            Ok(code) => code,
            Err(e) => {
                hub.notify(Notice::Failed(tf!("Il codice non si può creare: {e:#}", "Couldn't create the code: {e:#}")));
                drop_saved(hub, account)?;
                match own_id(hub, account, commands).await? {
                    Some(id) => waiting = Waiting::new(server, &id)?,
                    None => return Ok(None),
                }
                continue;
            }
        };
        hub.set_status(account, Status::Pairing(code));
        while waiting.until > now() {
            tokio::select! {
                _ = tokio::time::sleep(AGAIN) => match waiting.approved().await {
                    Ok(Some(keys)) => return Ok(Some(keys)),
                    Ok(None) => {}
                    Err(e) => eprintln!("tacitus: collegamento del dispositivo: {e:#}"),
                },
                command = commands.recv() => {
                    if let Command::OtherWay = command.context(t!("accesso annullato", "sign-in cancelled"))? {
                        drop_saved(hub, account)?;
                        return Ok(None);
                    }
                }
            }
        }
        waiting = Waiting::new(&waiting.server, &waiting.id)?;
    }
}

async fn own_id(hub: &Hub, account: &str, commands: &mut mpsc::UnboundedReceiver<Command>) -> Result<Option<String>> {
    loop {
        let Some(given) = super::choose(hub, account, Status::NeedId, commands).await? else { return Ok(None) };
        match person_id(&given) {
            Some(id) => return Ok(Some(id)),
            None => hub.notify(Notice::Failed(t!("Questo non è un ID Tacitus", "This isn't a Tacitus ID").into())),
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// Quello che fa il browser quando si incolla il codice: firma il dispositivo in attesa e gli affida le chiavi.
    pub async fn approve(owner: (&std::sync::Arc<Hub>, &str), new: (&Hub, &str)) {
        let (_, keys) = kept(&owner.0.store, owner.1, "me").unwrap().remove(0);
        let mut keys: Keys = serde_json::from_str(&keys).unwrap();
        let me = std::sync::Arc::new(Me::new(&keys).unwrap());
        let waiting = saved(new.0, new.1).unwrap();
        let (socket, challenge) = dial(&keys.server).await.unwrap();
        let (out, mut frames) = mpsc::unbounded_channel();
        super::super::Line::new(owner.0, owner.1, &me, out).unwrap().present(&challenge).unwrap();
        let mut said = Vec::new();
        while let Some(frame) = frames.recv().await {
            said.push(serde_json::from_str(frame.as_text().unwrap()).unwrap());
        }
        let public = waiting.key().unwrap().public_key().unwrap();
        let certificate = wire::device_certificate_payload(&raw(&waiting.id).unwrap(), &raw(&waiting.device).unwrap(), &public, LABEL, 1).unwrap();
        let sealed = seal(&waiting, &keys);
        said.push(json!({
            "v": 5, "type": "device.authorize", "request_id": uuid().unwrap(), "device_id": waiting.device, "label": LABEL, "device_public_key": encode(&public), "epoch": 1,
            "auth_kind": "direct", "signature": encode(&me.sign(&certificate).unwrap()), "key_bundle": sealed,
        }));
        exchange(socket, said, "device.authorized").await.unwrap();
        // Un'identità nata nel browser ha le chiavi anche in questo formato: da lì viene quella per chi è spento.
        keys.pkcs8 = waiting.open(&sealed).unwrap().pkcs8;
        owner.0.store.batch(|c| super::super::keep(c, owner.1, "me", "", &serde_json::to_string(&keys).unwrap())).unwrap();
    }

    /// Le chiavi come le prepara il browser, chiuse per il dispositivo in attesa.
    fn seal(waiting: &Waiting, identity: &Keys) -> String {
        let mut pkcs8 = vec![0x30, 0x81, 0x87, 2, 1, 0, 0x30, 0x13, 0x30, 0x6d, 2, 1, 1, 4, 32];
        pkcs8.extend(B64.decode(&identity.p256).unwrap());
        pkcs8.extend([0xa1, 0x44, 3, 0x42, 0]);
        let standard = |bytes: &[u8]| base64::prelude::BASE64_STANDARD.encode(bytes);
        let inside = json!({
            "v": 5, "tacitusId": waiting.id, "identityNickname": identity.born, "nickname": "nuovo_nome",
            "identityPkcs8Base64": standard(&pkcs8), "identityMldsa65SeedBase64": standard(&B64.decode(&identity.mldsa).unwrap()),
        });
        let to = HybridKemKeypair::from_secret_bytes(&B64.decode(&waiting.kem).unwrap()).unwrap().encapsulation_key().unwrap();
        let about = format!("tacitus/device-pair/v5|{}|{}", waiting.id, waiting.device);
        wire::pq_seal_pairing_bundle(&to, inside.to_string().as_bytes(), about.as_bytes()).unwrap()
    }

    fn identity(name: &str) -> Keys {
        super::super::new_identity("http://127.0.0.1".into(), name.into()).unwrap()
    }

    #[test]
    fn le_chiavi_arrivano_solo_se_sono_quelle_giuste() {
        let anna = identity("anna");
        let id = Me::new(&anna).unwrap().id;
        let waiting = Waiting::new("http://127.0.0.1", &id).unwrap();
        let keys = waiting.open(&seal(&waiting, &anna)).unwrap();
        assert_eq!((keys.born.as_str(), keys.nickname.as_str(), keys.device.as_str()), ("anna", "nuovo_nome", waiting.device.as_str()));
        assert_eq!(Me::new(&keys).unwrap().id, id);
        // Chi risponde con un'altra identità non prende il posto di quella richiesta.
        assert!(waiting.open(&seal(&waiting, &identity("luca"))).is_err());
        // Le chiavi preparate per un altro dispositivo non si aprono.
        assert!(Waiting::new("http://127.0.0.1", &id).unwrap().open(&seal(&waiting, &anna)).is_err());
    }

    #[test]
    fn il_codice_e_scritto_come_lo_vuole_il_browser() {
        let waiting = Waiting::new("http://127.0.0.1", &wire::format_tacitus_id(&[7; 16])).unwrap();
        let bundle = waiting.bundle().unwrap();
        assert!(bundle.starts_with(&format!(r#"{{"v":3,"tacitusId":"{}","deviceId":"{}","label":"Piuma","devicePublicKey":""#, waiting.id, waiting.device)));
        let code = waiting.code("abc").unwrap();
        let inside = B64.decode(code.strip_prefix("tacitus-pair://v3/").unwrap()).unwrap();
        assert_eq!(String::from_utf8(inside).unwrap(), format!(r#"{{"v":3,"tacitusId":"{}","deviceId":"{}","label":"Piuma","commitment":"abc"}}"#, waiting.id, waiting.device));
        assert!(qrcode::QrCode::new(&code).is_ok());
    }
}
