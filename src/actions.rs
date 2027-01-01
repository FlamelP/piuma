//! Azioni su WhatsApp. Ognuna parte da un gesto dell'utente nella finestra.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, anyhow, bail};
use tokio::sync::mpsc;
use whatsapp_rust::download::{ClientDownloadError, DownloadLimits, DownloadParams, Downloadable, MediaType};
use whatsapp_rust::{MediaRetryResult, MediaReuploadRequest};
use whatsapp_rust::media::{self, AudioOptions, DocumentOptions, ImageOptions, VideoOptions};
use whatsapp_rust::prelude::*;
use whatsapp_rust::{
    CommunityError, GroupCreateOptions, GroupDescription, GroupHierarchy, GroupOverview, GroupParticipantOptions, GroupSubject, ParticipantType, PinDuration,
    PollVoteCiphertext, PreviousDescription, PushNameOutcome, DeregistrationOutcome, ProfilePictureLookup, ProfilePictureRequest, ProfilePictureTarget,
    ProfilePictureType, RevokeType, StatusSendOptions, SubgroupKind, SyncActionMessageRange, message_range,
};

use crate::hub::{EVERYONE, GroupInfo, Hub, Member, Notice, Status, Subgroup};
use crate::queue::{self, Carried, Letter, Refused};
use crate::store::{self, Kind, ME, Msg, PollOption, STATUS_CHAT, Shelf, Store, delivery, once};
use crate::whatsapp::{Content, LinkCard, enclose, interpret, phone_first, sound_name, sound_of};

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub enum Action {
    // messaggi. I primi sei passano dalla coda: vedi `queue`.
    /// `card` è l'anteprima del link, con il suo indirizzo.
    Text { chat: String, text: String, quote: Option<String>, mentions: Vec<String>, card: Option<(String, LinkCard)> },
    File { chat: String, path: PathBuf, caption: String, as_document: bool, once: bool, quote: Option<String>, mentions: Vec<String> },
    Voice { chat: String, path: PathBuf, seconds: u32, waveform: Vec<u8> },
    /// `raw` è il riferimento di WhatsApp; con il file sul Mac si ricarica, così non è mai scaduto.
    Sticker { chat: String, raw: Vec<u8>, file: String, quote: Option<String> },
    /// Un'immagine o un video del Mac che diventa un adesivo. `sound` è un file audio, oppure lo stesso `path` per il suono del video.
    NewSticker {
        chat: String,
        path: PathBuf,
        quote: Option<String>,
        #[serde(default)]
        sound: Option<PathBuf>,
    },
    Contact { chat: String, id: String },
    Poll { chat: String, question: String, options: Vec<String>, multiple: bool },
    /// Riprova un messaggio non inviato.
    Retry { chat: String, id: String },
    Edit { chat: String, id: String, text: String },
    Revoke { chat: String, id: String },
    DeleteForMe { chat: String, id: String },
    React { chat: String, id: String, emoji: String },
    /// Chiede chi ha reagito, quando si sa solo quanti sono.
    Reactors { chat: String, id: String },
    /// Quando l'altro ha letto un messaggio, che Telegram dice solo se richiesto. Senza `id`, l'ultimo letto.
    ReadTime { chat: String, id: Option<String> },
    Star { chat: String, id: String, on: bool },
    PinMessage { chat: String, id: String, on: bool },
    Forward { chat: String, id: String, to: Vec<String> },
    Vote { chat: String, id: String, options: Vec<String> },
    /// L'immagine grande di un collegamento.
    LinkPicture { chat: String, id: String },
    /// `auto` quando lo chiede il programma e non la persona: se non riesce, non disturba.
    Download { chat: String, id: String, auto: bool },
    /// Apre un messaggio da vedere una volta.
    ViewOnce { chat: String, id: String },
    StickerFile { hash: String, raw: Vec<u8> },
    /// Foto del profilo di una chat: piccola per gli elenchi, oppure grande da guardare.
    Picture { chat: String, large: bool },
    // chat
    Open { chat: String },
    Read { chat: String },
    MarkUnread { chat: String },
    Typing { chat: String, on: bool },
    Archive { chat: String, on: bool },
    PinChat { chat: String, on: bool },
    /// Ore di silenzio; `None` = per sempre, 0 = riattiva.
    Mute { chat: String, hours: Option<i64> },
    Clear { chat: String },
    DeleteChat { chat: String },
    Block { chat: String, on: bool },
    /// Con `link` si crea un link da mandare, invece di far squillare tutti.
    Call { chat: String, video: bool, link: bool, agent: bool },
    Answer { camera: bool, agent: bool },
    /// Fa parlare un agente al posto della persona, o il contrario.
    Agent { on: bool },
    /// Un'azione chiesta da un altro programma, che aspetta di sapere com'è andata.
    Asked { ticket: u64, action: Box<Action> },
    /// Riaggancia, oppure rifiuta una chiamata in arrivo.
    HangUp,
    Microphone { on: bool },
    /// Passa alla fotocamera appena scelta.
    OtherCamera,
    Camera { on: bool },
    /// Mostra agli altri lo schermo, o una finestra. Solo su Tacitus.
    Share { on: bool },
    Ephemeral { chat: String, seconds: u32 },
    NewChat { phone: String },
    /// Risponde a chi chiede di scrivere, o a un invito in un gruppo.
    Respond { chat: String, accept: bool },
    /// Se scaricare foto e file di chi scrive in questa chat. Vuota vale per tutti.
    AcceptFiles { chat: String, consent: crate::hub::Consent },
    // gruppi
    Info { chat: String },
    CreateGroup { name: String, people: Vec<String> },
    Rename { chat: String, name: String },
    /// Salva una persona in rubrica; WhatsApp e Telegram la portano sugli altri dispositivi.
    SaveContact { chat: String, first: String, last: String },
    Describe { chat: String, text: String },
    AddMembers { chat: String, people: Vec<String> },
    RemoveMember { chat: String, id: String },
    SetAdmin { chat: String, id: String, on: bool },
    OnlyAdminsWrite { chat: String, on: bool },
    OnlyAdminsEdit { chat: String, on: bool },
    InviteLink { chat: String, reset: bool },
    Join { link: String },
    /// Entra in un gruppo della community.
    JoinSubgroup { community: String, chat: String },
    /// Cerca media, documenti o link sul server (solo Telegram: per WhatsApp c'è ciò che è arrivato qui).
    Gallery { chat: String, shelf: Shelf },
    Leave { chat: String },
    // stati, canali, profilo
    StatusText { text: String },
    StatusFile { path: PathBuf, caption: String },
    Channels,
    LeaveChannel { chat: String },
    ShowOnline { on: bool },
    // messaggi sponsorizzati di Telegram
    Ads { chat: String },
    /// Quelli da mostrare sopra un video del canale.
    FilmAds { chat: String, id: String },
    /// Cerca persone, gruppi e canali in tutto Telegram.
    Find { text: String },
    /// Entra in un canale o gruppo trovato cercando.
    Follow { chat: String },
    AdView { id: Vec<u8> },
    AdClick { id: Vec<u8>, media: bool },
    AdReport { id: Vec<u8>, option: Vec<u8> },
    ProfileName { name: String },
    ProfileAbout { text: String },
    /// Senza un file, la foto si toglie.
    ProfilePhoto { path: Option<PathBuf> },
    Logout,
}

const MAX_FILE: u64 = 2 * 1024 * 1024 * 1024;

pub async fn run(hub: Arc<Hub>, account: String, client: Arc<Client>, mut actions: mpsc::UnboundedReceiver<Action>) {
    let worker = Arc::new(Worker { hub: hub.clone(), account: account.clone(), client });
    // Si chiudono insieme a questa funzione.
    let mut lines = tokio::task::JoinSet::new();
    for bulky in [false, true] {
        lines.spawn(queue::run(hub.clone(), account.clone(), worker.clone(), bulky));
    }
    while let Some(action) = actions.recv().await {
        let worker = worker.clone();
        tokio::spawn(async move {
            match action {
                Action::Asked { ticket, action } => worker.hub.hear(ticket, worker.execute(*action)).await,
                action => worker.execute(action).await,
            }
        });
    }
}

/// Ciò che si può mostrare subito, senza aspettare la risposta di WhatsApp.
pub fn anticipate(store: &Store, account: &str, action: &Action) -> Result<bool> {
    match action {
        Action::PinChat { chat, on } => store.set_pinned(account, chat, *on)?,
        Action::Archive { chat, on } => store.set_archived(account, chat, *on)?,
        Action::Mute { chat, hours } => store.set_muted(account, chat, match hours {
            None => -1,
            Some(0) => 0,
            Some(hours) => (now() + hours * 3600) * 1000,
        })?,
        Action::MarkUnread { chat } => store.set_unread(account, chat, -1)?,
        _ => return Ok(false),
    }
    Ok(true)
}

/// Il contrario, se poi WhatsApp rifiuta.
fn opposite(action: &Action) -> Option<Action> {
    Some(match action {
        Action::Archive { chat, on } => Action::Archive { chat: chat.clone(), on: !on },
        Action::Mute { chat, hours } => Action::Mute { chat: chat.clone(), hours: if *hours == Some(0) { None } else { Some(0) } },
        _ => return None,
    })
}

struct Worker {
    hub: Arc<Hub>,
    account: String,
    client: Arc<Client>,
}

fn jid(id: &str) -> Result<Jid> {
    id.parse().map_err(|_| anyhow!(tf!("indirizzo non valido: {id}", "invalid address: {id}")))
}

fn jids(ids: &[String]) -> Result<Vec<Jid>> {
    ids.iter().map(|id| jid(id)).collect()
}

/// Il file da inviare è stato spostato o eliminato.
pub fn gone(e: std::io::Error) -> Refused {
    Refused(tf!("file non leggibile: {e}", "couldn't read the file: {e}"))
}

impl queue::Carrier for Worker {
    async fn carry(&self, letter: &Letter) -> Result<Carried> {
        // Da un tentativo precedente il messaggio può essere già pronto, con i file caricati.
        let message = match self.original(&letter.chat, &letter.id) {
            Ok(ready) => ready,
            Err(_) => {
                let (message, file) = self.compose(&letter.action).await?;
                if !queue::wanted(&self.hub.store, &self.account, letter) {
                    return Ok(Carried::Sent);
                }
                self.record(&letter.chat, &message, &letter.id, &file)?;
                message
            }
        };
        self.launch(&letter.chat, message, MessageId::new(&letter.id)?).await?;
        Ok(Carried::Handed)
    }
}

fn is_group(to: &Jid) -> bool {
    to.to_string().ends_with("@g.us")
}

fn now() -> i64 {
    jiff::Timestamp::now().as_second()
}

impl Worker {
    async fn execute(&self, action: Action) {
        // Le azioni automatiche non devono disturbare con un errore.
        let quiet = matches!(action, Action::Open { .. } | Action::ShowOnline { .. } | Action::Picture { .. } | Action::Read { .. } | Action::Typing { .. } | Action::LinkPicture { .. } | Action::StickerFile { .. } | Action::Download { auto: true, .. });
        let file = match &action {
            Action::Download { id, .. } => Some(id.clone()),
            Action::StickerFile { hash, .. } => Some(hash.clone()),
            _ => None,
        };
        let undo = opposite(&action);
        let quieting = matches!(&action, Action::Mute { hours, .. } if *hours != Some(0));
        if let Err(e) = self.perform(action).await {
            if quieting {
                // Il silenzio qui funziona comunque: meglio tenerlo che toglierlo.
                eprintln!("silenzia: {e:#}");
                return self.hub.notify(Notice::Failed(t!("Silenziata solo in Piuma: il telefono non l'ha ricevuto", "Muted only in Piuma: your phone didn't get it").into()));
            }
            if let Some(undo) = undo {
                let _ = anticipate(&self.hub.store, &self.account, &undo);
                self.hub.changed();
            }
            if let Some(id) = file {
                self.hub.set_missing(&id);
            }
            if quiet {
                eprintln!("whatsapp: {e:#}");
            } else {
                self.hub.complain(&e);
            }
        }
    }

    fn done(&self, text: &str) {
        self.hub.notify(Notice::Done(text.into()));
    }

    fn message(&self, chat: &str, id: &str) -> Result<Msg> {
        self.hub.store.message(&self.account, chat, id).context(t!("messaggio non trovato", "message not found"))
    }

    fn original(&self, chat: &str, id: &str) -> Result<wa::Message> {
        let raw = self.hub.store.raw(&self.account, chat, id).context(t!("il contenuto originale non è disponibile", "the original content isn't available"))?;
        wa::Message::decode_from_slice(&raw).context(t!("contenuto originale illeggibile", "couldn't read the original content"))
    }

    /// Fin dove vale "letta" o "da leggere": il telefono vuole sapere qual è l'ultimo messaggio.
    fn range(&self, chat: &str) -> Result<Option<SyncActionMessageRange>> {
        let Some(last) = self.hub.store.messages(&self.account, chat, 1)?.pop() else { return Ok(None) };
        let (to, sender) = self.people_of(chat, &last)?;
        let target = MessageRef::new(&to, MessageId::new(&last.id)?, Some(&sender), last.from_me)?;
        Ok(Some(message_range(last.ts, None, [(target, last.ts)])))
    }

    fn people_of(&self, chat: &str, msg: &Msg) -> Result<(Jid, Jid)> {
        let chat = jid(chat)?;
        let sender = if msg.from_me { self.client.pn().context(t!("account non ancora pronto", "account not ready yet"))? } else { jid(&msg.sender)? };
        Ok((chat, sender.to_non_ad()))
    }

    /// Registra il messaggio inoltrato come "in attesa", lo invia e ne aggiorna lo stato.
    async fn forward(&self, chat: &str, message: wa::Message, file: &str) -> Result<()> {
        let id = self.client.generate_message_id();
        self.record(chat, &message, id.as_str(), file)?;
        if let Err(e) = self.launch(chat, message, id.clone()).await {
            self.hub.store.fail(&self.account, chat, id.as_str())?;
            return Err(anyhow!(tf!("Messaggio non inviato: {e}", "Message not sent: {e}")));
        }
        self.hub.store.advance_status(&self.account, chat, id.as_str(), delivery::SENT)?;
        self.hub.changed();
        Ok(())
    }

    fn record(&self, chat: &str, message: &wa::Message, id: &str, file: &str) -> Result<()> {
        let Some(Content::Message(mut msg)) = interpret(message) else { bail!(Refused(t!("messaggio vuoto", "empty message").into())) };
        msg.id = id.into();
        msg.ts = now();
        msg.from_me = true;
        msg.sender = ME.into();
        msg.file = file.into();
        msg.status = delivery::PENDING;
        if msg.once > 0 {
            // Come sul telefono: chi lo invia non può riaprirlo.
            (msg.once, msg.file, msg.raw, msg.text) = (once::SPENT, String::new(), Vec::new(), String::new());
        }
        self.hub.store.put_message(&self.account, chat, &msg, false)?;
        self.hub.changed();
        Ok(())
    }

    async fn launch(&self, chat: &str, message: wa::Message, id: MessageId) -> Result<()> {
        // Su una linea morta l'invio può restare in sospeso.
        const PATIENCE: std::time::Duration = std::time::Duration::from_secs(60);
        let ephemeral = self.hub.store.chat(&self.account, chat).map_or(0, |c| c.ephemeral);
        let mut options = SendOptions::default().with_message_id(id);
        if ephemeral > 0 {
            options = options.with_ephemeral_expiration(ephemeral);
        }
        let request = SendRequest::new(&jid(chat)?, message).with_options(options);
        tokio::time::timeout(PATIENCE, self.client.send(request)).await.context(t!("WhatsApp non risponde", "WhatsApp isn't answering"))??;
        Ok(())
    }

    /// Aggiunge al messaggio la citazione e le persone taggate.
    fn address(&self, chat: &str, message: &mut wa::Message, quote: Option<&str>, mut mentions: Vec<String>) -> Result<()> {
        if quote.is_none() && mentions.is_empty() {
            return Ok(());
        }
        let mut context = quote.map(|id| self.quote(chat, id)).transpose()?.unwrap_or_default();
        // Il segnale per tutti, più l'elenco delle persone per chi ha un WhatsApp non aggiornato.
        if mentions.iter().any(|m| m == EVERYONE) {
            let group = self.hub.live(&self.account, chat).group.context(t!("Le persone del gruppo non sono ancora caricate: riprova", "The group's people aren't loaded yet: try again"))?;
            mentions = group.members.iter().filter(|m| !m.me).map(|m| m.address.clone()).collect();
            context.non_jid_mentions = Some(1);
        }
        context.mentioned_jid = mentions;
        message.set_context_info(context);
        Ok(())
    }

    fn quote(&self, chat: &str, id: &str) -> Result<wa::ContextInfo> {
        let quoted = self.message(chat, id)?;
        let (_, sender) = self.people_of(chat, &quoted)?;
        let mut context = wa::ContextInfo::default();
        context.stanza_id = Some(id.into());
        context.participant = Some(sender.to_string());
        context.quoted_message = match self.original(chat, id) {
            Ok(original) if quoted.once == 0 => MessageField::from_box(original.prepare_for_quote()),
            _ => MessageField::some(wa::Message::text(quoted.summary())),
        };
        Ok(context)
    }

    async fn upload(&self, path: &Path, caption: &str, as_document: bool) -> Result<wa::Message> {
        let size = tokio::fs::metadata(path).await.map_err(gone)?.len();
        if size > 100 * 1024 * 1024 {
            bail!(Refused(t!("il file supera 100 MB", "the file is larger than 100 MB").into()));
        }
        let data = tokio::fs::read(path).await.map_err(gone)?;
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let extension = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
        let kind = if as_document { Kind::Document } else { kind_of(&extension) };
        let caption = caption.trim();
        Ok(match kind {
            Kind::Image => {
                let source = path.to_path_buf();
                // WhatsApp accetta JPEG: gli altri formati si convertono prima di inviarli.
                let (data, thumb) = tokio::task::spawn_blocking(move || prepare_image(&source, data)).await??;
                let upload = self.client.upload(data, MediaType::Image, Default::default()).await?;
                let mut options = ImageOptions::default().with_jpeg_thumbnail(thumb);
                if !caption.is_empty() {
                    options = options.with_caption(caption);
                }
                media::image_message(upload, options)
            }
            Kind::Video => {
                let upload = self.client.upload(data, MediaType::Video, Default::default()).await?;
                let mut options = VideoOptions::default().with_mimetype(mime(&extension)).with_gif_playback(is_gif(path));
                let source = path.to_path_buf();
                if let Some(thumb) = tokio::task::spawn_blocking(move || poster(&source)).await? {
                    options = options.with_jpeg_thumbnail(thumb);
                }
                if !caption.is_empty() {
                    options = options.with_caption(caption);
                }
                media::video_message(upload, options)
            }
            Kind::Audio => {
                let upload = self.client.upload(data, MediaType::Audio, Default::default()).await?;
                media::audio_message(upload, AudioOptions::default().with_mimetype(mime(&extension)))
            }
            _ => {
                let upload = self.client.upload(data, MediaType::Document, Default::default()).await?;
                let mut options = DocumentOptions::default().with_mimetype(mime(&extension)).with_file_name(name);
                if !caption.is_empty() {
                    options = options.with_caption(caption);
                }
                media::document_message(upload, options)
            }
        })
    }

    async fn upload_sticker(&self, sticker: &mut wa::message::StickerMessage, data: Vec<u8>) -> Result<()> {
        let upload = self.client.upload(data, MediaType::Sticker, Default::default()).await?;
        sticker.url = Some(upload.url);
        sticker.direct_path = Some(upload.direct_path);
        sticker.media_key = Some(upload.media_key.to_vec());
        sticker.file_sha256 = Some(upload.file_sha256.to_vec());
        sticker.file_enc_sha256 = Some(upload.file_enc_sha256.to_vec());
        sticker.file_length = Some(upload.file_length);
        sticker.media_key_timestamp = Some(upload.media_key_timestamp);
        Ok(())
    }

    async fn upload_sound(&self, sticker: &mut wa::message::StickerMessage, data: Vec<u8>, seconds: u32) -> Result<()> {
        let upload = self.client.upload(data, MediaType::Audio, Default::default()).await?;
        let options = AudioOptions::default().with_mimetype("audio/ogg; codecs=opus").with_duration_seconds(seconds);
        let audio = media::audio_message(upload, options).audio_message.take().context("audio")?;
        sticker.audio = Some(wa::message::sticker_message::Audio::AudioMessage(Box::new(audio)));
        // Il telefono lo scrive sempre accanto al suono.
        sticker.premium = Some(0);
        Ok(())
    }

    /// Scarica un file intero, oppure niente.
    async fn fetch(&self, item: &dyn Downloadable, path: &Path) -> Result<()> {
        let partial = path.with_extension("part");
        let file = std::fs::File::create(&partial)?;
        if let Err(e) = self.client.download_to_writer(item, file, DownloadLimits::new(MAX_FILE, MAX_FILE)).await {
            let _ = std::fs::remove_file(&partial);
            bail!(tf!("adesivo non scaricato: {e}", "sticker not downloaded: {e}"));
        }
        Ok(std::fs::rename(&partial, path)?)
    }

    /// Una .gif diventa un breve video, come le vuole WhatsApp.
    async fn moving(&self, path: PathBuf) -> Result<PathBuf> {
        if !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("gif")) {
            return Ok(path);
        }
        let target = self.hub.media_dir(&self.account)?.join(format!("{GIF_PREFIX}{}.mp4", jiff::Timestamp::now().as_millisecond()));
        let made = target.clone();
        tokio::task::spawn_blocking(move || crate::video::gif_to_mp4(&path, &made)).await??;
        Ok(target)
    }

    /// Costruisce il messaggio e carica i file. Restituisce anche il file sul Mac da mostrare.
    async fn compose(&self, action: &Action) -> Result<(wa::Message, String)> {
        let mut message = wa::Message::default();
        match action {
            Action::Text { chat, text, quote, mentions, card } => {
                message = match card {
                    Some((url, card)) => crate::preview::attach(url, card, text.clone()),
                    None => wa::Message::text(text.as_str()),
                };
                self.address(chat, &mut message, quote.as_deref(), mentions.clone())?;
                Ok((message, String::new()))
            }
            Action::File { chat, path, caption, as_document, once, quote, mentions } => {
                let path = if *as_document { path.clone() } else { self.moving(path.clone()).await? };
                message = self.upload(&path, caption, *as_document).await?;
                // Prima della busta: il messaggio citato va scritto dentro, o si perde.
                self.address(chat, &mut message, quote.as_deref(), mentions.clone())?;
                if *once {
                    message = seal(message)?;
                }
                Ok((message, path.to_string_lossy().into()))
            }
            Action::Sticker { chat, raw, file, quote } => {
                let mut sticker = wa::message::StickerMessage::decode_from_slice(raw).context(t!("adesivo illeggibile", "couldn't read the sticker"))?;
                sticker.context_info = Default::default();
                if let Ok(data) = tokio::fs::read(file).await {
                    self.upload_sticker(&mut sticker, data).await?;
                }
                if let Some(audio) = sound_of(&sticker)
                    && let Some(name) = sound_name(audio)
                {
                    let (path, seconds) = (sound_path(&self.hub, &self.account, &name)?, audio.seconds.unwrap_or(1));
                    if !path.exists() {
                        let _ = self.fetch(audio, &path).await;
                    }
                    if let Ok(data) = tokio::fs::read(&path).await {
                        self.upload_sound(&mut sticker, data, seconds).await?;
                    }
                }
                message.sticker_message = MessageField::some(sticker);
                self.address(chat, &mut message, quote.as_deref(), Vec::new())?;
                Ok((enclose(message), file.clone()))
            }
            Action::NewSticker { chat, path, quote, sound } => {
                let (source, sound) = (path.clone(), sound.clone());
                let draft = crate::sticker::draft(&self.hub.media_dir(&self.account)?);
                let noise = draft.clone();
                // Riprovare non servirebbe: il file resterebbe quello.
                let made = tokio::task::spawn_blocking(move || crate::sticker::make(&source, sound.as_deref(), &noise)).await?.map_err(|e| Refused(format!("{e:#}")))?;
                let data = made.image;
                let target = self.hub.media_dir(&self.account)?.join(format!("adesivo-{}.webp", jiff::Timestamp::now().as_millisecond()));
                tokio::fs::write(&target, &data).await?;
                let mut sticker = wa::message::StickerMessage::default();
                (sticker.width, sticker.height) = (Some(512), Some(512));
                sticker.mimetype = Some("image/webp".into());
                sticker.is_animated = Some(made.moving);
                self.upload_sticker(&mut sticker, data).await?;
                if let Some(seconds) = made.sound {
                    self.upload_sound(&mut sticker, tokio::fs::read(&draft).await?, seconds).await?;
                    if let Some(name) = sound_of(&sticker).and_then(sound_name) {
                        tokio::fs::rename(&draft, sound_path(&self.hub, &self.account, &name)?).await?;
                    }
                }
                message.sticker_message = MessageField::some(sticker);
                self.address(chat, &mut message, quote.as_deref(), Vec::new())?;
                Ok((enclose(message), target.to_string_lossy().into()))
            }
            Action::Voice { path, seconds, waveform, .. } => {
                let data = tokio::fs::read(path).await.map_err(gone)?;
                let upload = self.client.upload(data, MediaType::Ptt, Default::default()).await?;
                let options = AudioOptions::default()
                    .with_mimetype("audio/ogg; codecs=opus")
                    .with_duration_seconds(*seconds)
                    .with_ptt(true)
                    .with_waveform(waveform.clone());
                Ok((media::audio_message(upload, options), path.to_string_lossy().into()))
            }
            Action::Contact { id, .. } => {
                let name = self.hub.store.name(&self.account, id);
                let phone = id.split('@').next().unwrap_or_default();
                let clean = name.replace(['\n', '\r', ';'], " ");
                let mut contact = wa::message::ContactMessage::default();
                contact.vcard = Some(format!(
                    "BEGIN:VCARD\nVERSION:3.0\nFN:{clean}\nTEL;type=CELL;waid={phone}:+{phone}\nEND:VCARD"
                ));
                contact.display_name = Some(name);
                message.contact_message = MessageField::some(contact);
                Ok((message, String::new()))
            }
            _ => bail!("non è un messaggio"),
        }
    }

    async fn perform(&self, action: Action) -> Result<()> {
        let (store, account, client) = (&self.hub.store, self.account.as_str(), &self.client);
        match action {
            Action::Text { .. } | Action::File { .. } | Action::Voice { .. } | Action::Sticker { .. } | Action::NewSticker { .. } | Action::Contact { .. } | Action::Retry { .. } => {
                bail!("i messaggi passano dalla coda")
            }
            Action::StickerFile { hash, raw } => {
                let sticker = wa::message::StickerMessage::decode_from_slice(&raw).context(t!("adesivo illeggibile", "couldn't read the sticker"))?;
                self.fetch(&sticker, &sticker_path(&self.hub, account, &hash)?).await?;
            }
            Action::Poll { chat, question, options, multiple } => {
                let limit = if multiple { 0 } else { 1 };
                let poll = client.polls().create(jid(&chat)?, &question, &options, limit).await?;
                // Il segreto serve per leggere i voti: si conserva insieme al messaggio.
                let mut original = wa::Message::default();
                let mut context = wa::MessageContextInfo::default();
                context.message_secret = Some(poll.secret().as_bytes().to_vec().into());
                original.message_context_info = MessageField::some(context);
                let msg = Msg {
                    id: poll.send_result().message_id.to_string(),
                    ts: now(),
                    from_me: true,
                    sender: ME.into(),
                    text: question,
                    kind: Kind::Poll,
                    status: delivery::SENT,
                    raw: original.encode_to_vec(),
                    poll: options.into_iter().map(|name| PollOption { name, ..Default::default() }).collect(),
                    ..Default::default()
                };
                store.put_message(account, &chat, &msg, false)?;
            }
            Action::Edit { chat, id, text } => {
                let msg = self.message(&chat, &id)?;
                let content = self
                    .original(&chat, &id)
                    .ok()
                    .and_then(|original| original.media_with_caption(&text))
                    .unwrap_or_else(|| wa::Message::text(text.as_str()));
                let (to, sender) = self.people_of(&chat, &msg)?;
                let target = MessageRef::new(&to, MessageId::new(&id)?, Some(&sender), true)?;
                client.edit_message(EditRequest::new(target, content)).await.map_err(|e| anyhow!(tf!("Modifica non riuscita: {e}", "Edit failed: {e}")))?;
                store.edit(account, &chat, &id, &text)?;
            }
            Action::Revoke { chat, id } => {
                let msg = self.message(&chat, &id)?;
                let (to, sender) = self.people_of(&chat, &msg)?;
                let how = if msg.from_me { RevokeType::Sender } else { RevokeType::Admin { original_sender: sender } };
                client.revoke_message_raw(to, id.as_str(), how).await.map_err(|e| anyhow!(tf!("Eliminazione non riuscita: {e}", "Deletion failed: {e}")))?;
                store.mark_deleted(account, &chat, &id)?;
            }
            Action::DeleteForMe { chat, id } => {
                let msg = self.message(&chat, &id)?;
                let (to, sender) = self.people_of(&chat, &msg)?;
                let target = MessageRef::new(&to, MessageId::new(&id)?, Some(&sender), msg.from_me)?;
                client.chat_actions().delete_message_for_me(&target, false, Some(msg.ts)).await?;
                store.forget_message(account, &chat, &id)?;
            }
            Action::React { chat, id, emoji } => {
                let msg = self.message(&chat, &id)?;
                let (to, sender) = self.people_of(&chat, &msg)?;
                let target = MessageRef::new(&to, MessageId::new(&id)?, Some(&sender), msg.from_me)?;
                client.send_reaction(&target, &emoji).await.map_err(|e| anyhow!(tf!("Reazione non inviata: {e}", "Reaction not sent: {e}")))?;
                store.react(account, &chat, &id, ME, &emoji)?;
            }
            Action::Star { chat, id, on } => {
                let msg = self.message(&chat, &id)?;
                let (to, sender) = self.people_of(&chat, &msg)?;
                let target = MessageRef::new(&to, MessageId::new(&id)?, Some(&sender), msg.from_me)?;
                if on {
                    client.chat_actions().star_message(&target).await?;
                } else {
                    client.chat_actions().unstar_message(&target).await?;
                }
                store.set_starred(account, &chat, &id, on)?;
            }
            Action::PinMessage { chat, id, on } => {
                let msg = self.message(&chat, &id)?;
                let (to, sender) = self.people_of(&chat, &msg)?;
                let target = MessageRef::new(&to, MessageId::new(&id)?, Some(&sender), msg.from_me)?;
                if on {
                    client.pin_message(&target, PinDuration::Days7).await?;
                    self.done(t!("Messaggio fissato per 7 giorni", "Message pinned for 7 days"));
                } else {
                    client.unpin_message(&target).await?;
                    self.done(t!("Messaggio non più fissato", "Message unpinned"));
                }
            }
            Action::Forward { chat, id, to } => {
                if self.message(&chat, &id)?.once > 0 {
                    bail!(t!("I messaggi da vedere una volta non si possono inoltrare", "View once messages can't be forwarded"));
                }
                let message = self.original(&chat, &id)?.prepare_for_forward();
                let file = self.message(&chat, &id)?.file;
                for target in &to {
                    self.forward(target, message.clone(), &file).await?;
                }
                self.done(t!("Messaggio inoltrato", "Message forwarded"));
            }
            Action::Vote { chat, id, options } => {
                let msg = self.message(&chat, &id)?;
                let secret = self.poll_secret(&chat, &id)?;
                let (to, creator) = self.people_of(&chat, &msg)?;
                client.polls().vote_raw(to, &id, &creator, &secret, &options).await.map_err(|e| anyhow!(tf!("Voto non inviato: {e}", "Vote not sent: {e}")))?;
                store.vote(account, &chat, &id, ME, &options)?;
            }
            Action::Download { chat, id, auto } => {
                if self.message(&chat, &id)?.once > 0 {
                    bail!(t!("I messaggi da vedere una volta non si possono salvare", "View once messages can't be saved"));
                }
                // Il suono di un adesivo è un file in più: può mancare anche solo quello.
                let original = self.original(&chat, &id)?;
                let audio = original.get_base_message().sticker_message.as_option().and_then(sound_of);
                let sound = audio.and_then(sound_name).map(|name| sound_path(&self.hub, account, &name)).transpose()?.filter(|path| !path.exists());
                if sound.is_none() || self.message(&chat, &id)?.file.is_empty() {
                    let raw = |id: &str| self.original(&chat, id).map(|m| m.encode_to_vec());
                    let before = raw(&id)?;
                    let mut path = self.download(&chat, &id, "", !auto).await?;
                    // Nel frattempo può essere arrivata la copia in HD.
                    if raw(&id)? != before {
                        path = self.download(&chat, &id, "", !auto).await.unwrap_or(path);
                    }
                    store.set_file(account, &chat, &id, &path.to_string_lossy())?;
                }
                if let (Some(audio), Some(path)) = (audio, sound) {
                    self.fetch(audio, &path).await?;
                    self.hub.changed();
                }
            }
            Action::LinkPicture { chat, id } => {
                let original = self.original(&chat, &id)?;
                let text = original.get_base_message().extended_text_message.as_option().context(t!("nessun collegamento", "no link"))?;
                let missing = t!("anteprima incompleta", "incomplete preview");
                let params = DownloadParams::encrypted(
                    text.thumbnail_direct_path.clone().context(missing)?,
                    text.media_key.as_deref().context(missing)?,
                    text.thumbnail_sha256.as_deref().context(missing)?,
                    text.thumbnail_enc_sha256.as_deref().context(missing)?,
                    0,
                    MediaType::LinkThumbnail,
                )?;
                let path = link_path(&self.hub, account, &id)?;
                let partial = path.with_extension("part");
                let file = std::fs::File::create(&partial)?;
                if let Err(e) = client.download_to_writer(&params, file, DownloadLimits::new(MAX_THUMB, MAX_THUMB)).await {
                    let _ = std::fs::remove_file(&partial);
                    bail!(tf!("anteprima del collegamento: {e}", "link preview: {e}"));
                }
                std::fs::rename(&partial, &path)?;
                self.hub.changed();
            }
            Action::ViewOnce { chat, id } => {
                let msg = self.message(&chat, &id)?;
                if msg.once != once::SEALED {
                    bail!(t!("Questo messaggio è già stato aperto", "This message was already opened"));
                }
                let path = self.download(&chat, &id, ONCE_PREFIX, false).await?;
                // Si apre una volta sola: meglio non consumarla se il video non si potrebbe vedere.
                if msg.kind == Kind::Video && !crate::film::readable(std::path::Path::new(&path)) {
                    let _ = std::fs::remove_file(&path);
                    bail!(t!("Piuma non sa leggere questo video: aprilo dal telefono", "Piuma can't read this video: open it on your phone"));
                }
                store.spend(account, &chat, &id)?;
                self.hub.notify(Notice::ShowOnce { path, kind: msg.kind });
                let (to, sender) = self.people_of(&chat, &msg)?;
                let author = is_group(&to).then_some(&sender);
                client.mark_as_played(&to, author, &[&id]).await?;
            }
            Action::Picture { chat, large } => {
                let to = jid(&chat)?;
                let target = if is_group(&to) { ProfilePictureTarget::Group(&to) } else { ProfilePictureTarget::Contact(&to) };
                let request = ProfilePictureRequest::new(target, if large { ProfilePictureType::Full } else { ProfilePictureType::Preview });
                if let ProfilePictureLookup::Found(picture) = client.pictures().lookup(request).await? {
                    let path = if large { portrait_path(&self.hub, account, &chat)? } else { picture_path(&self.hub, account, &chat)? };
                    tokio::task::spawn_blocking(move || fetch(&picture.url, &path)).await??;
                }
            }

            Action::Open { chat } => {
                self.hub.watch(account, &chat);
                crate::whatsapp::follow(&self.hub, client, account).await;
            }
            Action::Read { chat } => {
                let unread = store.unread_messages(account, &chat)?;
                let marked = store.chat(account, &chat).is_some_and(|c| c.unread < 0);
                store.set_unread(account, &chat, 0)?;
                self.hub.changed();
                let to = jid(&chat)?;
                // Nei gruppi la conferma va divisa per mittente.
                let mut senders: Vec<&String> = unread.iter().map(|(_, sender)| sender).collect();
                senders.sort();
                senders.dedup();
                for sender in senders {
                    let ids: Vec<&str> = unread.iter().filter(|(_, s)| s == sender).map(|(id, _)| id.as_str()).collect();
                    let author = if is_group(&to) { Some(jid(sender)?) } else { None };
                    client.mark_as_read(&to, author.as_ref(), &ids).await?;
                }
                // Il segno messo a mano si toglie anche dal telefono.
                if marked {
                    client.chat_actions().mark_chat_as_read(&to, true, self.range(&chat)?).await?;
                }
            }
            Action::MarkUnread { chat } => {
                store.set_unread(account, &chat, -1)?;
                self.hub.changed();
                client.chat_actions().mark_chat_as_read(&jid(&chat)?, false, self.range(&chat)?).await?;
            }
            Action::Typing { chat, on } => {
                let to = jid(&chat)?;
                if on {
                    client.chatstate().send_composing(&to).await?;
                } else {
                    client.chatstate().send_paused(&to).await?;
                }
                return Ok(());
            }
            Action::Archive { chat, on } => {
                let to = jid(&chat)?;
                if on {
                    client.chat_actions().archive_chat(&to, None).await?;
                } else {
                    client.chat_actions().unarchive_chat(&to, None).await?;
                }
                store.set_archived(account, &chat, on)?;
            }
            // Solo in Piuma: WhatsApp ne concede tre, qui non c'è un limite.
            Action::PinChat { chat, on } => store.set_pinned(account, &chat, on)?,
            Action::Mute { chat, hours } => {
                let to = jid(&chat)?;
                let until = match hours {
                    None => {
                        client.chat_actions().mute_chat(&to).await?;
                        -1
                    }
                    Some(0) => {
                        client.chat_actions().unmute_chat(&to).await?;
                        0
                    }
                    Some(hours) => {
                        let until = (now() + hours * 3600) * 1000;
                        client.chat_actions().mute_chat_until(&to, until).await?;
                        until
                    }
                };
                store.set_muted(account, &chat, until)?;
            }
            Action::Clear { chat } => {
                client.chat_actions().clear_chat_with_options(&jid(&chat)?, Default::default(), None).await?;
                store.clear_chat(account, &chat, false)?;
            }
            Action::DeleteChat { chat } => {
                client.chat_actions().delete_chat(&jid(&chat)?, false, None).await?;
                store.clear_chat(account, &chat, true)?;
            }
            Action::Call { chat, video, link, agent } => {
                let done = crate::calls::dial(&self.hub, client, account, &chat, video, link, agent).await;
                *self.hub.calls.trouble() = done.as_ref().err().map(|e| format!("{e:#}"));
                done?;
            }
            Action::Answer { camera, agent } => {
                let done = crate::calls::answer(&self.hub, client, camera, agent).await;
                *self.hub.calls.trouble() = done.as_ref().err().map(|e| format!("{e:#}"));
                done?;
            }
            Action::Agent { on } => {
                if !on {
                    crate::permission::ask(crate::devices::Kind::Microphone).await?;
                }
                self.hub.calls.hand(on);
                self.hub.changed();
            }
            Action::Asked { .. } => bail!("si apre prima di arrivare qui"),
            Action::Respond { .. } | Action::AcceptFiles { .. } => bail!("riguarda solo Tacitus"),
            Action::Camera { on } => crate::calls::look(&self.hub, on).await?,
            Action::Share { .. } => bail!(t!("lo schermo si può condividere solo nelle chiamate Tacitus", "the screen can only be shared in Tacitus calls")),
            Action::OtherCamera => crate::calls::change_camera(&self.hub).await?,
            Action::HangUp => crate::calls::hang_up(&self.hub, client).await?,
            Action::Microphone { on } => crate::calls::mute(&self.hub, !on).await?,
            Action::Block { chat, on } => {
                let to = jid(&chat)?;
                if on {
                    client.blocking().block(&to).await?;
                } else {
                    client.blocking().unblock(&to).await?;
                }
                self.hub.update_live(account, &chat, |live| live.blocked = on);
                self.done(if on { t!("Contatto bloccato", "Contact blocked") } else { t!("Contatto sbloccato", "Contact unblocked") });
            }
            Action::Ephemeral { chat, seconds } => {
                let to = jid(&chat)?;
                if is_group(&to) {
                    client.groups().set_ephemeral(to, seconds).await?;
                } else {
                    let mut protocol = wa::message::ProtocolMessage::default();
                    protocol.r#type = Some(wa::message::protocol_message::Type::EphemeralSetting);
                    protocol.ephemeral_expiration = Some(seconds);
                    let mut message = wa::Message::default();
                    message.protocol_message = MessageField::some(protocol);
                    client.send(SendRequest::new(&to, message)).await?;
                }
                store.set_ephemeral(account, &chat, seconds)?;
            }
            Action::NewChat { phone } => {
                let digits: String = phone.chars().filter(char::is_ascii_digit).collect();
                if digits.len() < 7 {
                    bail!(t!("Scrivi il numero completo di prefisso, per esempio +39 333 1234567", "Write the full number with the country code, for example +39 333 1234567"));
                }
                let found = client.contacts().is_on_whatsapp(&[jid(&format!("{digits}@s.whatsapp.net"))?]).await?;
                let contact = found.first().filter(|c| c.is_registered).context(t!("Questo numero non è su WhatsApp", "This number isn't on WhatsApp"))?;
                let chat = phone_first(contact.pn_jid.as_ref().unwrap_or(&contact.jid), None);
                store.batch(|c| store::put_chat(c, account, &chat, None, now(), None))?;
                self.hub.notify(Notice::Open { account: account.into(), chat });
            }

            Action::Info { chat } => self.info(&chat).await?,
            Action::CreateGroup { name, people } => {
                let participants = jids(&people)?.into_iter().map(GroupParticipantOptions::new).collect();
                let options = GroupCreateOptions::builder().subject(name.as_str()).participants(participants).build();
                let group = client.groups().create_group(options).await?.metadata;
                let chat = group.id.to_string();
                store.batch(|c| store::put_chat(c, account, &chat, Some(&name), now(), None))?;
                self.hub.notify(Notice::Open { account: account.into(), chat });
            }
            Action::SaveContact { chat, first, last } => {
                let known = store.chat(account, &chat).is_some();
                let mut to = jid(&chat)?;
                if !known {
                    // Il numero scritto a mano può differire da quello vero, per esempio in Brasile o Messico.
                    let found = client.contacts().is_on_whatsapp(&[to]).await?;
                    let contact = found.first().filter(|c| c.is_registered).context(t!("Questo numero non è su WhatsApp", "This number isn't on WhatsApp"))?;
                    to = contact.pn_jid.as_ref().unwrap_or(&contact.jid).to_non_ad();
                }
                let (full, chat) = (format!("{first} {last}").trim().to_string(), to.to_string());
                client.chat_actions().save_contact(&to, Some(full.clone()), Some(first), true).await?;
                store.put_name(account, &chat, &full, 2)?;
                if !known {
                    store.batch(|c| store::put_chat(c, account, &chat, None, now(), None))?;
                    self.hub.notify(Notice::Open { account: account.into(), chat });
                }
                self.done(&tf!("{full} è tra i contatti", "{full} is in your contacts"));
            }
            Action::Rename { chat, name } => {
                client.groups().set_subject(jid(&chat)?, GroupSubject::new(name.as_str())?).await?;
                store.batch(|c| {
                    store::put_name(c, account, &chat, &name, 2)?;
                    store::put_chat(c, account, &chat, Some(&name), 0, None)
                })?;
            }
            Action::Describe { chat, text } => {
                let text = text.trim();
                let description = if text.is_empty() { None } else { Some(GroupDescription::new(text)?) };
                client.groups().set_description(jid(&chat)?, description, PreviousDescription::Resolve).await?;
                self.info(&chat).await?;
            }
            Action::AddMembers { chat, people } => {
                client.groups().add_participants(jid(&chat)?, &jids(&people)?).await?;
                self.info(&chat).await?;
            }
            Action::RemoveMember { chat, id } => {
                client.groups().remove_participants(jid(&chat)?, &[jid(&id)?]).await?;
                self.info(&chat).await?;
            }
            Action::SetAdmin { chat, id, on } => {
                let people = [jid(&id)?];
                if on {
                    client.groups().promote_participants(jid(&chat)?, &people).await?;
                } else {
                    client.groups().demote_participants(jid(&chat)?, &people).await?;
                }
                self.info(&chat).await?;
            }
            Action::OnlyAdminsWrite { chat, on } => {
                client.groups().set_announce(jid(&chat)?, on).await?;
                self.info(&chat).await?;
            }
            Action::OnlyAdminsEdit { chat, on } => {
                client.groups().set_locked(jid(&chat)?, on).await?;
                self.info(&chat).await?;
            }
            Action::InviteLink { chat, reset } => {
                let link = client.groups().get_invite_link(jid(&chat)?, reset).await?;
                self.hub.update_live(account, &chat, |live| live.group.get_or_insert_default().invite = link);
            }
            Action::Join { link } => {
                let code = link.trim().trim_end_matches('/').rsplit('/').next().unwrap_or_default();
                let code = code.split('?').next().unwrap_or_default();
                if code.len() < 10 {
                    bail!(t!("Incolla il link completo di invito al gruppo", "Paste the full group invite link"));
                }
                client.groups().join_with_invite_code(code).await?;
                self.done(t!("Richiesta di ingresso inviata", "Request to join sent"));
                self.group_names().await?;
            }
            Action::JoinSubgroup { community, chat } => {
                match client.community().join_subgroup(jid(&community)?, jid(&chat)?).await {
                    Ok(_) => {
                        self.group_names().await?;
                        store.batch(|c| store::put_chat(c, account, &chat, None, now(), None))?;
                        self.hub.notify(Notice::Open { account: account.into(), chat });
                    }
                    Err(CommunityError::MembershipApprovalRequired(_)) => self.done(t!("Richiesta inviata: ora tocca agli amministratori", "Request sent: now it's up to the admins")),
                    Err(e) => return Err(e.into()),
                }
            }
            Action::Gallery { .. } => {}
            Action::Leave { chat } => {
                client.groups().leave(jid(&chat)?).await?;
                store.set_archived(account, &chat, true)?;
                self.done(t!("Hai lasciato il gruppo", "You left the group"));
            }

            Action::StatusText { text } => {
                let font = wa::message::extended_text_message::FontType::System;
                let audience = self.status_audience()?;
                let sent = client.status().send_text(&text, 0xFF1F_5F4A, font, &audience, StatusSendOptions::default()).await?;
                self.own_status(sent.message_id.as_str(), Kind::Text, &text, "")?;
            }
            Action::StatusFile { path, caption } => {
                let path = self.moving(path).await?;
                let message = self.upload(&path, &caption, false).await?;
                let Some(Content::Message(msg)) = interpret(&message) else { bail!(t!("file non adatto a uno stato", "file not suitable for a status")) };
                if !matches!(msg.kind, Kind::Image | Kind::Video | Kind::Gif) {
                    bail!(t!("Uno stato può contenere una foto o un video", "A status can hold a photo or a video"));
                }
                let audience = self.status_audience()?;
                let sent = client.status().send_raw(message, &audience, StatusSendOptions::default()).await?;
                self.own_status(sent.message_id.as_str(), msg.kind, &caption, &path.to_string_lossy())?;
            }
            Action::Channels => {
                let channels = client.newsletter().list_subscribed().await?;
                store.batch(|c| {
                    for channel in &channels {
                        store::put_chat(c, account, &channel.jid.to_string(), Some(&channel.name), 1, None)?;
                    }
                    Ok(())
                })?;
            }
            Action::LeaveChannel { chat } => {
                client.newsletter().leave(&jid(&chat)?).await?;
                store.clear_chat(account, &chat, true)?;
            }
            // Esistono solo su Telegram.
            Action::Reactors { .. } | Action::ReadTime { .. } | Action::Ads { .. } | Action::FilmAds { .. } | Action::Find { .. } | Action::Follow { .. } | Action::AdView { .. } | Action::AdClick { .. } | Action::AdReport { .. } => {}
            Action::ShowOnline { on } => {
                if on {
                    client.presence().set_available().await?;
                    crate::whatsapp::follow(&self.hub, client, account).await;
                } else {
                    client.presence().set_unavailable().await?;
                    self.hub.forget_online(account);
                }
            }
            Action::ProfileName { name } => {
                let outcome = client.profile().set_push_name(&name).await?;
                // Il cambio di nome annuncia la presenza: chi non vuole apparire in linea torna subito fuori linea.
                if store.setting("show_online").as_deref() != Some("1") {
                    client.presence().set_unavailable().await?;
                }
                self.done(match outcome {
                    PushNameOutcome::Synced => t!("Nome aggiornato", "Name updated"),
                    _ => t!("Nome aggiornato qui; il telefono lo riceverà più tardi", "Name updated here; your phone will get it later"),
                });
            }
            Action::ProfileAbout { text } => {
                client.profile().set_status_text(&text).await?;
                self.done(t!("Informazioni aggiornate", "About text updated"));
            }
            Action::ProfilePhoto { path: None } => {
                client.profile().remove_profile_picture().await?;
                self.done(t!("Foto tolta", "Photo removed"));
            }
            Action::ProfilePhoto { path: Some(path) } => {
                let photo = tokio::task::spawn_blocking(move || square_jpeg(&path)).await??;
                client.profile().set_profile_picture(photo).await?;
                self.done(t!("Foto aggiornata", "Photo updated"));
            }
            Action::Logout => {
                let report = client.logout().await;
                if !matches!(report.deregistration, DeregistrationOutcome::Confirmed) {
                    self.hub.notify(Notice::Failed(
                        t!("WhatsApp non ha confermato lo scollegamento. Controlla sul telefono in Dispositivi collegati", "WhatsApp didn't confirm the disconnection. Check Linked devices on your phone").into(),
                    ));
                }
                self.hub.set_status(account, Status::LoggedOut);
            }
        }
        self.hub.changed();
        Ok(())
    }

    fn poll_secret(&self, chat: &str, id: &str) -> Result<Vec<u8>> {
        let original = self.original(chat, id)?;
        original
            .message_context_info
            .as_option()
            .and_then(|context| context.message_secret.as_ref())
            .map(|secret| secret.to_vec())
            .context(t!("Questo sondaggio è troppo vecchio per votare da qui", "This poll is too old to vote from here"))
    }

    /// WhatsApp consegna uno stato alle persone in rubrica.
    fn status_audience(&self) -> Result<Vec<Jid>> {
        let people = self.hub.store.people(&self.account, "", 5000)?;
        if people.is_empty() {
            bail!(t!("La rubrica non è ancora arrivata dal telefono", "Contacts haven't arrived from your phone yet"));
        }
        people.iter().map(|(id, _)| jid(id)).collect()
    }

    fn own_status(&self, id: &str, kind: Kind, text: &str, file: &str) -> Result<()> {
        let msg = Msg {
            id: id.into(),
            ts: now(),
            from_me: true,
            sender: ME.into(),
            text: text.into(),
            kind,
            file: file.into(),
            status: delivery::SENT,
            ..Default::default()
        };
        self.hub.store.put_message(&self.account, STATUS_CHAT, &msg, false)
    }

    async fn group_names(&self) -> Result<()> {
        let groups = self.client.groups().list_participating().await?;
        store_groups(&self.hub, &self.account, &groups)
    }

    /// I gruppi della community: quelli in cui sei e quelli in cui puoi entrare.
    async fn subgroups(&self, parent: &Jid) -> Result<Vec<Subgroup>> {
        let mine: HashSet<String> =
            self.client.groups().list_participating().await?.into_iter().map(|g| g.id.to_string()).collect();
        let mut found: Vec<Subgroup> = self
            .client
            .community()
            .get_subgroups(parent)
            .await?
            .into_iter()
            .map(|g| Subgroup {
                joined: mine.contains(&g.id.to_string()),
                id: g.id.to_string(),
                name: g.subject,
                people: g.participant_count,
                announcements: g.is_default_sub_group,
            })
            .filter(|g| g.joined || !g.name.is_empty())
            .collect();
        found.sort_by_key(|g| (!g.announcements, !g.joined, g.name.to_lowercase()));
        Ok(found)
    }

    async fn info(&self, chat: &str) -> Result<()> {
        let to = jid(chat)?;
        if !is_group(&to) {
            let blocked = self.client.blocking().is_blocked(&to).await.unwrap_or(false);
            let info = self.client.contacts().get_user_info(std::slice::from_ref(&to)).await?;
            let about = info.into_values().next().and_then(|i| i.status).unwrap_or_default();
            self.hub.update_live(&self.account, chat, |live| {
                live.blocked = blocked;
                live.about = about;
            });
            return Ok(());
        }
        let group = self.client.groups().fetch_metadata(&to).await?;
        let (pn, lid) = (self.client.pn().map(|j| j.to_non_ad()), self.client.lid().map(|j| j.to_non_ad()));
        let mut members: Vec<Member> = group
            .participants
            .iter()
            .map(|p| {
                let id = self.hub.store.canonical(&self.account, &phone_first(&p.jid, p.phone_number.as_ref()));
                let me = Some(&p.jid) == lid.as_ref() || Some(&p.jid) == pn.as_ref() || p.phone_number.as_ref() == pn.as_ref() && pn.is_some();
                Member {
                    online: false,
                    name: if me { t!("Tu", "You").into() } else { self.hub.store.name(&self.account, &id) },
                    admin: !matches!(p.participant_type, ParticipantType::Member),
                    address: p.jid.to_non_ad().to_string(),
                    id,
                    me,
                }
            })
            .collect();
        members.sort_by_key(|m| (!m.me, !m.admin, m.name.to_lowercase()));
        let info = GroupInfo {
            description: group.description.unwrap_or_default(),
            i_am_admin: members.iter().any(|m| m.me && m.admin),
            only_admins_write: group.is_announcement,
            only_admins_edit: group.is_locked,
            invite: String::new(),
            total: members.len(),
            subgroups: Vec::new(),
            members,
        };
        self.hub.update_live(&self.account, chat, |live| {
            let old = live.group.take().unwrap_or_default();
            live.group = Some(GroupInfo { invite: old.invite, subgroups: old.subgroups, ..info });
        });
        // La community arriva dopo, e se non arriva il resto del pannello funziona lo stesso.
        if let Some(parent) = &group.parent_group_jid {
            let role = if group.is_default_sub_group { store::role::ANNOUNCEMENTS } else { store::role::PLAIN };
            self.hub.store.set_role(&self.account, chat, role, &parent.to_string())?;
            let found = self.subgroups(parent).await?;
            self.hub.update_live(&self.account, chat, |live| live.group.get_or_insert_default().subgroups = found);
        }
        Ok(())
    }

    /// Chiede al telefono di caricare di nuovo un file scaduto.
    async fn ask_phone(&self, chat: &str, id: &str, item: &dyn Downloadable) -> Result<DownloadParams> {
        let msg = self.message(chat, id)?;
        let (to, sender) = self.people_of(chat, &msg)?;
        let missing = t!("Il file non è più disponibile", "The file is no longer available");
        let key = item.media_key().context(missing)?;
        let target = MessageRef::new(&to, MessageId::new(id)?, Some(&sender), msg.from_me)?;
        let request = MediaReuploadRequest { target, media_key: key.try_into().context(missing)? };
        match self.client.media_reupload().request(&request).await {
            Ok(MediaRetryResult::Success { direct_path, .. }) => {
                let hash = item.file_sha256().context(missing)?;
                Ok(DownloadParams::reupload(direct_path, key, hash, item.file_length().unwrap_or(0), item.app_info())?)
            }
            Ok(_) => bail!(t!("Neanche il telefono ha più questo file", "Your phone no longer has this file either")),
            Err(e) => {
                eprintln!("richiesta al telefono: {e}");
                bail!(t!("Il telefono non risponde. Tienilo acceso e in rete, poi riprova", "Your phone isn't answering. Keep it on and connected, then try again"))
            }
        }
    }

    async fn download(&self, chat: &str, id: &str, prefix: &str, ask_phone: bool) -> Result<PathBuf> {
        let original = self.original(chat, id)?;
        let message = original.get_base_message();
        let mut gif = "";
        let (item, extension): (&dyn Downloadable, String) = if let Some(m) = message.image_message.as_option() {
            (m, "jpg".into())
        } else if let Some(m) = message.video_message.as_option().filter(|m| m.gif_playback.unwrap_or(false)) {
            gif = GIF_PREFIX;
            (m, "mp4".into())
        } else if let Some(m) = message.video_message.as_option().or(message.ptv_message.as_option()) {
            (m, "mp4".into())
        } else if let Some(m) = message.audio_message.as_option() {
            (m, if m.mimetype.as_deref().unwrap_or("").contains("ogg") { "ogg".into() } else { "m4a".into() })
        } else if let Some(m) = message.sticker_message.as_option() {
            (m, "webp".into())
        } else if let Some(m) = message.document_message.as_option() {
            let name = m.file_name.clone().unwrap_or_default();
            (m, Path::new(&name).extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_else(|| "bin".into()))
        } else {
            bail!(t!("Questo messaggio non contiene file", "This message has no file"));
        };
        // La stessa foto può arrivare normale e poi in HD: due file diversi, che non si sovrascrivono.
        let version: String = item.file_sha256().unwrap_or_default().iter().take(4).map(|b| format!("{b:02x}")).collect();
        let version = if version.is_empty() { version } else { format!("-{version}") };
        let path = self.hub.media_dir(&self.account)?.join(format!("{prefix}{gif}{}{version}.{}", safe_name(id), safe_name(&extension)));
        let partial = path.with_extension("part");
        // Direttamente su disco: un video non passa dalla memoria.
        let file = std::fs::File::create(&partial)?;
        let mut result = self.client.download_to_writer(item, file, DownloadLimits::new(MAX_FILE, MAX_FILE)).await.map(drop);
        // Dopo qualche settimana WhatsApp toglie i file dai suoi server: può rimandarli solo il telefono.
        if ask_phone && matches!(result, Err(ClientDownloadError::ReferenceRejected(_))) {
            self.done(t!("Il file non è più sui server di WhatsApp: lo chiedo al telefono", "The file is no longer on WhatsApp's servers: asking your phone"));
            match self.ask_phone(chat, id, item).await {
                Ok(again) => {
                    let file = std::fs::File::create(&partial)?;
                    result = self.client.download_to_writer(&again, file, DownloadLimits::new(MAX_FILE, MAX_FILE)).await.map(drop);
                }
                Err(e) => {
                    let _ = std::fs::remove_file(&partial);
                    return Err(e);
                }
            }
        }
        if let Err(e) = result {
            let _ = std::fs::remove_file(&partial);
            eprintln!("file non scaricato: {e}");
            bail!(match e {
                ClientDownloadError::ReferenceRejected(_) => t!("Il file non è più sui server di WhatsApp", "The file is no longer on WhatsApp's servers"),
                ClientDownloadError::HostsUnreachable(_) => t!("File non scaricato. Controlla la connessione e riprova", "File not downloaded. Check your connection and try again"),
                _ => t!("File non scaricato", "File not downloaded"),
            });
        }
        std::fs::rename(&partial, &path)?;
        Ok(path)
    }
}

/// Registra i gruppi con il loro posto nelle community.
pub fn store_groups(hub: &Hub, account: &str, groups: &[GroupOverview]) -> Result<()> {
    hub.store.batch(|c| {
        for group in groups {
            let id = group.id.to_string();
            let subject = group.subject.as_deref().unwrap_or_default();
            store::put_name(c, account, &id, subject, 2)?;
            store::put_chat(c, account, &id, Some(subject), 0, None)?;
            let (role, parent) = match &group.hierarchy {
                GroupHierarchy::Community => (store::role::COMMUNITY, String::new()),
                GroupHierarchy::Subgroup { parent, kind: SubgroupKind::Announcement } => (store::role::ANNOUNCEMENTS, parent.to_string()),
                GroupHierarchy::Subgroup { parent, .. } => (store::role::PLAIN, parent.to_string()),
                _ => (store::role::PLAIN, String::new()),
            };
            store::put_role(c, account, &id, role, &parent)?;
        }
        Ok(())
    })
}

/// I voti arrivano cifrati: si aprono con il segreto del sondaggio.
#[allow(clippy::too_many_arguments)]
pub async fn receive_vote(
    hub: &Arc<Hub>,
    account: &str,
    client: &Arc<Client>,
    chat: &str,
    id: &str,
    author: &str,
    voter: &Jid,
    payload: &[u8],
    iv: &[u8],
) {
    let worker = Worker { hub: hub.clone(), account: account.into(), client: client.clone() };
    let result = async {
        let poll = hub.store.messages(account, chat, 2000)?.into_iter().find(|m| m.id == id).context(t!("sondaggio assente", "poll missing"))?;
        let secret = worker.poll_secret(chat, id)?;
        let (_, creator) = worker.people_of(chat, &poll)?;
        let ciphertext = PollVoteCiphertext { enc_payload: payload, enc_iv: iv };
        let chosen = client.polls().decrypt_vote_raw(ciphertext, &secret, id, &creator, voter).await?;
        let names: Vec<String> = poll
            .poll
            .iter()
            .filter(|o| chosen.iter().any(|hash| hash.as_slice() == whatsapp_rust::wacore::poll::compute_option_hash(&o.name).as_slice()))
            .map(|o| o.name.clone())
            .collect();
        hub.store.vote(account, chat, id, author, &names)
    }
    .await;
    match result {
        Ok(()) => hub.changed(),
        Err::<(), anyhow::Error>(e) => eprintln!("whatsapp: voto non leggibile: {e:#}"),
    }
}

/// I file da vedere una volta hanno questo prefisso, così all'avvio si cancellano quelli rimasti.
pub const ONCE_PREFIX: &str = "once-";

/// Cancella le foto "visualizza una volta" rimaste aperte se l'app si è chiusa di colpo.
pub fn sweep_once(dir: &std::path::Path) {
    let Ok(accounts) = std::fs::read_dir(dir.join("media")) else { return };
    for account in accounts.flatten() {
        let Ok(files) = std::fs::read_dir(account.path()) else { continue };
        for file in files.flatten() {
            if file.file_name().to_string_lossy().starts_with(ONCE_PREFIX) {
                let _ = std::fs::remove_file(file.path());
            }
        }
    }
}

#[cfg(test)]
mod sweep_tests {
    #[test]
    fn all_avvio_spariscono_solo_i_file_da_vedere_una_volta() {
        let dir = std::env::temp_dir().join(format!("piuma-sweep-{}", std::process::id()));
        let media = dir.join("media/wa-1");
        std::fs::create_dir_all(&media).unwrap();
        for name in ["once-a.jpg", "foto.jpg"] {
            std::fs::write(media.join(name), b"x").unwrap();
        }
        super::sweep_once(&dir);
        assert!(!media.join("once-a.jpg").exists());
        assert!(media.join("foto.jpg").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

const MAX_THUMB: u64 = 5 * 1024 * 1024;

pub fn link_path(hub: &Hub, account: &str, id: &str) -> Result<PathBuf> {
    Ok(hub.media_dir(account)?.join(format!("link-{}.jpg", safe_name(id))))
}

pub fn picture_path(hub: &Hub, account: &str, chat: &str) -> Result<PathBuf> {
    Ok(hub.media_dir(account)?.join(format!("avatar-{}.jpg", safe_name(chat))))
}

/// La stessa foto, grande.
pub fn portrait_path(hub: &Hub, account: &str, chat: &str) -> Result<PathBuf> {
    Ok(hub.media_dir(account)?.join(format!("ritratto-{}.jpg", safe_name(chat))))
}

pub fn sticker_path(hub: &Hub, account: &str, hash: &str) -> Result<PathBuf> {
    Ok(hub.media_dir(account)?.join(format!("adesivo-{}.webp", safe_name(hash))))
}

pub fn sound_path(hub: &Hub, account: &str, name: &str) -> Result<PathBuf> {
    Ok(hub.media_dir(account)?.join(sound_file(name)))
}

pub fn sound_file(name: &str) -> String {
    format!("suono-{}.ogg", safe_name(name))
}

pub fn fetch(url: &str, path: &Path) -> Result<()> {
    if !url.starts_with("https://") {
        bail!(t!("indirizzo della foto non sicuro", "unsafe photo address"));
    }
    let bytes = ureq::get(url).call()?.body_mut().with_config().limit(5 * 1024 * 1024).read_to_vec()?;
    std::fs::write(path, bytes)?;
    Ok(())
}

/// Trasforma una foto o un video in "da vedere una volta".
fn seal(mut message: wa::Message) -> Result<wa::Message> {
    if let Some(image) = message.image_message.as_option_mut() {
        image.view_once = Some(true);
        image.jpeg_thumbnail = None;
    } else if let Some(video) = message.video_message.as_option_mut() {
        video.view_once = Some(true);
        video.jpeg_thumbnail = None;
    } else {
        bail!(t!("Si possono inviare così solo foto e video", "Only photos and videos can be sent this way"));
    }
    let mut wrapper = wa::message::FutureProofMessage::default();
    wrapper.message = MessageField::some(message);
    let mut sealed = wa::Message::default();
    sealed.view_once_message_v2 = MessageField::some(wrapper);
    Ok(sealed)
}

/// Solo caratteri innocui: gli identificativi arrivano dalla rete e finiscono in un percorso.
pub fn safe_name(name: &str) -> String {
    name.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').take(80).collect()
}

/// I video che cominciano così sono GIF: girano da soli e senza suono.
const GIF_PREFIX: &str = "gif-";

fn is_gif(path: &Path) -> bool {
    path.file_name().is_some_and(|n| n.to_string_lossy().starts_with(GIF_PREFIX))
}

/// Miniatura JPEG di un video, che chi lo riceve vede prima di scaricarlo.
fn poster(path: &Path) -> Option<Vec<u8>> {
    let frame = crate::clip::still(path)?;
    let bytes = frame.pixels().iter().flat_map(|p| [p.r(), p.g(), p.b()]).collect();
    let image = image::RgbImage::from_raw(frame.width() as u32, frame.height() as u32, bytes)?;
    let mut out = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(image).thumbnail(100, 100).write_to(&mut out, image::ImageFormat::Jpeg).ok()?;
    Some(out.into_inner())
}

pub fn kind_of(extension: &str) -> Kind {
    match extension {
        "jpg" | "jpeg" | "png" | "webp" => Kind::Image,
        "mp4" | "mov" | "m4v" | "gif" => Kind::Video,
        "mp3" | "m4a" | "aac" | "ogg" | "opus" => Kind::Audio,
        _ => Kind::Document,
    }
}

pub fn mime(extension: &str) -> &'static str {
    match extension {
        "mp4" | "m4v" => "video/mp4",
        "mov" => "video/quicktime",
        "mp3" => "audio/mpeg",
        "m4a" | "aac" => "audio/mp4",
        "ogg" | "opus" => "audio/ogg; codecs=opus",
        "pdf" => "application/pdf",
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "txt" => "text/plain",
        "zip" => "application/zip",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        _ => "application/octet-stream",
    }
}

fn jpeg(image: &image::DynamicImage, quality: u8) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, quality).encode_image(&image.to_rgb8())?;
    Ok(bytes)
}

fn prepare_image(path: &Path, data: Vec<u8>) -> Result<(Vec<u8>, Vec<u8>)> {
    let format = image::guess_format(&data).context(t!("immagine non riconosciuta", "image not recognised"))?;
    let image = image::load_from_memory_with_format(&data, format).with_context(|| tf!("immagine non leggibile: {}", "couldn't read the image: {}", path.display()))?;
    let thumb = jpeg(&image.thumbnail(96, 96), 60)?;
    let data = if format == image::ImageFormat::Jpeg { data } else { jpeg(&image, 90)? };
    Ok((data, thumb))
}

fn square_jpeg(path: &Path) -> Result<Vec<u8>> {
    let image = image::open(path).context(t!("immagine non leggibile", "couldn't read the image"))?;
    jpeg(&image.resize_to_fill(640, 640, image::imageops::FilterType::Triangle), 85)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "usa la rete"]
    fn le_foto_si_scaricano_in_https() {
        let path = std::env::temp_dir().join(format!("piuma-rete-{}", std::process::id()));
        fetch("https://example.com/", &path).unwrap();
        assert!(std::fs::metadata(&path).unwrap().len() > 0);
        std::fs::remove_file(path).unwrap();
    }


    #[test]
    fn i_nomi_dei_file_non_escono_dalla_cartella() {
        assert_eq!(safe_name("../../etc/passwd"), "etcpasswd");
        assert_eq!(safe_name("3EB0A1"), "3EB0A1");
    }

    #[test]
    fn una_foto_da_vedere_una_volta_viene_sigillata() {
        let mut photo = wa::Message::default();
        photo.image_message = MessageField::some(wa::message::ImageMessage::default());
        let sealed = seal(photo).unwrap();
        assert!(sealed.is_view_once());
        assert!(matches!(interpret(&sealed), Some(Content::Message(m)) if m.once == once::SEALED && m.kind == Kind::Image));
        assert!(seal(wa::Message::text("no")).is_err());
    }

    #[test]
    fn una_foto_png_diventa_jpeg_con_miniatura() {
        let mut png = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgba8(300, 200).write_to(&mut png, image::ImageFormat::Png).unwrap();
        let (data, thumb) = prepare_image(Path::new("a.png"), png.into_inner()).unwrap();
        assert_eq!(image::guess_format(&data).unwrap(), image::ImageFormat::Jpeg);
        assert!(thumb.len() < 5000);
    }
}
