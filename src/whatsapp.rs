//! WhatsApp: collegamento e ricezione. Le azioni dell'utente stanno in `actions`.

use std::sync::Arc;

use anyhow::{Context, Result};
use tokio::sync::mpsc;
use std::collections::HashMap;

use base64::Engine;
use base64::prelude::BASE64_STANDARD as BASE64;
use whatsapp_rust::{AppStateResyncMode, PresencePolicy, WAPatchName};
use whatsapp_rust::prelude::*;
use whatsapp_rust::types::events::UnavailableType;
use whatsapp_rust::types::presence::{ChatActivity, PresenceStatus, ReceiptType};

use crate::actions::{self, Action};
use crate::hub::{Hub, Status};
use crate::pulse;
use crate::queue;
use crate::store::{self, Kind, ME, Msg, PollOption, STATUS_CHAT, delivery, once};

pub async fn run(hub: Arc<Hub>, account: String, actions: mpsc::UnboundedReceiver<Action>) {
    hub.set_status(&account, Status::Connecting);
    if let Err(e) = connect(hub.clone(), account.clone(), actions).await {
        hub.set_status(&account, Status::Error(format!("{e:#}")));
    }
}

async fn connect(hub: Arc<Hub>, account: String, actions: mpsc::UnboundedReceiver<Action>) -> Result<()> {
    let path = hub.dir.join(format!("{account}.db"));
    let backend = SqliteStore::open(path.to_str().context(t!("percorso non valido", "invalid path"))?).await?;
    let events = (hub.clone(), account.clone());
    let bot = Bot::builder()
        .with_backend(backend)
        // Lo stato "online" lo decide l'utente nelle impostazioni.
        .with_presence_policy(PresencePolicy::Manual)
        .on_event(move |event, client| {
            let (hub, account) = events.clone();
            async move { handle(&hub, &account, &event, client).await }
        })
        .build()
        .await?;
    let worker = tokio::spawn(actions::run(hub.clone(), account.clone(), bot.client(), actions));
    let revival = tokio::spawn(revive(hub.clone(), account.clone(), bot.client()));
    let reason = bot.run().await;
    worker.abort();
    revival.abort();
    if !matches!(hub.status(&account), Some(Status::Error(_) | Status::LoggedOut)) {
        hub.set_status(&account, Status::Error(tf!("Collegamento chiuso: {reason:?}", "Connection closed: {reason:?}")));
    }
    Ok(())
}

/// La libreria si ricollega da sola, ma aspetta sempre di più, fino a un quarto d'ora, e mentre il computer dorme
/// quell'attesa non scorre. Qui la si interrompe quando la rete c'è.
async fn revive(hub: Arc<Hub>, account: String, client: Arc<Client>) {
    const PATIENCE: std::time::Duration = std::time::Duration::from_secs(45);
    let mut pulse = pulse::listen();
    let mut down = false;
    loop {
        tokio::select! {
            beat = pulse.changed() => if beat.is_err() { return },
            _ = tokio::time::sleep(PATIENCE) => {
                // Un giro intero scollegati: un tentativo appena partito non va interrotto.
                let before = std::mem::replace(&mut down, matches!(hub.status(&account), Some(Status::Connecting)));
                if !(before && down && pulse::online()) {
                    continue;
                }
            }
        }
        down = false;
        // Mentre si inquadra il codice QR non c'è niente da ricollegare.
        if matches!(hub.status(&account), Some(Status::Online | Status::Connecting | Status::Syncing(_))) {
            client.reconnect_immediately().await;
        }
    }
}

async fn handle(hub: &Arc<Hub>, account: &str, event: &Event, client: Arc<Client>) {
    match event {
        Event::PairingQrCode(qr) => hub.set_status(account, Status::Qr(qr.code.to_string())),
        Event::PairSuccess(_) => hub.set_status(account, Status::Syncing(t!("Collegato, scarico le chat…", "Connected, downloading chats…").into())),
        Event::PairError(_) => hub.set_status(account, Status::Error(t!("Abbinamento non riuscito", "Pairing failed").into())),
        Event::PairingQrCodesExhausted(_) => hub.set_status(account, Status::Error(t!("Il codice QR è scaduto", "The QR code expired").into())),
        Event::LoggedOut(_) => hub.set_status(account, Status::LoggedOut),
        Event::TemporaryBan(_) => {
            hub.set_status(account, Status::Error(t!("WhatsApp ha sospeso temporaneamente l'account", "WhatsApp temporarily suspended the account").into()))
        }
        Event::ClientOutdated(_) => {
            hub.set_status(account, Status::Error(t!("Piuma va aggiornata: WhatsApp non accetta più questa versione", "Piuma needs an update: WhatsApp no longer accepts this version").into()))
        }
        Event::Connected(_) => {
            hub.set_status(account, Status::Online);
            queue::renew(hub, account);
            if let Some(me) = client.pn() {
                hub.save(account, hub.store.set_setting(&format!("me {account}"), &me.to_non_ad().to_string()));
            }
            // Se la persona vuole mostrarsi in linea lo dice la finestra, quando è davanti: vedi `App::presence`.
            hub.forget_online(account);
            learn_people(hub, account);
            mark_gifs(hub, account);
            merge_copies(hub, account);
            load_group_names(hub, account, &client).await;
            learn_people(hub, account);
            load_favorites(hub.clone(), account.to_string(), client.clone());
        }
        // Non copre un errore già mostrato, per esempio "account scollegato".
        Event::Disconnected(_) if !matches!(hub.status(account), Some(Status::Error(_) | Status::LoggedOut)) => {
            hub.set_status(account, Status::Connecting)
        }
        Event::Messages(batch) => {
            let mut incoming = Vec::new();
            let mut votes = Vec::new();
            let mut reacted = Vec::new();
            let mut better = Vec::new();
            let saved = hub.store.batch(|c| {
                for item in batch.iter() {
                    let source = &item.info.source;
                    let chat = store::canonical(c, account, &chat_id(source));
                    if !is_visible(&chat) {
                        continue;
                    }
                    let sender = store::canonical(c, account, &phone_first(&source.sender, source.sender_alt.as_ref()));
                    if !source.is_from_me {
                        store::put_name(c, account, &sender, &item.info.push_name, 1)?;
                    }
                    let author = if source.is_from_me { ME } else { &sender };
                    match interpret(&item.message) {
                        Some(Content::Message(mut msg)) => {
                            msg.id = item.info.id.to_string();
                            msg.ts = item.info.timestamp.as_secs();
                            msg.from_me = source.is_from_me;
                            msg.sender = sender;
                            msg.status = delivery::SENT;
                            msg.quote_id = store::whole(c, account, &chat, &msg.quote_id);
                            // Della seconda copia di una foto non si avvisa: l'ha già fatto la prima.
                            if let Some((parent, true)) = &msg.copy_of {
                                better.push((chat.clone(), parent.clone()));
                            }
                            if !msg.from_me && msg.copy_of.is_none() {
                                incoming.push((chat.clone(), msg.id.clone(), msg.ts, msg.sender.clone(), msg.summary()));
                            }
                            store::put_message(c, account, &chat, &msg, true)?;
                        }
                        Some(Content::Edit { id, text }) => store::edit(c, account, &chat, &store::whole(c, account, &chat, &id), &text)?,
                        Some(Content::Revoke { id }) => store::mark_deleted(c, account, &chat, &store::whole(c, account, &chat, &id))?,
                        Some(Content::Reaction { id, emoji }) => {
                            let id = store::whole(c, account, &chat, &id);
                            if store::react(c, account, &chat, &id, author, &emoji)? && !source.is_from_me {
                                reacted.push((chat, id, item.info.timestamp.as_secs(), sender, emoji));
                            }
                        }
                        Some(Content::Ephemeral(seconds)) => {
                            c.execute(
                                "UPDATE chats SET ephemeral=?3 WHERE account=?1 AND id=?2",
                                (account, &chat, seconds),
                            )?;
                        }
                        Some(Content::Vote { id, payload, iv }) => {
                            votes.push((chat, id, author.to_string(), source.sender.clone(), payload, iv))
                        }
                        None => {}
                    }
                }
                Ok(())
            });
            hub.save(account, saved);
            // Chi scrive per la prima volta può arrivare col solo codice anonimo.
            if batch.iter().any(|item| hub.store.canonical(account, &item.info.source.sender.to_non_ad().to_string()).ends_with("@lid")) {
                learn_people(hub, account);
            }
            for (chat, id, author, voter, payload, iv) in votes {
                actions::receive_vote(hub, account, &client, &chat, &id, &author, &voter, &payload, &iv).await;
            }
            // La foto normale è già a schermo: la si cambia con quella in HD.
            for (chat, id) in better {
                if hub.store.message(account, &chat, &id).is_some_and(|m| !m.file.is_empty()) {
                    hub.act(account, actions::Action::Download { chat, id, auto: true });
                }
            }
            for (chat, id, ts, sender, text) in incoming {
                hub.incoming(account, &chat, &id, ts, &hub.store.name(account, &sender), &text);
            }
            for (chat, id, ts, sender, emoji) in reacted {
                hub.reacted(account, &chat, &id, ts, &hub.store.canonical(account, &sender), &emoji);
            }
        }
        Event::UndecryptableMessage(event) if matches!(event.unavailable_type, UnavailableType::ViewOnce) => {
            let source = &event.info.source;
            let msg = Msg {
                id: event.info.id.to_string(),
                ts: event.info.timestamp.as_secs(),
                from_me: source.is_from_me,
                sender: hub.store.canonical(account, &phone_first(&source.sender, source.sender_alt.as_ref())),
                status: delivery::SENT,
                once: once::PHONE_ONLY,
                ..Default::default()
            };
            hub.save(account, hub.store.put_message(account, &hub.store.canonical(account, &chat_id(source)), &msg, true));
        }
        Event::ServerAck(ack) if ack.class.as_deref() == Some("message") => queue::heard(hub, account, &ack.id, ack.error.as_deref()),
        Event::Receipt(receipt) => {
            let status = match receipt.r#type {
                ReceiptType::Delivered => delivery::DELIVERED,
                ReceiptType::Read | ReceiptType::Played => delivery::READ,
                // Letto da un altro dispositivo dell'utente.
                ReceiptType::ReadSelf => {
                    hub.save(account, hub.store.set_unread(account, &hub.store.canonical(account, &chat_id(&receipt.source)), 0));
                    return;
                }
                _ => return,
            };
            let chat = hub.store.canonical(account, &chat_id(&receipt.source));
            let source = &receipt.source;
            let mut others = None;
            // `source.is_group` nelle conferme resta sempre falso: si guarda l'indirizzo.
            let group = chat.ends_with("@g.us");
            if status == delivery::READ && !source.is_from_me {
                let reader = if group { hub.store.canonical(account, &phone_first(&source.sender, source.sender_alt.as_ref())) } else { chat.clone() };
                let ts = receipt.timestamp.as_secs();
                hub.save(account, hub.store.batch(|c| {
                    receipt.message_ids.iter().try_for_each(|id| store::put_receipt(c, account, &chat, id.as_str(), &reader, ts))
                }));
                others = group.then(|| hub.live(account, &chat).group.map_or(i64::MAX, |g| g.members.iter().filter(|m| !m.me).count() as i64));
            }
            for id in &receipt.message_ids {
                // In un gruppo "letto" vuol dire letto da tutti, come sul telefono.
                let all = others.is_none_or(|others| hub.store.read_by(account, &chat, id.as_str()) >= others);
                let status = if all { status } else { delivery::DELIVERED };
                hub.save(account, hub.store.advance_status(account, &chat, id.as_str(), status));
            }
        }
        Event::ChatPresence(update) => {
            let source = &update.source;
            let name = hub.store.name(account, &hub.store.canonical(account, &phone_first(&source.sender, source.sender_alt.as_ref())));
            let now = jiff::Timestamp::now().as_second();
            hub.update_live(account, &hub.store.canonical(account, &chat_id(source)), |live| {
                live.typing = match update.state {
                    ChatActivity::Typing => Some((name, false, now)),
                    ChatActivity::RecordingAudio => Some((name, true, now)),
                    _ => None,
                }
            });
        }
        Event::Presence(update) => hub.update_live(account, &known(hub, account, &update.from), |live| {
            live.online = matches!(update.status, PresenceStatus::Available);
            live.last_seen = update.last_seen.map(|t| t.as_secs()).or(live.last_seen);
        }),
        Event::ContactUpdate(update) => {
            let name = update.action.full_name.as_deref().or(update.action.first_name.as_deref());
            if let Some(name) = name {
                let id = known(hub, account, &update.jid);
                hub.save(account, hub.store.put_name(account, &id, name, 2));
            }
        }
        Event::ArchiveUpdate(u) => {
            let on = u.action.archived.unwrap_or(false);
            hub.save(account, hub.store.set_archived(account, &known(hub, account, &u.jid), on));
        }
        Event::MuteUpdate(u) => {
            let until = if u.action.muted.unwrap_or(false) { mute_end(u.action.mute_end_timestamp.filter(|t| *t != 0).unwrap_or(-1)) } else { 0 };
            hub.save(account, hub.store.set_muted(account, &known(hub, account, &u.jid), until));
        }
        Event::MarkChatAsReadUpdate(u) => {
            let unread = if u.action.read.unwrap_or(true) { 0 } else { -1 };
            // Rileggendo tutto l'elenco, un vecchio "letta" cancellerebbe i messaggi arrivati dopo.
            if u.from_full_sync && unread == 0 {
                return;
            }
            hub.save(account, hub.store.set_unread(account, &known(hub, account, &u.jid), unread));
        }
        Event::FavoriteStickerUpdate(u) => {
            let raw = if u.action.is_favorite == Some(true) { favorite(&u.filehash, &u.action) } else { None };
            hub.save(account, hub.store.set_favorite_sticker(account, &u.filehash, &raw.unwrap_or_default(), u.timestamp.as_secs()));
        }
        Event::StarUpdate(u) => {
            let on = u.action.starred.unwrap_or(false);
            hub.save(account, hub.store.set_starred(account, &known(hub, account, &u.chat_jid), &u.message_id, on));
        }
        Event::DeleteMessageForMeUpdate(u) => {
            hub.save(account, hub.store.forget_message(account, &known(hub, account, &u.chat_jid), &u.message_id));
        }
        Event::DeleteChatUpdate(u) => {
            hub.save(account, hub.store.clear_chat(account, &known(hub, account, &u.jid), true));
        }
        Event::ClearChatUpdate(u) => {
            hub.save(account, hub.store.clear_chat(account, &known(hub, account, &u.jid), false));
        }
        Event::GroupUpdate(u) => {
            // Le informazioni si rileggono quando si riapre il pannello del gruppo.
            hub.update_live(account, &u.group_jid.to_non_ad().to_string(), |live| live.group = None);
        }
        Event::IncomingCall(call) => crate::calls::signal(hub, account, &known(hub, account, &call.from), call),
        Event::CallEndedElsewhere(call) => crate::calls::ended_elsewhere(hub, account, &call.call_id),
        Event::HistorySync(history) => {
            let (hub, account, history) = (hub.clone(), account.to_string(), history.clone());
            // Decompressione e scrittura fuori dal ciclo di rete.
            let _ = tokio::task::spawn_blocking(move || {
                let saved = import_history(&hub, &account, &history);
                hub.save(&account, saved);
                learn_people(&hub, &account);
            })
            .await;
        }
        _ => {}
    }
}

/// Una conversazione alla volta, così la cronologia non finisce tutta in memoria.
fn import_history(hub: &Hub, account: &str, history: &whatsapp_rust::types::events::LazyHistorySync) -> Result<()> {
    let mut stream = history.stream();
    while let Some(conv) = stream.next_conversation()? {
        let chat = conv.pn_jid.clone().filter(|j| !j.is_empty()).unwrap_or_else(|| conv.id.clone());
        if !is_visible(&chat) {
            continue;
        }
        hub.store.batch(|c| {
            let chat = store::canonical(c, account, &chat);
            let title = conv.name.as_deref().or(conv.display_name.as_deref());
            let ts = conv.conversation_timestamp.unwrap_or(0) as i64;
            // Le chat in alto le decide Piuma: dal telefono si prende solo il punto di partenza.
            let new = !c.prepare_cached("SELECT 1 FROM chats WHERE account=?1 AND id=?2")?.exists((account, &chat))?;
            store::put_chat(c, account, &chat, title, ts, conv.unread_count.map(i64::from))?;
            c.execute(
                // La cronologia può essere più vecchia di quanto già si sa: aggiunge, ma non azzera.
                "UPDATE chats SET archived=MAX(archived,?3), pinned=MAX(pinned,?4),
                   muted_until=CASE WHEN ?5<>0 THEN ?5 ELSE muted_until END, ephemeral=?6 WHERE account=?1 AND id=?2",
                (
                    account,
                    &chat,
                    conv.archived.unwrap_or(false),
                    new && conv.pinned.unwrap_or(0) > 0,
                    mute_end(conv.mute_end_time.unwrap_or(0) as i64),
                    conv.ephemeral_expiration.unwrap_or(0),
                ),
            )?;
            for item in &conv.messages {
                let Some(web) = item.message.as_option() else { continue };
                import_message(c, account, &chat, web)?;
            }
            Ok(())
        })?;
        hub.changed();
    }
    let rest = stream.remainder()?;
    hub.store.batch(|c| {
        for web in &rest.status_v3_messages {
            import_message(c, account, STATUS_CHAT, web)?;
        }
        for entry in &rest.pushnames {
            if let (Some(id), Some(name)) = (entry.id.as_deref(), entry.pushname.as_deref()) {
                store::put_name(c, account, &store::canonical(c, account, id), name, 1)?;
            }
        }
        Ok(())
    })
}

fn import_message(c: &rusqlite::Connection, account: &str, chat: &str, web: &wa::WebMessageInfo) -> rusqlite::Result<()> {
    let (Some(key), Some(message)) = (web.key.as_option(), web.message.as_option()) else { return Ok(()) };
    let Some(id) = key.id.as_deref() else { return Ok(()) };
    let from_me = key.from_me.unwrap_or(false);
    let sender = web.participant.clone().or_else(|| key.participant.clone()).unwrap_or_else(|| chat.to_string());
    let sender = store::canonical(c, account, &sender);
    if let Some(name) = web.push_name.as_deref()
        && !from_me
    {
        store::put_name(c, account, &sender, name, 1)?;
    }
    let Some(Content::Message(mut msg)) = interpret(message) else { return Ok(()) };
    msg.id = id.to_string();
    msg.ts = web.message_timestamp.unwrap_or(0) as i64;
    msg.from_me = from_me;
    msg.sender = sender;
    msg.starred = web.starred.unwrap_or(false);
    // Nel protocollo: 0 errore, 1 in attesa, 2 inviato, 3 consegnato, 4 letto, 5 ascoltato.
    msg.status = web.status.map_or(delivery::SENT, |s| (s as i64 - 1).clamp(delivery::SENT, delivery::READ));
    store::put_message(c, account, chat, &msg, false)?;
    if from_me {
        for receipt in &web.user_receipt {
            if let Some(ts) = receipt.read_timestamp.or(receipt.played_timestamp).filter(|ts| *ts > 0) {
                let reader = if chat.ends_with("@g.us") { store::canonical(c, account, &receipt.user_jid) } else { chat.to_string() };
                store::put_receipt(c, account, chat, id, &reader, ts)?;
            }
        }
    }
    for reaction in &web.reactions {
        let Some(key) = reaction.key.as_option() else { continue };
        let author = if key.from_me.unwrap_or(false) {
            ME.to_string()
        } else {
            store::canonical(c, account, &key.participant.clone().or_else(|| key.remote_jid.clone()).unwrap_or_default())
        };
        store::react(c, account, chat, id, &author, reaction.text.as_deref().unwrap_or(""))?;
    }
    Ok(())
}

/// I preferiti aggiunti prima di questa versione di Piuma: si richiedono una volta.
fn load_favorites(hub: Arc<Hub>, account: String, client: Arc<Client>) {
    tokio::spawn(async move {
        // Una volta sola: gli adesivi preferiti, poi le chat silenziate.
        for (what, list) in [("adesivi", WAPatchName::RegularLow), ("silenziate", WAPatchName::RegularHigh)] {
            let done = format!("{what} {account}");
            if hub.store.setting(&done).is_some() {
                continue;
            }
            match client.resync_app_state([list], AppStateResyncMode::Snapshot).await {
                Ok(report) if report.all_synced() => hub.save(&account, hub.store.set_setting(&done, "1")),
                Ok(_) => eprintln!("{what}: elenco incompleto"),
                Err(e) => eprintln!("{what}: {e}"),
            }
        }
    });
}

/// La fine del silenzio in millesimi. Certi telefoni la mandano in secondi; negativa vuol dire per sempre.
fn mute_end(until: i64) -> i64 {
    match until {
        i64::MIN..0 => -1,
        0..100_000_000_000 => until * 1000,
        _ => until,
    }
}

/// Un adesivo da mostrare nel pannello.
#[derive(Clone, Debug)]
pub struct Sticker {
    pub hash: String,
    /// Il riferimento di WhatsApp, da rimandare così com'è.
    pub raw: Vec<u8>,
    pub file: String,
    pub favorite: bool,
    /// Suona, quando chi lo riceve lo tocca.
    pub sound: bool,
}

/// Il suono che accompagna un adesivo.
pub fn sound_of(sticker: &wa::message::StickerMessage) -> Option<&wa::message::AudioMessage> {
    match sticker.audio.as_ref()? {
        wa::message::sticker_message::Audio::AudioMessage(audio) => Some(audio),
        _ => None,
    }
}

/// Il nome con cui il suono sta sul disco, preso dal suo contenuto.
pub fn sound_name(audio: &wa::message::AudioMessage) -> Option<String> {
    let hash = audio.file_sha256.as_ref().filter(|h| !h.is_empty())?;
    Some(hash.iter().take(16).map(|b| format!("{b:02x}")).collect())
}

/// Il nome del suono di un messaggio già ricevuto, se è un adesivo che ne ha uno.
pub fn sticker_sound(raw: &[u8]) -> Option<String> {
    let message = wa::Message::decode_from_slice(raw).ok()?;
    sound_name(sound_of(message.get_base_message().sticker_message.as_option()?)?)
}

/// Gli adesivi con il suono viaggiano in una busta apposta. Va chiusa per ultima: citazioni e menzioni stanno dentro.
pub fn enclose(message: wa::Message) -> wa::Message {
    if message.sticker_message.as_option().is_none_or(|sticker| sticker.audio.is_none()) {
        return message;
    }
    let mut envelope = wa::message::FutureProofMessage::default();
    envelope.message = MessageField::some(message);
    let mut sealed = wa::Message::default();
    sealed.audio_sticker_message = MessageField::some(envelope);
    sealed
}

fn favorite(hash: &str, action: &wa::sync_action_value::StickerAction) -> Option<Vec<u8>> {
    if action.is_lottie == Some(true) {
        return None;
    }
    let mut sticker = wa::message::StickerMessage::default();
    sticker.file_sha256 = Some(BASE64.decode(hash).ok()?);
    sticker.url = action.url.clone();
    sticker.direct_path = action.direct_path.clone();
    sticker.media_key = action.media_key.clone();
    sticker.file_enc_sha256 = action.file_enc_sha256.clone();
    sticker.file_length = action.file_length;
    sticker.mimetype = action.mimetype.clone();
    sticker.width = action.width;
    sticker.height = action.height;
    Some(sticker.encode_to_vec())
}

/// Prima i preferiti, poi quelli passati nelle chat, ciascuno una volta.
pub fn stickers(hub: &Hub, account: &str) -> Vec<Sticker> {
    let mut found: Vec<Sticker> = Vec::new();
    let mut places: HashMap<String, usize> = HashMap::new();
    for (hash, raw) in hub.store.favorite_stickers(account).unwrap_or_default() {
        places.insert(hash.clone(), found.len());
        let sound = wa::message::StickerMessage::decode_from_slice(&raw).is_ok_and(|s| sound_of(&s).is_some());
        found.push(Sticker { hash, raw, file: String::new(), favorite: true, sound });
    }
    for (raw, file) in hub.store.sticker_messages(account, 1500).unwrap_or_default() {
        let Ok(message) = wa::Message::decode_from_slice(&raw) else { continue };
        let Some(sticker) = message.get_base_message().sticker_message.as_option() else { continue };
        let Some(mut hash) = sticker.file_sha256.as_ref().map(|h| BASE64.encode(h)) else { continue };
        // La stessa immagine con un altro suono, o senza, è un altro adesivo.
        let sound = sound_of(sticker).and_then(sound_name);
        if let Some(name) = &sound {
            hash = format!("{hash} {name}");
        }
        if sticker.is_lottie == Some(true) {
            continue;
        }
        if let Some(place) = places.get(&hash) {
            if found[*place].file.is_empty() {
                found[*place].file = file;
            }
        } else if found.len() < 240 {
            places.insert(hash.clone(), found.len());
            found.push(Sticker { hash, raw: sticker.encode_to_vec(), file, favorite: false, sound: sound.is_some() });
        }
    }
    for sticker in &mut found {
        if sticker.file.is_empty()
            && let Ok(path) = actions::sticker_path(hub, account, &sticker.hash)
            && path.exists()
        {
            sticker.file = path.to_string_lossy().into();
        }
    }
    found.retain(|s| !s.file.is_empty() || !hub.is_missing(&s.hash));
    found
}

async fn load_group_names(hub: &Hub, account: &str, client: &Client) {
    // Solo un miglioramento estetico: se fallisce, i gruppi restano senza nome.
    if let Ok(groups) = client.groups().list_participating().await {
        hub.save(account, crate::actions::store_groups(hub, account, &groups));
    }
}

/// Le coppie codice anonimo e numero le raccoglie già la libreria, nel suo archivio.
/// Titolo e immagine di un collegamento: li manda chi scrive, senza che Piuma contatti il sito.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct LinkCard {
    pub title: String,
    pub about: String,
    /// Miniatura compresa nel messaggio, di solito piccola.
    pub small: bool,
    /// Ce n'è una più grande sui server di WhatsApp.
    pub large: bool,
    /// Quella presa dal sito, quando il messaggio non ne ha.
    pub image: Option<std::sync::Arc<Vec<u8>>>,
}

pub fn link_card(raw: &[u8]) -> Option<LinkCard> {
    let message = wa::Message::decode_from_slice(raw).ok()?;
    let text = message.get_base_message().extended_text_message.as_option()?;
    let one_line = |t: &Option<String>| t.as_deref().unwrap_or_default().split_whitespace().collect::<Vec<_>>().join(" ").chars().take(200).collect::<String>();
    let title = one_line(&text.title);
    (!title.is_empty()).then(|| LinkCard {
        title,
        about: one_line(&text.description),
        small: text.jpeg_thumbnail.as_ref().is_some_and(|b| !b.is_empty()),
        large: text.thumbnail_direct_path.as_deref().is_some_and(|p| !p.is_empty()) && text.media_key.is_some(),
        image: None,
    })
}

pub fn link_message(body: String, url: &str, title: &str, about: &str, thumb: Option<Vec<u8>>) -> wa::Message {
    let mut text = wa::message::ExtendedTextMessage::default();
    text.text = Some(body);
    text.matched_text = Some(url.into());
    text.title = Some(title.into());
    text.description = Some(about.into()).filter(|a: &String| !a.is_empty());
    text.jpeg_thumbnail = thumb.map(Into::into);
    let mut message = wa::Message::default();
    message.extended_text_message = text.into();
    message
}

pub fn demo_link(address: &str, title: &str, thumb: &[u8]) -> Vec<u8> {
    let mut text = wa::message::ExtendedTextMessage::default();
    text.text = Some(address.into());
    text.title = Some(title.into());
    text.jpeg_thumbnail = Some(thumb.to_vec().into());
    let mut message = wa::Message::default();
    message.extended_text_message = text.into();
    message.encode_to_vec()
}

pub fn demo_video(thumb: &[u8]) -> Vec<u8> {
    let mut video = wa::message::VideoMessage::default();
    video.jpeg_thumbnail = Some(thumb.to_vec().into());
    let mut message = wa::Message::default();
    message.video_message = video.into();
    message.encode_to_vec()
}

/// Un adesivo con il suono, come arriva da WhatsApp, e il nome del suo suono.
pub fn demo_sticker() -> (Vec<u8>, String) {
    let mut audio = wa::message::AudioMessage::default();
    audio.file_sha256 = Some(vec![7; 32]);
    audio.seconds = Some(2);
    let name = sound_name(&audio).unwrap_or_default();
    let mut sticker = wa::message::StickerMessage::default();
    sticker.file_sha256 = Some(vec![9; 32]);
    sticker.audio = Some(wa::message::sticker_message::Audio::AudioMessage(Box::new(audio)));
    let mut message = wa::Message::default();
    message.sticker_message = MessageField::some(sticker);
    (enclose(message).encode_to_vec(), name)
}

/// La miniatura che accompagna foto e video, visibile prima di scaricarli.
pub fn thumbnail(raw: &[u8]) -> Option<Vec<u8>> {
    let message = wa::Message::decode_from_slice(raw).ok()?;
    let message = message.get_base_message();
    let image = message.image_message.as_option().and_then(|m| m.jpeg_thumbnail.clone());
    let video = || message.video_message.as_option().or(message.ptv_message.as_option()).and_then(|m| m.jpeg_thumbnail.clone());
    let link = || message.extended_text_message.as_option().and_then(|m| m.jpeg_thumbnail.clone());
    image.or_else(video).or_else(link).map(|bytes| bytes.to_vec()).filter(|bytes| !bytes.is_empty())
}

/// Le GIF arrivate prima che Piuma le riconoscesse erano segnate come video: si sistemano una volta.
fn mark_gifs(hub: &Hub, account: &str) {
    let done = format!("gif {account}");
    if hub.store.setting(&done).is_some() {
        return;
    }
    let is_gif = |raw: &[u8]| {
        wa::Message::decode_from_slice(raw).is_ok_and(|m| matches!(interpret(&m), Some(Content::Message(msg)) if msg.kind == Kind::Gif))
    };
    hub.save(account, hub.store.mark_gifs(account, is_gif).and_then(|_| hub.store.set_setting(&done, "1")));
}

/// Le foto in HD ricevute prima che Piuma unisse le due copie: si sistemano una volta.
fn merge_copies(hub: &Hub, account: &str) {
    let done = format!("copie {account}");
    if hub.store.setting(&done).is_some() {
        return;
    }
    let read = |raw: &[u8]| {
        let Some(Content::Message(msg)) = interpret(&wa::Message::decode_from_slice(raw).ok()?) else { return None };
        msg.copy_of.map(|(parent, better)| (parent, better, msg.raw))
    };
    hub.save(account, hub.store.merge_copies(account, read).and_then(|_| hub.store.set_setting(&done, "1")));
}

/// Certe foto e certi video arrivano due volte: di quale messaggio è copia questo, e se è la copia migliore.
fn copy_of(message: &wa::Message) -> Option<(String, bool)> {
    use wa::message_association::AssociationType as Kind;
    let link = message.message_context_info.as_option()?.message_association.as_option()?;
    let better = match link.association_type? {
        Kind::HD_IMAGE_DUAL_UPLOAD | Kind::HD_VIDEO_DUAL_UPLOAD | Kind::STREAMED_HD_VIDEO_DUAL_UPLOAD => true,
        // Stesso contenuto in un formato che non tutti sanno aprire, oppure il file originale, molto pesante.
        Kind::HEVC_VIDEO_DUAL_UPLOAD | Kind::AV1_VIDEO_DUAL_UPLOAD | Kind::ORIGINAL_VIDEO_DUAL_UPLOAD | Kind::ORIGINAL_IMAGE_DUAL_UPLOAD => false,
        _ => return None,
    };
    Some((link.parent_message_key.as_option()?.id.clone().filter(|id| !id.is_empty())?, better))
}

fn learn_people(hub: &Hub, account: &str) {
    let read = || -> rusqlite::Result<Vec<(String, String)>> {
        let path = hub.dir.join(format!("{account}.db"));
        let conn = rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let mut stmt = conn.prepare("SELECT lid||'@lid', phone_number||'@s.whatsapp.net' FROM lid_pn_mapping ORDER BY updated_at")?;
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect()
    };
    match read() {
        Ok(pairs) => hub.save(account, hub.store.link_people(account, &pairs)),
        Err(e) => eprintln!("whatsapp: elenco dei numeri non letto: {e}"),
    }
}

/// Chiede se la persona della chat aperta è in linea, e quando lo è stata. WhatsApp risponde solo a chi si mostra in linea,
/// e dimentica la richiesta a ogni collegamento.
pub async fn follow(hub: &Hub, client: &Client, account: &str) {
    let Some(chat) = hub.watched(account).filter(|c| c.ends_with("@s.whatsapp.net") || c.ends_with("@lid")) else { return };
    // Per alcune persone risponde al numero, per altre al codice anonimo: si chiede con tutti e due.
    let other = hub.store.anonymous(account, &chat);
    for id in [Some(chat), other].into_iter().flatten() {
        let Ok(id) = id.parse::<Jid>() else { continue };
        if let Err(e) = client.presence().subscribe(id).await {
            eprintln!("ultimo accesso: {e}");
        }
    }
}

fn known(hub: &Hub, account: &str, jid: &Jid) -> String {
    hub.store.canonical(account, &phone_first(jid, None))
}

/// WhatsApp identifica la stessa persona con un numero o con un codice anonimo (LID):
/// si preferisce il numero, altrimenti la chat comparirebbe due volte.
pub fn phone_first(jid: &Jid, alt: Option<&Jid>) -> String {
    let main = jid.to_non_ad().to_string();
    match alt.map(|a| a.to_non_ad().to_string()) {
        Some(alt) if main.ends_with("@lid") && alt.ends_with("@s.whatsapp.net") => alt,
        _ => main,
    }
}

fn chat_id(source: &whatsapp_rust::types::message::MessageSource) -> String {
    if source.is_group {
        return source.chat.to_non_ad().to_string();
    }
    let alt = if source.is_from_me { &source.recipient_alt } else { &source.sender_alt };
    phone_first(&source.chat, alt.as_ref())
}

fn is_visible(chat: &str) -> bool {
    chat == STATUS_CHAT || ["@s.whatsapp.net", "@g.us", "@lid", "@newsletter"].iter().any(|suffix| chat.ends_with(suffix))
}

/// Che cosa rappresenta un messaggio ricevuto.
#[derive(Debug)]
pub enum Content {
    Message(Msg),
    Edit { id: String, text: String },
    Revoke { id: String },
    Reaction { id: String, emoji: String },
    Vote { id: String, payload: Vec<u8>, iv: Vec<u8> },
    Ephemeral(u32),
}

/// `None` per i messaggi tecnici che non riguardano l'utente (scambio di chiavi e simili).
pub fn interpret(original: &wa::Message) -> Option<Content> {
    use wa::message::protocol_message::Type;
    if let Some(protocol) = original.protocol_message.as_option() {
        let id = protocol.key.as_option().and_then(|k| k.id.clone());
        return match protocol.r#type? {
            Type::Revoke => Some(Content::Revoke { id: id? }),
            Type::MessageEdit => {
                let edited = protocol.edited_message.as_option()?.get_base_message();
                let text = edited.text_content().or_else(|| edited.get_caption()).unwrap_or_default();
                Some(Content::Edit { id: id?, text: text.into() })
            }
            Type::EphemeralSetting => Some(Content::Ephemeral(protocol.ephemeral_expiration.unwrap_or(0))),
            _ => None,
        };
    }
    let message = original.get_base_message();
    if let Some(reaction) = message.reaction_message.as_option() {
        let id = reaction.key.as_option()?.id.clone()?;
        return Some(Content::Reaction { id, emoji: reaction.text.clone().unwrap_or_default() });
    }
    if let Some(update) = message.poll_update_message.as_option() {
        let vote = update.vote.as_option()?;
        return Some(Content::Vote {
            id: update.poll_creation_message_key.as_option()?.id.clone()?,
            payload: vote.enc_payload.as_ref()?.to_vec(),
            iv: vote.enc_iv.as_ref()?.to_vec(),
        });
    }

    let mut msg = Msg::default();
    if let Some(m) = message.image_message.as_option() {
        msg.kind = Kind::Image;
        msg.text = m.caption.clone().unwrap_or_default();
    } else if let Some(m) = message.video_message.as_option().or(message.ptv_message.as_option()) {
        msg.kind = if m.gif_playback.unwrap_or(false) { Kind::Gif } else { Kind::Video };
        msg.text = m.caption.clone().unwrap_or_default();
    } else if let Some(m) = message.audio_message.as_option() {
        msg.kind = if m.ptt.unwrap_or(false) { Kind::Voice } else { Kind::Audio };
        msg.text = m.seconds.map(duration).unwrap_or_default();
    } else if message.sticker_message.is_set() {
        msg.kind = Kind::Sticker;
    } else if let Some(m) = message.document_message.as_option() {
        msg.kind = Kind::Document;
        msg.text = m.file_name.clone().or_else(|| m.title.clone()).unwrap_or_default();
        if let Some(caption) = m.caption.as_deref().filter(|c| !c.is_empty()) {
            msg.text = format!("{}\n{caption}", msg.text);
        }
    } else if let Some(m) = message.contact_message.as_option() {
        msg.kind = Kind::Contact;
        msg.text = m.display_name.clone().unwrap_or_default();
        if let Some(phone) = m.vcard.as_deref().and_then(vcard_phone) {
            msg.text = format!("{}\n{phone}", msg.text);
        }
    } else if let Some(m) = message.location_message.as_option() {
        msg.kind = Kind::Location;
        let place = m.name.clone().or_else(|| m.address.clone()).unwrap_or_default();
        msg.text = format!("{place}\n{:.6},{:.6}", m.degrees_latitude.unwrap_or(0.0), m.degrees_longitude.unwrap_or(0.0));
    } else if let Some(m) = message
        .poll_creation_message
        .as_option()
        .or(message.poll_creation_message_v2.as_option())
        .or(message.poll_creation_message_v3.as_option())
    {
        msg.kind = Kind::Poll;
        msg.text = m.name.clone().unwrap_or_default();
        msg.poll = m
            .options
            .iter()
            .filter_map(|o| Some(PollOption { name: o.option_name.clone()?, ..Default::default() }))
            .collect();
    } else {
        msg.text = message.text_content().filter(|t| !t.is_empty())?.to_string();
    }
    if let Some(context) = message.context_info() {
        msg.quote_id = context.stanza_id.clone().unwrap_or_default();
        msg.quote_sender = context.participant.clone().unwrap_or_default();
        if let Some(Content::Message(quoted)) = context.quoted_message.as_option().and_then(interpret) {
            msg.quote_text = quoted.summary();
        }
    }
    if original.is_view_once() || message.is_view_once() {
        msg.once = once::SEALED;
    }
    msg.copy_of = copy_of(original);
    // Di una copia si tiene solo il contenuto: il legame con l'altro messaggio non va inoltrato.
    msg.raw = if msg.copy_of.is_some() { message.encode_to_vec() } else { original.encode_to_vec() };
    Some(Content::Message(msg))
}

pub fn duration(seconds: u32) -> String {
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

/// Primo numero di telefono di un biglietto da visita.
pub fn vcard_phone(vcard: &str) -> Option<&str> {
    vcard.lines().find(|l| l.to_uppercase().starts_with("TEL") || l.to_uppercase().contains(".TEL"))?.rsplit(':').next().map(str::trim)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn il_silenzio_si_legge_in_secondi_e_in_millesimi() {
        assert_eq!(mute_end(0), 0);
        assert_eq!(mute_end(-1), -1);
        assert_eq!(mute_end(u64::MAX as i64), -1);
        assert_eq!(mute_end(1_800_000_000), 1_800_000_000_000);
        assert_eq!(mute_end(1_800_000_000_000), 1_800_000_000_000);
    }

    #[test]
    fn un_adesivo_con_il_suono_si_riconosce_e_resta_nella_sua_busta() {
        let (raw, name) = demo_sticker();
        let message = wa::Message::decode_from_slice(&raw).unwrap();
        // La forma sul filo: 134 { 1 { 26 { ... 26 audio } } }.
        assert_eq!(raw[..2], [0xb2, 0x08]);
        assert!(message.audio_sticker_message.is_set() && !message.sticker_message.is_set());
        let Some(Content::Message(msg)) = interpret(&message) else { panic!("non è un messaggio") };
        assert_eq!(msg.kind, Kind::Sticker);
        assert_eq!(sticker_sound(&msg.raw), Some(name.clone()), "il suono si ritrova in ciò che si conserva");
        // Inoltrato, il suono non si perde.
        let sent = message.prepare_for_forward();
        assert!(sent.audio_sticker_message.is_set());
        assert_eq!(sticker_sound(&sent.encode_to_vec()).as_ref(), Some(&name));
        // Rispondendo con uno sticker, il messaggio citato sta dentro la busta.
        let mut answer = wa::Message::default();
        answer.sticker_message = message.get_base_message().sticker_message.clone();
        let mut context = wa::ContextInfo::default();
        context.stanza_id = Some("A1".into());
        assert!(answer.set_context_info(context));
        let answer = enclose(answer);
        assert_eq!(answer.context_info().and_then(|c| c.stanza_id.as_deref()), Some("A1"));
        assert_eq!(sticker_sound(&answer.encode_to_vec()), Some(name));
        // Senza suono la busta non serve.
        let mut plain = wa::Message::default();
        plain.sticker_message = MessageField::some(Default::default());
        let plain = enclose(plain);
        assert!(plain.sticker_message.is_set() && !plain.audio_sticker_message.is_set());
        assert_eq!(sticker_sound(&plain.encode_to_vec()), None);
    }

    #[test]
    fn un_collegamento_porta_con_se_titolo_e_miniatura() {
        let raw = demo_link("https://esempio.it", "Un  titolo\nsu due righe", &[1, 2, 3]);
        let card = link_card(&raw).unwrap();
        assert_eq!((card.title.as_str(), card.small, card.large), ("Un titolo su due righe", true, false));
        assert_eq!(thumbnail(&raw), Some(vec![1, 2, 3]));
        assert!(link_card(&demo_link("https://esempio.it", "", &[])).is_none());
        assert_eq!(thumbnail(&demo_video(&[4])), Some(vec![4]));
    }

    #[test]
    fn preferisce_il_numero_al_codice_anonimo() {
        let lid: Jid = "123456@lid".parse().unwrap();
        let phone: Jid = "39111@s.whatsapp.net".parse().unwrap();
        assert_eq!(phone_first(&lid, Some(&phone)), "39111@s.whatsapp.net");
        assert_eq!(phone_first(&phone, Some(&lid)), "39111@s.whatsapp.net");
        assert_eq!(phone_first(&lid, None), "123456@lid");
    }

    #[test]
    fn mostra_chat_stati_e_canali_ma_non_le_liste_tecniche() {
        for id in ["39111@s.whatsapp.net", "123-456@g.us", "status@broadcast", "999@newsletter"] {
            assert!(is_visible(id), "{id}");
        }
        assert!(!is_visible("123@broadcast"));
    }

    #[test]
    fn la_copia_in_hd_si_riconosce_e_perde_il_legame() {
        let mut photo = wa::Message::default();
        photo.image_message.get_or_insert_default().width = Some(4000);
        let mut link = wa::MessageAssociation::default();
        link.association_type = Some(wa::message_association::AssociationType::HD_IMAGE_DUAL_UPLOAD);
        link.parent_message_key.get_or_insert_default().id = Some("PRIMA".into());
        let mut wrapper = wa::message::FutureProofMessage::default();
        wrapper.message = photo.clone().into();
        let mut large = wa::Message::default();
        large.associated_child_message = wrapper.into();
        let mut context = wa::MessageContextInfo::default();
        context.message_association = link.into();
        large.message_context_info = context.into();
        let Some(Content::Message(msg)) = interpret(&large) else { panic!() };
        assert_eq!((msg.kind, msg.copy_of), (Kind::Image, Some(("PRIMA".to_string(), true))));
        assert_eq!(wa::Message::decode_from_slice(&msg.raw).unwrap(), photo);
        // Le foto di un album sono messaggi veri, non copie.
        let Some(Content::Message(alone)) = interpret(&photo) else { panic!() };
        assert_eq!(alone.copy_of, None);
    }

    #[test]
    fn i_messaggi_tecnici_non_si_mostrano() {
        assert!(interpret(&wa::Message::default()).is_none());
    }

    #[test]
    fn testo_citazione_e_originale_si_conservano() {
        let mut context = wa::ContextInfo::default();
        context.stanza_id = Some("Q1".into());
        context.participant = Some("39111@s.whatsapp.net".into());
        context.quoted_message = MessageField::some(wa::Message::text("domanda"));
        let message = wa::Message::text_with_context("risposta", context);
        let Some(Content::Message(msg)) = interpret(&message) else { panic!("atteso un messaggio") };
        assert_eq!((msg.text.as_str(), msg.quote_id.as_str(), msg.quote_text.as_str()), ("risposta", "Q1", "domanda"));
        let again = wa::Message::decode_from_slice(&msg.raw).unwrap();
        assert_eq!(again.text_content(), Some("risposta"));
    }

    #[test]
    fn riconosce_modifica_eliminazione_e_reazione() {
        use wa::message::protocol_message::Type;
        let mut key = wa::MessageKey::default();
        key.id = Some("M1".into());
        let protocol = |kind, edited: Option<wa::Message>| {
            let mut p = wa::message::ProtocolMessage::default();
            p.r#type = Some(kind);
            p.key = MessageField::some(key.clone());
            if let Some(edited) = edited {
                p.edited_message = MessageField::some(edited);
            }
            let mut m = wa::Message::default();
            m.protocol_message = MessageField::some(p);
            m
        };
        assert!(matches!(interpret(&protocol(Type::Revoke, None)), Some(Content::Revoke { id }) if id == "M1"));
        let edit = interpret(&protocol(Type::MessageEdit, Some(wa::Message::text("nuovo"))));
        assert!(matches!(edit, Some(Content::Edit { id, text }) if id == "M1" && text == "nuovo"));
        let mut reaction = wa::message::ReactionMessage::default();
        reaction.key = MessageField::some(key.clone());
        reaction.text = Some("❤".into());
        let mut m = wa::Message::default();
        m.reaction_message = MessageField::some(reaction);
        assert!(matches!(interpret(&m), Some(Content::Reaction { emoji, .. }) if emoji == "❤"));
    }

    #[test]
    fn legge_il_numero_dal_biglietto_da_visita() {
        let card = "BEGIN:VCARD\nFN:Anna\nitem1.TEL;waid=39111:+39 111\nEND:VCARD";
        assert_eq!(vcard_phone(card), Some("+39 111"));
    }
}
