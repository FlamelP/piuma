//! Telegram: chat, gruppi e canali. Leggere la cronologia non segna da solo i messaggi come letti.

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use base64::prelude::BASE64_URL_SAFE_NO_PAD;
use grammers_client::media::{Attribute, Media};
use grammers_client::client::PasswordToken;
use grammers_client::peer::{Peer, Role, User};
use grammers_client::message::{InputMessage, InputReactions, Message};
use grammers_client::update::Update;
use grammers_client::{Client, InvocationError, SignInError, tl};
use grammers_mtsender::{SenderPool, UpdatesConfiguration};
use grammers_session::storages::MemorySession;
use grammers_session::types::{DcOption, PeerId, PeerInfo, PeerKind, PeerRef, UpdateState, UpdatesState};
use grammers_session::updates::UpdatesLike;
use grammers_session::{Session, SessionData};
use tokio::sync::mpsc;

use crate::actions::{Action, gone, kind_of, mime, picture_path, portrait_path, safe_name};
use crate::hub::{Ad, FilmAds, Found, GroupInfo, Hit, Hub, Live, Member, Notice, Status, Vague};
use crate::pulse;
use crate::queue::{self, Carried, Letter, Refused};
use crate::store::{self, Kind, Msg, Shelf, delivery, role};

pub enum Command {
    /// Risposta a una richiesta di accesso: numero, codice o password.
    Input(String),
    /// L'altra strada proposta dalla schermata: il numero al posto del codice, o un'identità che esiste già al posto di una nuova.
    OtherWay,
    OpenChat(String),
    Act(Action),
}

/// Persone e chat già incontrate: Telegram vuole la loro chiave d'accesso, non solo il numero.
type Peers = Arc<Mutex<HashMap<String, PeerRef>>>;

fn known(peers: &Peers, id: &str) -> Option<PeerRef> {
    peers.lock().unwrap_or_else(|p| p.into_inner()).get(id).copied()
}

fn learn(peers: &Peers, id: String, peer: PeerRef) {
    peers.lock().unwrap_or_else(|p| p.into_inner()).insert(id, peer);
}

fn bad_key() -> &'static str {
    t!("Telegram non riconosce la chiave: controlla api_id e api_hash", "Telegram doesn't recognise the key: check api_id and api_hash")
}
const DIALOGS: usize = 300;
const HISTORY: usize = 60;
const MEMBERS: usize = 200;
const GALLERY: usize = 90;

/// Quanto si aspetta una risposta prima di dare per morto il collegamento.
const ANSWER: Duration = Duration::from_secs(15);
/// Per quanto vale l'elenco delle chat già scaricato: se cade la linea, i messaggi persi arrivano comunque da soli.
const FRESH: Duration = Duration::from_secs(3600);

/// Quello che resta tra un collegamento e il successivo.
#[derive(Default)]
struct Line {
    session: Option<Arc<PersistentSession>>,
    peers: Peers,
    /// Ultimo messaggio di ogni chat già compreso nel conto dei non letti dato da Telegram.
    counted: HashMap<String, i32>,
    loaded: Option<SystemTime>,
    open: Option<String>,
    /// Il collegamento è riuscito: la prossima attesa riparte da capo.
    reached: bool,
}

pub async fn run(hub: Arc<Hub>, account: String, mut commands: mpsc::UnboundedReceiver<Command>) {
    let mut line = Line::default();
    let mut pulse = pulse::listen();
    let mut pause = Duration::from_secs(1);
    loop {
        hub.set_status(&account, Status::Connecting);
        let Err(e) = connect(&hub, &account, &mut commands, &mut line, &mut pulse).await else { return };
        if !passing(&e) {
            return hub.set_status(&account, Status::Error(format!("{e:#}")));
        }
        eprintln!("telegram: collegamento perso, riprovo: {e:#}");
        hub.set_status(&account, Status::Connecting);
        if std::mem::take(&mut line.reached) {
            pause = Duration::from_secs(1);
        }
        // Appena torna la rete si riparte, senza finire l'attesa.
        tokio::select! {
            _ = tokio::time::sleep(pause) => pause = (pause * 2).min(Duration::from_secs(30)),
            _ = pulse.changed() => pause = Duration::from_secs(1),
        }
    }
}

/// Un guasto di rete o dei server passa da solo; un accesso revocato no.
fn passing(e: &anyhow::Error) -> bool {
    match e.downcast_ref::<InvocationError>() {
        Some(InvocationError::Rpc(rpc)) => rpc.code == 420 || rpc.code >= 500 || rpc.code < 0,
        Some(InvocationError::Io(_) | InvocationError::Transport(_) | InvocationError::Dropped(_)) => true,
        _ => false,
    }
}

/// Su una linea morta una richiesta può restare in sospeso per minuti.
async fn within<T>(limit: Duration, request: impl Future<Output = Result<T, InvocationError>>) -> Result<T, InvocationError> {
    let late = |_| Err(InvocationError::Io(std::io::Error::from(std::io::ErrorKind::TimedOut)));
    tokio::time::timeout(limit, request).await.unwrap_or_else(late)
}

async fn connect(
    hub: &Arc<Hub>,
    account: &str,
    commands: &mut mpsc::UnboundedReceiver<Command>,
    line: &mut Line,
    pulse: &mut tokio::sync::watch::Receiver<u64>,
) -> Result<()> {
    let api_id: i32 = hub.store.setting("tg_api_id").context(t!("manca api_id", "api_id is missing"))?.parse()?;
    let api_hash = hub.store.setting("tg_api_hash").context(t!("manca api_hash", "api_hash is missing"))?;
    let path = hub.dir.join(format!("{account}.session.json"));
    let session = match &line.session {
        Some(session) => session.clone(),
        None => line.session.insert(Arc::new(load_session(&path)?)).clone(),
    };

    let SenderPool { runner, mut updates, handle } = SenderPool::new(Arc::clone(&session), api_id);
    let client = Client::new(handle.clone());
    tokio::spawn(runner.run());

    let authorized = match within(ANSWER * 2, client.is_authorized()).await {
        // La chiave sbagliata si scopre già al primo contatto.
        Err(e) if e.is("*API_ID_INVALID") => bail!(bad_key()),
        other => other?,
    };
    if !authorized {
        let password = loop {
            match scan(hub, account, &client, (api_id, &api_hash), &mut updates, commands).await? {
                Scan::Done(auth) => {
                    welcome(&client, session.as_ref(), *auth).await?;
                    break None;
                }
                Scan::Password => {
                    let tl::enums::account::Password::Password(password) = client.invoke(&tl::functions::account::GetPassword {}).await?;
                    break Some(PasswordToken::new(password));
                }
                Scan::Elsewhere(dc) => {
                    // L'account sta su un altro server di Telegram: ci si sposta e si chiede un codice nuovo.
                    handle.disconnect_from_dc(session.home_dc_id()?);
                    session.set_home_dc_id(dc.0).await?;
                    match entered(client.invoke(&tl::functions::auth::ImportLoginToken { token: dc.1 }).await)? {
                        Scan::Done(auth) => {
                            welcome(&client, session.as_ref(), *auth).await?;
                            break None;
                        }
                        Scan::Password => {
                            let tl::enums::account::Password::Password(password) = client.invoke(&tl::functions::account::GetPassword {}).await?;
                            break Some(PasswordToken::new(password));
                        }
                        _ => {}
                    }
                }
                Scan::Phone => break by_phone(hub, account, &client, &api_hash, commands).await?,
                Scan::Shown(..) => {}
            }
        };
        if let Some(password) = password {
            unlock(hub, account, &client, password, commands).await?;
        }
    }
    save_session(&path, session.as_ref()).await?;

    if line.loaded.is_none_or(|at| at.elapsed().map_or(true, |age| age > FRESH)) {
        if line.loaded.is_none() {
            hub.set_status(account, Status::Syncing(t!("Scarico le chat…", "Downloading chats…").into()));
        }
        line.counted = load_dialogs(hub, account, &client, &line.peers).await?;
        line.loaded = Some(SystemTime::now());
        save_session(&path, session.as_ref()).await?;
    }
    let peers = line.peers.clone();
    line.reached = true;
    pulse.mark_unchanged();
    hub.set_status(account, Status::Online);
    // La chat che si sta guardando si completa subito.
    if let Some(chat) = line.open.clone()
        && let Some(peer) = known(&peers, &chat)
    {
        refresh(hub, account, &client, &peers, &chat, peer).await?;
    }

    let mut updates = client
        .stream_updates(updates, UpdatesConfiguration { catch_up: true })
        .await
        .map_err(|e| anyhow!("{e}"))?;
    // Finiscono con questo collegamento: al prossimo la coda riparte da dove era rimasta.
    let carrier = Arc::new(Work { hub: hub.clone(), account: account.into(), client: client.clone(), peers: peers.clone() });
    let mut lines = tokio::task::JoinSet::new();
    for bulky in [false, true] {
        lines.spawn(queue::run(hub.clone(), account.to_string(), carrier.clone(), bulky));
    }
    queue::renew(hub, account);
    if let Ok(dir) = hub.media_dir(account) {
        let _ = std::fs::remove_dir_all(dir.join(ADS));
    }
    let mut autosave = tokio::time::interval(Duration::from_secs(60));
    let lost = loop {
        tokio::select! {
            update = updates.next() => match match update { Ok(update) => update, Err(e) => break e } {
                update @ (Update::NewMessage(_) | Update::MessageEdited(_)) => {
                    let fresh = matches!(update, Update::NewMessage(_));
                    let (Update::NewMessage(message) | Update::MessageEdited(message)) = update else { continue };
                    let chat = message.peer_id().to_string();
                    if let Some(peer) = message.peer()
                        && (known(&peers, &chat).is_none() || !hub.store.has_chat(account, &chat))
                    {
                        if let Ok(Some(reference)) = peer.to_ref().await {
                            learn(&peers, chat.clone(), reference);
                        }
                        let name = peer.name().unwrap_or_default().to_string();
                        let role = role_of(peer);
                        hub.save(account, hub.store.batch(|c| {
                            store::put_chat(c, account, &chat, Some(&name), 0, None)?;
                            store::put_role(c, account, &chat, role, "")
                        }));
                    }
                    if let Some(mut msg) = convert(&message) {
                        quoted(hub, account, &chat, &message, &mut msg);
                        learn_sender(&peers, &message).await;
                        let new = line.counted.get(&chat).is_none_or(|last| message.id() > *last);
                        let mut reacted = Vec::new();
                        hub.save(account, hub.store.batch(|c| {
                            keep_sender(c, account, &message)?;
                            store::put_message(c, account, &chat, &msg, new)?;
                            // Se risponde qualcuno trovato cercando, la chat è vera. Ai canali invece ci si iscrive.
                            if message.peer_id().kind() == PeerKind::User { store::settle(c, account, &chat)?; }
                            reacted = keep_reactions(c, account, &chat, &msg.id, reactions_of(&message))?;
                            if msg.edited { store::edit(c, account, &chat, &msg.id, &msg.text) } else { Ok(()) }
                        }));
                        if !reacted.is_empty() {
                            let work = Work { hub: hub.clone(), account: account.into(), client: client.clone(), peers: peers.clone() };
                            let (chat, id) = (chat.clone(), msg.id.clone());
                            tokio::spawn(async move { work.reacted(&chat, &id, reacted).await });
                        }
                        if fresh && !msg.from_me {
                            hub.incoming(account, &chat, &msg.id, msg.ts, &hub.store.name(account, &msg.sender), &msg.summary());
                        }
                    }
                }
                Update::MessageDeleted(gone) => {
                    let channel = gone.channel_id().and_then(PeerId::channel).map(|id| id.to_string());
                    let ids: Vec<_> = gone.messages().iter().map(|id| number(*id)).collect();
                    hub.save(account, hub.store.forget_ids(account, channel.as_deref(), &ids));
                }
                Update::Raw(update) => {
                    if let tl::enums::Update::MessageReactions(update) = &update.raw {
                        let (chat, id) = (PeerId::from(&update.peer).to_string(), number(update.msg_id));
                        let mut reacted = Vec::new();
                        hub.save(account, hub.store.batch(|c| {
                            reacted = keep_reactions(c, account, &chat, &id, Some(&update.reactions))?;
                            Ok(())
                        }));
                        if !reacted.is_empty() {
                            let work = Work { hub: hub.clone(), account: account.into(), client: client.clone(), peers: peers.clone() };
                            tokio::spawn(async move { work.reacted(&chat, &id, reacted).await });
                        }
                    }
                    progress(hub, account, &update.raw);
                    // Che ha letto lo dice da solo, a che ora no.
                    if let tl::enums::Update::ReadHistoryOutbox(read) = &update.raw {
                        let chat = PeerId::from(&read.peer).to_string();
                        let work = Work { hub: hub.clone(), account: account.into(), client: client.clone(), peers: peers.clone() };
                        tokio::spawn(async move { work.execute(Action::ReadTime { chat, id: None }).await });
                    }
                }
                _ => {}
            },
            command = commands.recv() => match command {
                Some(Command::OpenChat(chat)) => if let Some(peer) = known(&peers, &chat) {
                    line.open = Some(chat.clone());
                    if hub.store.chat(account, &chat).is_some_and(|c| c.is_channel() || c.role == role::TELEGRAM_BOT) {
                        let work = Work { hub: hub.clone(), account: account.into(), client: client.clone(), peers: peers.clone() };
                        let chat = chat.clone();
                        tokio::spawn(async move { work.execute(Action::Ads { chat }).await });
                    }
                    if let Err(e) = refresh(hub, account, &client, &peers, &chat, peer).await { break e }
                    let work = Work { hub: hub.clone(), account: account.into(), client: client.clone(), peers: peers.clone() };
                    tokio::spawn(async move { work.execute(Action::Open { chat }).await });
                },
                Some(Command::Input(_) | Command::OtherWay) => {}
                Some(Command::Act(action)) => {
                    let work = Work { hub: hub.clone(), account: account.into(), client: client.clone(), peers: peers.clone() };
                    // Uno scaricamento lungo non deve fermare l'arrivo dei messaggi.
                    tokio::spawn(async move {
                        match action {
                            Action::Asked { ticket, action } => work.hub.hear(ticket, work.execute(*action)).await,
                            action => work.execute(action).await,
                        }
                    });
                }
                None => return Ok(()),
            },
            _ = autosave.tick() => {
                updates.sync_update_state().await.map_err(|e| anyhow!("{e}"))?;
                save_session(&path, session.as_ref()).await?;
                // Una linea caduta senza preavviso si scopre solo chiedendo qualcosa.
                if let Err(e) = alive(&client).await { break e }
            }
            beat = pulse.changed() => {
                beat?;
                if let Err(e) = alive(&client).await { break e }
            }
        }
    };
    // Si riparte dall'ultimo messaggio visto: il resto lo rimanda Telegram.
    updates.sync_update_state().await.map_err(|e| anyhow!("{e}"))?;
    save_session(&path, session.as_ref()).await?;
    Err(lost.into())
}

/// Un errore su una chat non chiude il collegamento; il silenzio sì.
async fn refresh(hub: &Hub, account: &str, client: &Client, peers: &Peers, chat: &str, peer: PeerRef) -> Result<(), InvocationError> {
    within(ANSWER * 2, async {
        if let Err(e) = load_history(hub, account, client, peers, chat, peer).await {
            eprintln!("telegram: cronologia non disponibile: {e:#}");
        }
        Ok(())
    })
    .await
}

async fn alive(client: &Client) -> Result<(), InvocationError> {
    within(ANSWER, client.invoke(&tl::functions::updates::GetState {})).await.map(drop)
}

/// Gli id crescono: a larghezza fissa restano ordinati anche come testo.
fn number(id: i32) -> String {
    format!("{id:010}")
}

/// In linea, oppure quando lo è stato.
fn seen(live: &mut Live, status: &tl::enums::UserStatus) {
    use tl::enums::UserStatus as S;
    (live.online, live.expires, live.last_seen, live.vague) = match status {
        S::Online(now) => (true, now.expires.into(), None, None),
        S::Offline(then) => (false, 0, Some(then.was_online.into()), None),
        S::Recently(_) => (false, 0, None, Some(Vague::Recently)),
        S::LastWeek(_) => (false, 0, None, Some(Vague::Week)),
        S::LastMonth(_) => (false, 0, None, Some(Vague::Month)),
        S::Empty => (false, 0, None, None),
    };
}

/// Fin dove hanno letto gli altri, e che cosa si è letto o silenziato da un altro dispositivo.
fn progress(hub: &Hub, account: &str, update: &tl::enums::Update) {
    use tl::enums::Update as U;
    let channel = |id| PeerId::channel(id).map(|p| p.to_string()).unwrap_or_default();
    let peer = |p: &tl::enums::Peer| PeerId::from(p).to_string();
    let saved = match update {
        U::ReadHistoryOutbox(u) => hub.store.read_up_to(account, &peer(&u.peer), &number(u.max_id)),
        U::UserStatus(u) => {
            let chat = PeerId::user(u.user_id).map(|p| p.to_string()).unwrap_or_default();
            hub.update_live(account, &chat, |live| seen(live, &u.status));
            return;
        }
        U::ReadChannelOutbox(u) => hub.store.read_up_to(account, &channel(u.channel_id), &number(u.max_id)),
        U::ReadHistoryInbox(u) => hub.store.set_unread(account, &peer(&u.peer), u.still_unread_count.into()),
        U::ReadChannelInbox(u) => hub.store.set_unread(account, &channel(u.channel_id), u.still_unread_count.into()),
        // Silenziata o riattivata da un altro dispositivo.
        U::NotifySettings(tl::types::UpdateNotifySettings { peer: tl::enums::NotifyPeer::Peer(who), notify_settings }) => {
            let tl::enums::PeerNotifySettings::Settings(notify) = notify_settings;
            hub.store.set_muted(account, &peer(&who.peer), muted_until(notify.mute_until.unwrap_or(0)))
        }
        _ => return,
    };
    hub.save(account, saved);
}

/// Il messaggio a cui si risponde, se è già in archivio.
fn quoted(hub: &Hub, account: &str, chat: &str, message: &Message, msg: &mut Msg) {
    if let Some(id) = message.reply_to_message_id()
        && let Some(original) = hub.store.message(account, chat, &number(id))
    {
        msg.quote_text = original.summary();
        msg.quote_sender = if original.from_me { store::ME.into() } else { original.sender };
        msg.quote_id = original.id;
    }
}

pub async fn ask(hub: &Hub, account: &str, status: Status, commands: &mut mpsc::UnboundedReceiver<Command>) -> Result<String> {
    hub.set_status(account, status);
    loop {
        match commands.recv().await.context(t!("accesso annullato", "sign-in cancelled"))? {
            Command::Input(text) if !text.trim().is_empty() => {
                hub.set_status(account, Status::Connecting);
                return Ok(text.trim().to_string());
            }
            _ => {}
        }
    }
}

/// A che punto è l'accesso con il codice da inquadrare.
enum Scan {
    Done(Box<tl::types::auth::Authorization>),
    /// Ha la verifica in due passaggi.
    Password,
    Elsewhere((i32, Vec<u8>)),
    /// Il codice da mostrare e quando scade.
    Shown(Vec<u8>, i32),
    Phone,
}

fn entered(answer: Result<tl::enums::auth::LoginToken, InvocationError>) -> Result<Scan> {
    use tl::enums::auth::{Authorization, LoginToken};
    Ok(match answer {
        Ok(LoginToken::Token(t)) => Scan::Shown(t.token, t.expires),
        Ok(LoginToken::MigrateTo(t)) => Scan::Elsewhere((t.dc_id, t.token)),
        Ok(LoginToken::Success(t)) => match t.authorization {
            Authorization::Authorization(auth) => Scan::Done(Box::new(auth)),
            Authorization::SignUpRequired(_) => bail!(t!("Questo numero non ha ancora un account Telegram", "This number doesn't have a Telegram account yet")),
        },
        Err(e) if e.is("SESSION_PASSWORD_NEEDED") => Scan::Password,
        Err(e) if e.is("*API_ID_INVALID") => bail!(bad_key()),
        Err(e) => bail!("{e}"),
    })
}

/// Mostra il codice e lo rinnova finché qualcuno lo inquadra.
async fn scan(
    hub: &Hub,
    account: &str,
    client: &Client,
    (api_id, api_hash): (i32, &str),
    updates: &mut mpsc::Receiver<UpdatesLike>,
    commands: &mut mpsc::UnboundedReceiver<Command>,
) -> Result<Scan> {
    loop {
        let request = tl::functions::auth::ExportLoginToken { api_id, api_hash: api_hash.into(), except_ids: Vec::new() };
        let (token, expires) = match entered(client.invoke(&request).await)? {
            Scan::Shown(token, expires) => (token, expires),
            other => return Ok(other),
        };
        hub.set_status(account, Status::Qr(login_link(&token)));
        let left = (i64::from(expires) - jiff::Timestamp::now().as_second()).clamp(5, 30);
        let expired = tokio::time::sleep(Duration::from_secs(left as u64));
        tokio::pin!(expired);
        loop {
            tokio::select! {
                () = &mut expired => break,
                update = updates.recv() => if scanned(&update.context(t!("collegamento interrotto", "connection interrupted"))?) { break },
                command = commands.recv() => match command.context(t!("accesso annullato", "sign-in cancelled"))? {
                    Command::OtherWay => return Ok(Scan::Phone),
                    _ => {}
                },
            }
        }
    }
}

fn login_link(token: &[u8]) -> String {
    format!("tg://login?token={}", BASE64_URL_SAFE_NO_PAD.encode(token))
}

/// Telegram avvisa appena il telefono conferma.
fn scanned(update: &UpdatesLike) -> bool {
    use tl::enums::{Update::LoginToken, Updates};
    match update {
        UpdatesLike::Updates(Updates::UpdateShort(short)) => matches!(short.update, LoginToken),
        UpdatesLike::Updates(Updates::Updates(all)) => all.updates.iter().any(|u| matches!(u, LoginToken)),
        UpdatesLike::Updates(Updates::Combined(all)) => all.updates.iter().any(|u| matches!(u, LoginToken)),
        _ => false,
    }
}

/// Ciò che la libreria fa da sola con il numero di telefono: ricordare chi siamo e da dove riprendere.
async fn welcome(client: &Client, session: &PersistentSession, auth: tl::types::auth::Authorization) -> Result<()> {
    let state = client.invoke(&tl::functions::updates::GetState {}).await.ok();
    let user = User::from_raw(client, auth.user);
    let reference = user.to_ref().await.map_err(|e| anyhow!("{e}"))?.context(t!("account senza chiave", "account without a key"))?;
    let me = PeerInfo::User { id: user.id().bare_id().context(t!("account senza numero", "account without a number"))?, auth: Some(reference.auth), bot: Some(user.is_bot()), is_self: Some(true) };
    session.cache_peer(me).await?;
    if let Some(tl::enums::updates::State::State(s)) = state {
        session.set_update_state(UpdateState::All(UpdatesState { pts: s.pts, qts: s.qts, date: s.date, seq: s.seq, channels: Vec::new() })).await?;
    }
    Ok(())
}

/// Con il numero e il codice ricevuto. Restituisce la password da chiedere, se c'è.
async fn by_phone(
    hub: &Hub,
    account: &str,
    client: &Client,
    api_hash: &str,
    commands: &mut mpsc::UnboundedReceiver<Command>,
) -> Result<Option<PasswordToken>> {
    let phone = ask(hub, account, Status::NeedPhone, commands).await?;
    let token = client.request_login_code(&phone, api_hash).await?;
    loop {
        let code = ask(hub, account, Status::NeedCode, commands).await?;
        match client.sign_in(&token, &code).await {
            Ok(_) => return Ok(None),
            Err(SignInError::PasswordRequired(password)) => return Ok(Some(password)),
            Err(SignInError::InvalidCode) => {} // si richiede di nuovo
            Err(e) => return Err(anyhow!("{e}")),
        }
    }
}

async fn unlock(
    hub: &Hub,
    account: &str,
    client: &Client,
    mut password: PasswordToken,
    commands: &mut mpsc::UnboundedReceiver<Command>,
) -> Result<()> {
    loop {
        let hint = password.hint().unwrap_or_default().to_string();
        let answer = ask(hub, account, Status::NeedPassword(hint), commands).await?;
        match client.check_password(password, answer).await {
            Ok(_) => return Ok(()),
            Err(SignInError::InvalidPassword(again)) => password = again,
            Err(e) => return Err(anyhow!("{e}")),
        }
    }
}

async fn load_dialogs(hub: &Hub, account: &str, client: &Client, peers: &Peers) -> Result<HashMap<String, i32>> {
    let mut counted = HashMap::new();
    let mut dialogs = client.iter_dialogs().limit(DIALOGS);
    while let Some(dialog) = within(ANSWER * 6, dialogs.next()).await? {
        let id = dialog.peer_id().to_string();
        learn(peers, id.clone(), dialog.peer_ref());
        if let Peer::User(user) = dialog.peer() {
            hub.update_live(account, &id, |live| seen(live, user.status()));
        }
        let mut unread = None;
        let mut read = 0;
        let (mut pinned, mut archived, mut muted) = (false, false, 0);
        if let tl::enums::Dialog::Dialog(d) = &dialog.raw {
            unread = Some(i64::from(d.unread_count));
            read = d.read_outbox_max_id;
            pinned = d.pinned;
            archived = d.folder_id == Some(1);
            let tl::enums::PeerNotifySettings::Settings(notify) = &d.notify_settings;
            muted = muted_until(notify.mute_until.unwrap_or(0));
        }
        let role = role_of(dialog.peer());
        let title = dialog.peer().name().unwrap_or_default().to_string();
        let last = dialog.last_message.as_ref().and_then(convert);
        if let Some(message) = &dialog.last_message {
            counted.insert(id.clone(), message.id());
        }
        let new = hub.store.chat(account, &id).is_none();
        let saved = hub.store.batch(|c| {
            if let Some(message) = &dialog.last_message {
                keep_sender(c, account, message)?;
            }
            if let Some(msg) = &last {
                store::put_message(c, account, &id, msg, false)?;
                keep_reactions(c, account, &id, &msg.id, dialog.last_message.as_ref().and_then(reactions_of))?;
            }
            store::put_chat(c, account, &id, Some(&title), 0, unread)?;
            store::settle(c, account, &id)?;
            store::put_role(c, account, &id, role, "")
        });
        hub.save(account, saved);
        hub.save(account, hub.store.read_up_to(account, &id, &number(read)));
        // Le chat in alto le decide Piuma: da Telegram si prende solo il punto di partenza.
        if new && pinned {
            hub.save(account, hub.store.set_pinned(account, &id, true));
        }
        hub.save(account, hub.store.set_archived(account, &id, archived));
        hub.save(account, hub.store.set_muted(account, &id, muted));
    }
    Ok(counted)
}

async fn load_history(hub: &Hub, account: &str, client: &Client, peers: &Peers, chat: &str, peer: PeerRef) -> Result<()> {
    let mut history = client.iter_messages(peer).limit(HISTORY);
    let mut found = Vec::new();
    while let Some(message) = history.next().await? {
        learn_sender(peers, &message).await;
        found.push(message);
    }
    hub.save(
        account,
        hub.store.batch(|c| {
            for message in &found {
                keep_sender(c, account, message)?;
                if let Some(msg) = convert(message) {
                    store::put_message(c, account, chat, &msg, false)?;
                    keep_reactions(c, account, chat, &msg.id, reactions_of(message))?;
                }
            }
            Ok(())
        }),
    );
    // Con tutti i messaggi in archivio si trovano anche quelli a cui si risponde.
    for message in &found {
        let mut msg = Msg::default();
        quoted(hub, account, chat, message, &mut msg);
        if !msg.quote_id.is_empty() {
            hub.save(account, hub.store.set_quote(account, chat, &number(message.id()), &msg));
        }
    }
    Ok(())
}

fn reactions_of(message: &Message) -> Option<&tl::enums::MessageReactions> {
    match &message.raw {
        tl::enums::Message::Message(m) => m.reactions.as_ref(),
        tl::enums::Message::Service(m) => m.reactions.as_ref(),
        tl::enums::Message::Empty(_) => None,
    }
}

/// L'emoji di una reazione. Quelle disegnate da Telegram e le stelle a pagamento Piuma non le ha: mette un segno al loro posto.
fn emoji_of(reaction: &tl::enums::Reaction) -> Option<String> {
    match reaction {
        tl::enums::Reaction::Emoji(r) => Some(r.emoticon.clone()),
        tl::enums::Reaction::CustomEmoji(_) => Some("✨".into()),
        tl::enums::Reaction::Paid => Some("⭐".into()),
        tl::enums::Reaction::Empty => None,
    }
}

fn reactor(found: &tl::enums::MessagePeerReaction) -> Option<(String, String)> {
    let tl::enums::MessagePeerReaction::Reaction(r) = found;
    let who = if r.my { store::ME.into() } else { PeerId::from(&r.peer_id).to_string() };
    Some((who, emoji_of(&r.reaction)?))
}

/// Mette in archivio le reazioni di un messaggio. Restituisce quelle nuove ai messaggi dell'utente: chi, con che cosa e quando.
fn keep_reactions(
    c: &rusqlite::Connection,
    account: &str,
    chat: &str,
    id: &str,
    found: Option<&tl::enums::MessageReactions>,
) -> rusqlite::Result<Vec<(String, String, i64)>> {
    let Some(tl::enums::MessageReactions::Reactions(found)) = found else {
        return store::set_reactions(c, account, chat, id, &[], Some(&[])).map(|_| Vec::new());
    };
    let recent = found.recent_reactions.as_deref().unwrap_or_default();
    let mut people: Vec<_> = recent.iter().filter_map(reactor).collect();
    let mut totals: Vec<(String, i64)> = Vec::new();
    for tl::enums::ReactionCount::Count(r) in &found.results {
        let Some(emoji) = emoji_of(&r.reaction) else { continue };
        if r.chosen_order.is_some() && !people.iter().any(|(who, _)| who == store::ME) {
            people.push((store::ME.into(), emoji.clone()));
        }
        match totals.iter_mut().find(|(e, _)| *e == emoji) {
            Some((_, count)) => *count += i64::from(r.count),
            None => totals.push((emoji, r.count.into())),
        }
    }
    // Nella forma ridotta Telegram non dice quale ha scelto l'utente: resta quella che si sapeva.
    if found.min
        && !people.iter().any(|(who, _)| who == store::ME)
        && let Some(emoji) = store::own_reaction(c, account, chat, id)?.filter(|e| totals.iter().any(|(t, _)| t == e))
    {
        people.push((store::ME.into(), emoji));
    }
    let new = store::set_reactions(c, account, chat, id, &people, Some(&totals))?;
    // "Da leggere" sono solo le reazioni ai propri messaggi.
    let mine = recent.iter().filter_map(|r| {
        let tl::enums::MessagePeerReaction::Reaction(raw) = r;
        reactor(r).filter(|pair| raw.unread && new.contains(pair)).map(|(who, emoji)| (who, emoji, raw.date.into()))
    });
    Ok(mine.collect())
}

async fn learn_sender(peers: &Peers, message: &Message) {
    if let Some(peer) = message.sender()
        && known(peers, &peer.id().to_string()).is_none()
        && let Ok(Some(reference)) = peer.to_ref().await
    {
        learn(peers, peer.id().to_string(), reference);
    }
}

fn keep_sender(c: &rusqlite::Connection, account: &str, message: &Message) -> rusqlite::Result<()> {
    match message.sender() {
        Some(peer) => store::put_name(c, account, &peer.id().to_string(), peer.name().unwrap_or_default(), 1),
        None => Ok(()),
    }
}

/// Il numero e l'ora che Telegram ha dato al messaggio appena inviato.
fn numbered(updates: &tl::enums::Updates, random_id: i64) -> Option<(i32, i64)> {
    use tl::enums::{Update as U, Updates};
    let (list, date) = match updates {
        Updates::UpdateShortSentMessage(sent) => return Some((sent.id, sent.date.into())),
        Updates::Updates(all) => (&all.updates, all.date),
        Updates::Combined(all) => (&all.updates, all.date),
        _ => return None,
    };
    let id = list.iter().find_map(|u| match u {
        U::MessageId(given) if given.random_id == random_id => Some(given.id),
        _ => None,
    })?;
    Some((id, date.into()))
}

impl queue::Carrier for Work {
    async fn carry(&self, letter: &Letter) -> Result<Carried> {
        let (store, account, chat) = (&self.hub.store, self.account.as_str(), letter.chat.as_str());
        let updates = match self.post(letter).await {
            Ok(updates) => Some(updates),
            // Era già arrivato, e si era persa la risposta: quello vero lo rimanda Telegram.
            Err(e) if e.downcast_ref::<InvocationError>().is_some_and(|e| e.is("RANDOM_ID_DUPLICATE")) => None,
            Err(e) => {
                // Un guasto della rete o dei server passa; un rifiuto no, e insistere quando si è scritto troppo peggiora le cose.
                let refusal = matches!(e.downcast_ref::<InvocationError>(), Some(InvocationError::Rpc(rpc)) if (0..500).contains(&rpc.code));
                return Err(if refusal { Refused(human(&e)).into() } else { e });
            }
        };
        let given = updates.and_then(|u| numbered(&u, queue::seal(&letter.id)?));
        store.batch(|c| {
            if let Some((id, date)) = given {
                // Può essere già arrivato da solo, come succede dopo una riconnessione.
                let moved = c.execute(
                    "UPDATE OR IGNORE messages SET id=?4, ts=?5, status=1 WHERE account=?1 AND chat=?2 AND id=?3",
                    (account, chat, &letter.id, number(id), date),
                )?;
                if moved == 0 {
                    c.execute(
                        "UPDATE events SET detail=?3 WHERE account=?1 AND chat=?2 AND msg=?4 AND kind='message.sent'",
                        (account, chat, &letter.id, number(id)),
                    )?;
                }
            }
            store::settle(c, account, chat)?;
            c.execute("DELETE FROM messages WHERE account=?1 AND chat=?2 AND id=?3", [account, chat, &letter.id])?;
            Ok(())
        })?;
        Ok(Carried::Sent)
    }
}

fn role_of(peer: &Peer) -> i64 {
    match peer {
        Peer::Group(_) => role::TELEGRAM_GROUP,
        Peer::Channel(_) => role::TELEGRAM_CHANNEL,
        Peer::User(user) if user.is_bot() => role::TELEGRAM_BOT,
        _ => role::PLAIN,
    }
}

/// Telegram indica "per sempre" con una data lontanissima.
fn muted_until(seconds: i32) -> i64 {
    if seconds == i32::MAX { -1 } else { i64::from(seconds) * 1000 }
}

/// Cartella delle immagini degli annunci: si svuota a ogni avvio.
const ADS: &str = "annunci";

struct Work {
    hub: Arc<Hub>,
    account: String,
    client: Client,
    peers: Peers,
}

impl Work {
    async fn execute(&self, action: Action) {
        // Le foto del profilo si chiedono da sole: se mancano restano le iniziali.
        let quiet = matches!(action, Action::Ads { .. } | Action::FilmAds { .. } | Action::AdView { .. } | Action::AdClick { .. } | Action::Picture { .. } | Action::Reactors { .. } | Action::Open { .. } | Action::ReadTime { .. } | Action::Gallery { .. } | Action::Info { .. } | Action::Read { .. } | Action::Typing { .. } | Action::Download { auto: true, .. });
        let silent = matches!(action, Action::Typing { .. } | Action::ShowOnline { .. } | Action::AdView { .. } | Action::AdClick { .. });
        match self.act(action).await {
            Ok(()) if silent => {}
            Ok(()) => self.hub.changed(),
            Err(e) if quiet => eprintln!("telegram: {e:#}"),
            Err(e) => self.hub.notify(Notice::Failed(format!("Telegram: {}", human(&e)))),
        }
    }

    /// Il file caricato, pronto per Telegram.
    async fn media(&self, path: &Path, as_document: bool, voice: Option<(u32, &[u8])>) -> Result<tl::enums::InputMedia> {
        tokio::fs::metadata(path).await.map_err(gone)?;
        let extension = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
        let kind = if voice.is_some() { Kind::Voice } else if as_document { Kind::Document } else { kind_of(&extension) };
        let file = self.client.upload_file(path).await.context(t!("file non caricato", "file not uploaded"))?.raw;
        // Le GIF qui restano com'è il file: Telegram le anima da sé.
        if kind == Kind::Image {
            return Ok(tl::types::InputMediaUploadedPhoto { spoiler: false, live_photo: false, file, stickers: None, ttl_seconds: None, video: None }.into());
        }
        let file_name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let mut attributes = vec![Attribute::FileName(file_name).into()];
        if let Some((seconds, wave)) = voice {
            attributes.push(Attribute::Voice { duration: Duration::from_secs(seconds.into()), waveform: Some(five_bits(wave)) }.into());
        } else if kind == Kind::Video {
            let source = path.to_path_buf();
            let frame = tokio::task::spawn_blocking(move || crate::clip::still(&source)).await?;
            let (w, h) = frame.map_or((0, 0), |f| (f.width() as i32, f.height() as i32));
            attributes.push(Attribute::Video { round_message: false, supports_streaming: true, duration: Duration::ZERO, w, h }.into());
        }
        Ok(tl::types::InputMediaUploadedDocument {
            nosound_video: false,
            force_file: false,
            spoiler: false,
            file,
            thumb: None,
            mime_type: if voice.is_some() { "audio/ogg" } else { mime(&extension) }.into(),
            attributes,
            stickers: None,
            video_cover: None,
            video_timestamp: None,
            ttl_seconds: None,
        }
        .into())
    }

    /// Le persone taggate, con la chiave che Telegram chiede per ciascuna.
    fn tagged(&self, text: &str, mentions: &[String]) -> Option<Vec<tl::enums::MessageEntity>> {
        let known = |tag| {
            let tl::enums::MessageEntity::MentionName(tag) = tag else { return None };
            let user_id = (&known(&self.peers, &tag.user_id.to_string())?).into();
            Some(tl::types::InputMessageEntityMentionName { offset: tag.offset, length: tag.length, user_id }.into())
        };
        let found: Vec<_> = tags(text, mentions).into_iter().filter_map(known).collect();
        (!found.is_empty()).then_some(found)
    }

    /// Invia con un numero scelto da qui: se la risposta si perde e si riprova, Telegram riconosce il doppione.
    async fn post(&self, letter: &Letter) -> Result<tl::enums::Updates> {
        let (text, quote, mentions, media): (_, _, &[String], _) = match &letter.action {
            Action::Text { text, quote, mentions, .. } => (text.clone(), quote, mentions, None),
            Action::File { path, caption, as_document, quote, mentions, .. } => (caption.clone(), quote, mentions, Some(self.media(path, *as_document, None).await?)),
            Action::Voice { path, seconds, waveform, .. } => (String::new(), &None, &[], Some(self.media(path, false, Some((*seconds, waveform))).await?)),
            _ => bail!(Refused(t!("questo su Telegram non si può inviare", "this can't be sent on Telegram").into())),
        };
        let peer = (&self.peer(&letter.chat)?).into();
        let random_id = queue::seal(&letter.id).context("numero")?;
        let (text, mut entities) = dressed(&text);
        entities.extend(self.tagged(&text, mentions).unwrap_or_default());
        let entities = (!entities.is_empty()).then_some(entities);
        let reply_to = quote.as_ref().and_then(|id| id.parse().ok()).map(|reply_to_msg_id| {
            tl::types::InputReplyToMessage {
                reply_to_msg_id,
                top_msg_id: None,
                reply_to_peer_id: None,
                quote_text: None,
                quote_entities: None,
                quote_offset: None,
                monoforum_peer_id: None,
                todo_item_id: None,
                poll_option: None,
                quote_rich: None,
            }
            .into()
        });
        if !queue::wanted(&self.hub.store, &self.account, letter) {
            bail!(Refused(t!("eliminato prima di partire", "deleted before it was sent").into()));
        }
        Ok(match media {
            None => {
                let request = tl::functions::messages::SendMessage {
                    no_webpage: true,
                    silent: false,
                    background: false,
                    clear_draft: false,
                    noforwards: false,
                    update_stickersets_order: false,
                    invert_media: false,
                    allow_paid_floodskip: false,
                    peer,
                    reply_to,
                    message: text,
                    random_id,
                    reply_markup: None,
                    entities,
                    schedule_date: None,
                    schedule_repeat_period: None,
                    send_as: None,
                    quick_reply_shortcut: None,
                    effect: None,
                    allow_paid_stars: None,
                    suggested_post: None,
                    rich_message: None,
                };
                within(ANSWER * 2, self.client.invoke(&request)).await?
            }
            Some(media) => {
                let request = tl::functions::messages::SendMedia {
                    silent: false,
                    background: false,
                    clear_draft: false,
                    noforwards: false,
                    update_stickersets_order: false,
                    invert_media: false,
                    allow_paid_floodskip: false,
                    peer,
                    reply_to,
                    media,
                    message: text,
                    random_id,
                    reply_markup: None,
                    entities,
                    schedule_date: None,
                    schedule_repeat_period: None,
                    send_as: None,
                    quick_reply_shortcut: None,
                    effect: None,
                    allow_paid_stars: None,
                    suggested_post: None,
                };
                within(ANSWER * 4, self.client.invoke(&request)).await?
            }
        })
    }

    fn peer(&self, id: &str) -> Result<PeerRef> {
        known(&self.peers, id).context(t!("persona o chat non ancora caricata", "person or chat not loaded yet"))
    }

    async fn act(&self, action: Action) -> Result<()> {
        let (client, store, account) = (&self.client, &self.hub.store, self.account.as_str());
        match action {
            Action::Info { chat } => self.info(&chat).await?,
            Action::Open { chat } => self.meet(&chat).await?,
            Action::ReadTime { chat, id } => self.read_time(&chat, id).await?,
            Action::Edit { chat, id, text } => {
                let (plain, entities) = dressed(&text);
                client.edit_message(self.peer(&chat)?, id.parse()?, InputMessage::new().text(plain).fmt_entities(entities)).await?;
                store.edit(account, &chat, &id, &text)?;
            }
            Action::Revoke { chat, id } => {
                client.delete_messages(self.peer(&chat)?, &[id.parse()?]).await?;
                store.forget_message(account, &chat, &id)?;
            }
            Action::DeleteForMe { chat, id } => {
                // Un messaggio mai partito esiste solo qui.
                if let Ok(number) = id.parse::<i32>() {
                    if self.peer(&chat)?.id.kind() == PeerKind::Channel {
                        bail!(t!("in questo gruppo un messaggio si può eliminare solo per tutti", "in this group a message can only be deleted for everyone"));
                    }
                    client.invoke(&tl::functions::messages::DeleteMessages { revoke: false, id: vec![number] }).await?;
                }
                store.forget_message(account, &chat, &id)?;
            }
            Action::React { chat, id, emoji } => {
                // Telegram scrive ❤ senza il segno che lo colora: così si somma a quelli degli altri.
                let emoji = emoji.trim_end_matches('\u{fe0f}');
                let reaction = if emoji.is_empty() { InputReactions::remove() } else { emoji.into() };
                client.send_reactions(self.peer(&chat)?, id.parse()?, reaction).await?;
                store.react(account, &chat, &id, store::ME, emoji)?;
            }
            Action::Reactors { chat, id } => self.reactors(&chat, &id).await?,
            Action::Forward { chat, id, to } => {
                for target in &to {
                    let sent = client.forward_messages(self.peer(target)?, &[id.parse()?], self.peer(&chat)?).await?;
                    for msg in sent.iter().flatten().filter_map(convert) {
                        store.put_message(account, target, &msg, false)?;
                    }
                }
                self.hub.notify(Notice::Done(t!("Messaggio inoltrato", "Message forwarded").into()));
            }
            Action::PinMessage { chat, id, on: false } => {
                client.unpin_message(self.peer(&chat)?, id.parse()?).await?;
                self.hub.notify(Notice::Done(t!("Messaggio non più fissato", "Message unpinned").into()));
            }
            Action::PinMessage { chat, id, on: true } => {
                client.pin_message(self.peer(&chat)?, id.parse()?).await?;
                self.hub.notify(Notice::Done(t!("Messaggio fissato nella chat", "Message pinned in the chat").into()));
            }
            Action::Read { chat } => {
                store.set_unread(account, &chat, 0)?;
                self.hub.changed();
                let peer = self.peer(&chat)?;
                client.mark_as_read(peer).await?;
                let dialog = tl::types::InputDialogPeer { peer: (&peer).into() }.into();
                client.invoke(&tl::functions::messages::MarkDialogUnread { unread: false, parent_peer: None, peer: dialog }).await?;
            }
            Action::MarkUnread { chat } => {
                let dialog = tl::types::InputDialogPeer { peer: (&self.peer(&chat)?).into() }.into();
                client.invoke(&tl::functions::messages::MarkDialogUnread { unread: true, parent_peer: None, peer: dialog }).await?;
                store.set_unread(account, &chat, -1)?;
            }
            Action::ShowOnline { on } => {
                client.invoke(&tl::functions::account::UpdateStatus { offline: !on }).await?;
            }
            Action::Ads { chat } => self.ads(&chat).await?,
            Action::FilmAds { chat, id } => self.film_ads(&chat, &id).await?,
            Action::Find { text } => self.find(text).await,
            Action::Follow { chat } => {
                client.join_chat(self.peer(&chat)?).await?;
                store.batch(|c| store::settle(c, account, &chat))?;
            }
            Action::AdView { id } => {
                client.invoke(&tl::functions::messages::ViewSponsoredMessage { random_id: id }).await?;
            }
            Action::AdClick { id, media } => {
                client.invoke(&tl::functions::messages::ClickSponsoredMessage { media, fullscreen: false, random_id: id }).await?;
            }
            Action::AdReport { id, option } => self.report_ad(id, option).await?,
            Action::Typing { chat, on } => {
                let action = if on { tl::enums::SendMessageAction::SendMessageTypingAction } else { tl::enums::SendMessageAction::SendMessageCancelAction };
                client.invoke(&tl::functions::messages::SetTyping { peer: (&self.peer(&chat)?).into(), top_msg_id: None, action }).await?;
            }
            Action::Block { chat, on } => {
                let id = (&self.peer(&chat)?).into();
                if on {
                    client.invoke(&tl::functions::contacts::Block { my_stories_from: false, id }).await?;
                } else {
                    client.invoke(&tl::functions::contacts::Unblock { my_stories_from: false, id }).await?;
                }
                self.hub.update_live(account, &chat, |live| live.blocked = on);
            }
            Action::Picture { chat, large } => {
                let peer = client.resolve_peer(self.peer(&chat)?).await?;
                if let Some(photo) = peer.photo(large).await? {
                    let path = if large { portrait_path(&self.hub, account, &chat)? } else { picture_path(&self.hub, account, &chat)? };
                    self.fetch(&photo, path).await?;
                }
            }
            Action::Download { chat, id, .. } => {
                let number: i32 = id.parse()?;
                let found = client.get_messages_by_id(self.peer(&chat)?, &[number]).await?;
                let message = found.into_iter().flatten().next().context(t!("il messaggio non c'è più", "the message is gone"))?;
                let media = message.media().context(t!("questo messaggio non contiene file", "this message has no file"))?;
                let extension = match &media {
                    Media::Photo(_) => "jpg".to_string(),
                    Media::Sticker(_) => "webp".to_string(),
                    Media::Document(d) => Path::new(d.name().unwrap_or_default())
                        .extension()
                        .map(|e| e.to_string_lossy().into_owned())
                        .unwrap_or_else(|| extension_of(d.mime_type().unwrap_or_default()).to_string()),
                    _ => bail!(t!("questo messaggio non contiene file", "this message has no file")),
                };
                let name = format!("{}-{}.{}", safe_name(&chat), safe_name(&id), safe_name(&extension));
                let path = self.hub.media_dir(account)?.join(name);
                self.fetch(&media, path.clone()).await?;
                store.set_file(account, &chat, &id, &path.to_string_lossy())?;
            }
            Action::Gallery { chat, shelf } => {
                let filter = match shelf {
                    Shelf::Media => tl::enums::MessagesFilter::InputMessagesFilterPhotoVideo,
                    Shelf::Documents => tl::enums::MessagesFilter::InputMessagesFilterDocument,
                    Shelf::Links => tl::enums::MessagesFilter::InputMessagesFilterUrl,
                };
                let mut search = client.search_messages(self.peer(&chat)?).filter(filter).limit(GALLERY);
                let mut found = Vec::new();
                while let Some(message) = search.next().await? {
                    found.push(message);
                }
                store.batch(|c| {
                    for message in &found {
                        keep_sender(c, account, message)?;
                        if let Some(msg) = convert(message) {
                            store::put_loose(c, account, &chat, &msg)?;
                        }
                    }
                    Ok(())
                })?;
            }
            Action::NewChat { phone: id } => {
                let name = store.name(account, &id);
                store.batch(|c| store::put_chat(c, account, &id, Some(&name), jiff::Timestamp::now().as_second(), None))?;
                self.hub.notify(Notice::Open { account: account.into(), chat: id });
            }
            Action::Mute { chat, hours } => {
                let until = match hours {
                    None => i32::MAX,
                    Some(0) => 0,
                    Some(hours) => i32::try_from(jiff::Timestamp::now().as_second() + hours * 3600)?,
                };
                let settings = tl::types::InputPeerNotifySettings {
                    show_previews: None,
                    silent: None,
                    mute_until: Some(until),
                    sound: None,
                    stories_muted: None,
                    stories_hide_sender: None,
                    stories_sound: None,
                };
                let peer = tl::enums::InputNotifyPeer::Peer(tl::types::InputNotifyPeer { peer: (&self.peer(&chat)?).into() });
                client.invoke(&tl::functions::account::UpdateNotifySettings { peer, settings: settings.into() }).await?;
                store.set_muted(account, &chat, muted_until(until))?;
            }
            Action::PinChat { chat, on } => store.set_pinned(account, &chat, on)?,
            Action::Archive { chat, on } => {
                let folder = tl::types::InputFolderPeer { peer: (&self.peer(&chat)?).into(), folder_id: i32::from(on) };
                client.invoke(&tl::functions::folders::EditPeerFolders { folder_peers: vec![folder.into()] }).await?;
                store.set_archived(account, &chat, on)?;
            }
            Action::SaveContact { chat, first, last } => {
                let full = format!("{first} {last}").trim().to_string();
                let id = (&self.peer(&chat)?).into();
                // Il proprio numero non si mostra: chi vuole lo fa dalle impostazioni di Telegram.
                let ask = tl::functions::contacts::AddContact { add_phone_privacy_exception: false, id, first_name: first, last_name: last, phone: String::new(), note: None };
                client.invoke(&ask).await?;
                store.batch(|c| {
                    store::put_name(c, account, &chat, &full, 1)?;
                    store::put_chat(c, account, &chat, Some(&full), 0, None)
                })?;
                self.hub.update_live(account, &chat, |live| live.contact = true);
                self.hub.notify(Notice::Done(tf!("{full} è tra i contatti", "{full} is in your contacts")));
            }
            Action::Rename { chat, name } => {
                let peer = self.peer(&chat)?;
                if peer.id.kind() == PeerKind::Channel {
                    client.invoke(&tl::functions::channels::EditTitle { channel: (&peer).into(), title: name.clone() }).await?;
                } else {
                    let chat_id = peer.id.bare_id_unchecked();
                    client.invoke(&tl::functions::messages::EditChatTitle { chat_id, title: name.clone() }).await?;
                }
                store.batch(|c| store::put_chat(c, account, &chat, Some(&name), 0, None))?;
            }
            Action::Describe { chat, text } => {
                let peer = (&self.peer(&chat)?).into();
                client.invoke(&tl::functions::messages::EditChatAbout { peer, about: text }).await?;
                self.info(&chat).await?;
            }
            Action::RemoveMember { chat, id } => {
                client.kick_participant(self.peer(&chat)?, self.peer(&id)?).await?;
                self.info(&chat).await?;
            }
            Action::SetAdmin { chat, id, on } => {
                let (peer, person) = (self.peer(&chat)?, self.peer(&id)?);
                if peer.id.kind() == PeerKind::Channel {
                    let mut rights = client.set_admin_rights(peer, person);
                    if on {
                        rights = rights.change_info(true).delete_messages(true).ban_users(true).invite_users(true).pin_messages(true).manage_call(true);
                    }
                    rights.await?;
                } else {
                    let request = tl::functions::messages::EditChatAdmin { chat_id: peer.id.bare_id_unchecked(), user_id: (&person).into(), is_admin: on };
                    client.invoke(&request).await?;
                }
                self.info(&chat).await?;
            }
            Action::InviteLink { chat, reset } => {
                let request = tl::functions::messages::ExportChatInvite {
                    legacy_revoke_permanent: reset,
                    request_needed: false,
                    peer: (&self.peer(&chat)?).into(),
                    expire_date: None,
                    usage_limit: None,
                    title: None,
                    subscription_pricing: None,
                };
                if let tl::enums::ExportedChatInvite::ChatInviteExported(invite) = client.invoke(&request).await? {
                    self.hub.update_live(account, &chat, |live| live.group.get_or_insert_default().invite = invite.link);
                }
            }
            Action::Leave { chat } | Action::LeaveChannel { chat } => {
                let peer = self.peer(&chat)?;
                if peer.id.kind() == PeerKind::Channel {
                    client.invoke(&tl::functions::channels::LeaveChannel { channel: (&peer).into() }).await?;
                } else {
                    let request = tl::functions::messages::DeleteChatUser {
                        revoke_history: false,
                        chat_id: peer.id.bare_id_unchecked(),
                        user_id: tl::enums::InputUser::UserSelf,
                    };
                    client.invoke(&request).await?;
                }
                store.clear_chat(account, &chat, true)?;
                self.hub.notify(Notice::Done(t!("Sei uscito", "You left").into()));
            }
            _ => bail!(t!("questa azione non è ancora disponibile", "this action isn't available yet")),
        }
        Ok(())
    }

    /// I messaggi sponsorizzati di un canale o di un bot, da tenere cinque minuti.
    async fn ads(&self, chat: &str) -> Result<()> {
        const KEEP: i64 = 300;
        let now = jiff::Timestamp::now().as_second();
        if now - self.hub.live(&self.account, chat).ads_at < KEEP {
            return Ok(());
        }
        let request = tl::functions::messages::GetSponsoredMessages { peer: (&self.peer(chat)?).into(), msg_id: None };
        let found = match self.client.invoke(&request).await? {
            tl::enums::messages::SponsoredMessages::Messages(found) => found.messages,
            tl::enums::messages::SponsoredMessages::Empty => Vec::new(),
        };
        // Se ne mostra uno per volta: gli altri non si scaricano.
        let Some(tl::enums::SponsoredMessage::Message(raw)) = found.into_iter().next() else {
            self.set_ad(chat, now, None);
            return Ok(());
        };
        let mut raw = raw;
        let (media, portrait) = (raw.media.take().and_then(Media::from_raw), raw.photo.take());
        let mut ad = read_ad(raw);
        // Il testo si vede subito, le immagini appena arrivano.
        self.set_ad(chat, now, Some(ad.clone()));
        let dir = self.hub.media_dir(&self.account)?.join(ADS);
        std::fs::create_dir_all(&dir)?;
        let name: String = ad.id.iter().map(|b| format!("{b:02x}")).collect();
        if let Some(photo) = portrait {
            let path = dir.join(format!("{name}-foto.jpg"));
            if self.fetch(&grammers_client::media::Photo::from_raw(photo), path.clone()).await.is_ok() {
                ad.portrait = Some(path.to_string_lossy().into_owned());
            }
        }
        let kind = match &media {
            Some(Media::Photo(_)) => Some(("jpg", false)),
            Some(Media::Document(d)) if d.mime_type().is_some_and(|m| m.starts_with("video/")) => Some(("mp4", true)),
            _ => None,
        };
        if let (Some(media), Some((extension, video))) = (&media, kind) {
            let path = dir.join(format!("{name}.{extension}"));
            if self.fetch(media, path.clone()).await.is_ok() {
                (ad.picture, ad.video) = (Some(path.to_string_lossy().into_owned()), video);
            }
        }
        self.set_ad(chat, now, Some(ad));
        Ok(())
    }

    fn set_ad(&self, chat: &str, now: i64, ad: Option<Ad>) {
        self.hub.update_live(&self.account, chat, |live| {
            live.ads = ad.into_iter().collect();
            live.ads_at = now;
        });
    }

    /// Gli annunci di solo testo che accompagnano un video del canale.
    async fn film_ads(&self, chat: &str, id: &str) -> Result<()> {
        let request = tl::functions::messages::GetSponsoredMessages { peer: (&self.peer(chat)?).into(), msg_id: Some(id.parse()?) };
        let film = match self.client.invoke(&request).await? {
            tl::enums::messages::SponsoredMessages::Empty => FilmAds::default(),
            tl::enums::messages::SponsoredMessages::Messages(found) => FilmAds {
                start: f64::from(found.start_delay.unwrap_or(0)),
                between: f64::from(found.between_delay.unwrap_or(0)),
                ads: found.messages.into_iter().map(|tl::enums::SponsoredMessage::Message(raw)| read_ad(raw)).collect(),
            },
        };
        self.hub.update_live(&self.account, chat, |live| live.film = film);
        Ok(())
    }

    /// Prima le proprie chat, poi i risultati a pagamento, poi tutti gli altri: è l'ordine chiesto da Telegram.
    async fn find(&self, text: String) {
        let search = tl::functions::contacts::Search { broadcasts: false, bots: false, q: text.clone(), limit: 30 };
        let paid = tl::functions::contacts::GetSponsoredPeers { q: text.clone() };
        let (found, paid) = tokio::join!(self.client.invoke(&search), self.client.invoke(&paid));
        let mut answer = Found { query: text, done: true, ..Default::default() };
        match found {
            Ok(tl::enums::contacts::Found::Found(found)) => {
                let people = self.gather(found.users, found.chats).await;
                let pick = |list: &[tl::enums::Peer]| list.iter().filter_map(|p| people.get(&PeerId::from(p.clone()).to_string()).cloned()).collect::<Vec<_>>();
                let (mine, others) = (pick(&found.my_results), pick(&found.results));
                answer.hits = mine;
                match paid {
                    Ok(tl::enums::contacts::SponsoredPeers::Peers(paid)) => {
                        let sponsors = self.gather(paid.users, paid.chats).await;
                        for tl::enums::SponsoredPeer::Peer(raw) in paid.peers {
                            let Some(hit) = sponsors.get(&PeerId::from(raw.peer).to_string()) else { continue };
                            let info = [raw.sponsor_info, raw.additional_info].into_iter().flatten().collect::<Vec<_>>().join("\n\n");
                            let ad = Ad { id: raw.random_id, title: hit.title.clone(), info, can_report: true, ..Default::default() };
                            answer.hits.push(Hit { ad: Some(ad), ..hit.clone() });
                        }
                    }
                    Ok(tl::enums::contacts::SponsoredPeers::Empty) => {}
                    Err(e) => eprintln!("telegram: risultati sponsorizzati: {e}"),
                }
                for hit in others {
                    if !answer.hits.iter().any(|h| h.id == hit.id) {
                        answer.hits.push(hit);
                    }
                }
            }
            // Troppo corta, o fatta di soli segni: non c'è niente da trovare.
            Err(e) if e.is("QUERY_TOO_SHORT") || e.is("SEARCH_QUERY_EMPTY") || e.is("Q_INVALID") => {}
            Err(e) => answer.error = Some(human(&e.into())),
        }
        self.hub.answer(&self.account, answer);
    }

    /// Aperta una chat a due: l'ultimo accesso, e a che ora ha letto l'ultima volta.
    async fn meet(&self, chat: &str) -> Result<()> {
        let peer = self.peer(chat)?;
        if !matches!(peer.id.kind(), PeerKind::User) {
            return Ok(());
        }
        let users = self.client.invoke(&tl::functions::users::GetUsers { id: vec![(&peer).into()] }).await?;
        if let Some(tl::enums::User::User(user)) = users.first() {
            self.hub.update_live(&self.account, chat, |live| {
                live.contact = user.contact;
                if let Some(status) = &user.status {
                    seen(live, status);
                }
            });
        }
        self.read_time(chat, None).await
    }

    /// Telegram lo dice per una settimana, e solo se nessuno dei due nasconde l'ora di lettura.
    async fn read_time(&self, chat: &str, id: Option<String>) -> Result<()> {
        let peer = self.peer(chat)?;
        if !matches!(peer.id.kind(), PeerKind::User) {
            return Ok(());
        }
        let Some(id) = id.or_else(|| self.hub.store.last_read(&self.account, chat)) else { return Ok(()) };
        let ask = tl::functions::messages::GetOutboxReadDate { peer: (&peer).into(), msg_id: id.parse()? };
        let tl::enums::OutboxReadDate::Date(read) = self.client.invoke(&ask).await?;
        self.hub.store.batch(|c| store::put_receipt(c, &self.account, chat, &id, chat, read.date.into()))
    }

    /// Chi ha reagito a un messaggio, con i nomi.
    async fn reactors(&self, chat: &str, id: &str) -> Result<()> {
        let ask = tl::functions::messages::GetMessageReactionsList { peer: self.peer(chat)?.into(), id: id.parse()?, reaction: None, offset: None, limit: 100 };
        let tl::enums::messages::MessageReactionsList::List(found) = self.client.invoke(&ask).await?;
        let people: Vec<_> = found.reactions.iter().filter_map(reactor).collect();
        let names = self.gather(found.users, found.chats).await;
        // Se l'elenco è completo i totali si contano da qui, altrimenti restano quelli già noti.
        let mut totals: Vec<(String, i64)> = Vec::new();
        for (_, emoji) in &people {
            match totals.iter_mut().find(|(e, _)| e == emoji) {
                Some((_, count)) => *count += 1,
                None => totals.push((emoji.clone(), 1)),
            }
        }
        let totals = found.next_offset.is_none().then_some(totals.as_slice());
        self.hub.store.batch(|c| {
            for hit in names.values() {
                store::put_name(c, &self.account, &hit.id, &hit.title, 1)?;
            }
            store::set_reactions(c, &self.account, chat, id, &people, totals).map(drop)
        })
    }

    /// Avvisa di chi ha reagito a un messaggio dell'utente. L'aggiornamento non porta i nomi: se mancano si chiedono.
    async fn reacted(&self, chat: &str, id: &str, new: Vec<(String, String, i64)>) {
        let hub = &self.hub;
        if new.iter().any(|(who, ..)| hub.store.known_name(&self.account, who).is_none())
            && let Err(e) = self.reactors(chat, id).await
        {
            eprintln!("telegram: chi ha reagito: {e:#}");
        }
        for (who, emoji, ts) in new {
            hub.reacted(&self.account, chat, id, ts, &who, &emoji);
        }
        hub.changed();
    }

    /// Impara le chiavi d'accesso di chi è stato trovato, così lo si può aprire.
    async fn gather(&self, users: Vec<tl::enums::User>, chats: Vec<tl::enums::Chat>) -> HashMap<String, Hit> {
        let count = |chat: &tl::enums::Chat| match chat {
            tl::enums::Chat::Channel(c) => c.participants_count,
            tl::enums::Chat::Chat(c) => Some(c.participants_count),
            _ => None,
        };
        let users = users.into_iter().map(|u| (Peer::User(User::from_raw(&self.client, u)), None));
        let chats = chats.into_iter().map(|c| (count(&c), c)).map(|(people, c)| (Peer::from_raw(&self.client, c), people));
        let mut out = HashMap::new();
        for (peer, people) in users.chain(chats).collect::<Vec<_>>() {
            let id = peer.id().to_string();
            let Ok(Some(reference)) = peer.to_ref().await else { continue };
            learn(&self.peers, id.clone(), reference);
            let title = peer.name().unwrap_or_default().to_string();
            let handle = peer.username().unwrap_or_default().to_string();
            out.insert(id.clone(), Hit { id, title, handle, people, role: role_of(&peer), ad: None });
        }
        out
    }

    async fn report_ad(&self, id: Vec<u8>, option: Vec<u8>) -> Result<()> {
        use tl::enums::channels::SponsoredMessageReportResult as Outcome;
        let request = tl::functions::messages::ReportSponsoredMessage { random_id: id.clone(), option };
        match self.client.invoke(&request).await? {
            Outcome::ChooseOption(ask) => {
                let options = ask.options.into_iter().map(|o| {
                    let tl::enums::SponsoredMessageReportOption::Option(o) = o;
                    (o.text, o.option)
                });
                let reasons = Some((ask.title, options.collect()));
                self.hub.each_ad(&self.account, |ad| {
                    if ad.id == id {
                        ad.reasons = reasons.clone();
                    }
                    true
                });
            }
            Outcome::AdsHidden => {
                self.hub.each_ad(&self.account, |_| false);
                self.hub.notify(Notice::Done(t!("Telegram non ti mostrerà più annunci", "Telegram won't show you ads any more").into()));
            }
            Outcome::Reported => {
                self.hub.each_ad(&self.account, |ad| ad.id != id);
                self.hub.notify(Notice::Done(t!("Annuncio segnalato a Telegram", "Ad reported to Telegram").into()));
            }
        }
        Ok(())
    }

    /// Scarica su un file provvisorio: se si interrompe non resta una foto a metà.
    async fn fetch<D: grammers_client::media::Downloadable>(&self, item: &D, path: PathBuf) -> Result<()> {
        let partial = path.with_extension("part");
        if let Err(e) = self.client.download_media(item, &partial).await {
            let _ = std::fs::remove_file(&partial);
            return Err(e.into());
        }
        std::fs::rename(&partial, &path)?;
        Ok(())
    }

    async fn info(&self, chat: &str) -> Result<()> {
        let peer = self.peer(chat)?;
        let (full, chats) = match peer.id.kind() {
            PeerKind::Channel => {
                let tl::enums::messages::ChatFull::Full(found) =
                    self.client.invoke(&tl::functions::channels::GetFullChannel { channel: (&peer).into() }).await?;
                (found.full_chat, found.chats)
            }
            PeerKind::Chat => {
                let tl::enums::messages::ChatFull::Full(found) =
                    self.client.invoke(&tl::functions::messages::GetFullChat { chat_id: peer.id.bare_id_unchecked() }).await?;
                (found.full_chat, found.chats)
            }
            _ => {
                let tl::enums::users::UserFull::Full(found) =
                    self.client.invoke(&tl::functions::users::GetFullUser { id: (&peer).into() }).await?;
                let tl::enums::UserFull::Full(user) = found.full_user;
                self.hub.update_live(&self.account, chat, |live| {
                    live.about = user.about.unwrap_or_default();
                    live.blocked = user.blocked;
                });
                return Ok(());
            }
        };
        let mut info = GroupInfo::default();
        let number = peer.id.bare_id_unchecked();
        for found in &chats {
            match found {
                tl::enums::Chat::Channel(c) if c.id == number => info.i_am_admin = c.creator || c.admin_rights.is_some(),
                tl::enums::Chat::Chat(c) if c.id == number => info.i_am_admin = c.creator || c.admin_rights.is_some(),
                _ => {}
            }
        }
        // Su Telegram chi non amministra di solito non può cambiare nome e descrizione.
        info.only_admins_edit = true;
        let invite = match full {
            tl::enums::ChatFull::ChannelFull(c) => {
                info.description = c.about;
                info.total = c.participants_count.unwrap_or(0) as usize;
                c.exported_invite
            }
            tl::enums::ChatFull::Full(c) => {
                info.description = c.about;
                c.exported_invite
            }
            _ => None,
        };
        if let Some(tl::enums::ExportedChatInvite::ChatInviteExported(invite)) = invite {
            info.invite = invite.link;
        }
        // Nei canali, e in certi gruppi, l'elenco lo vedono solo gli amministratori: il resto del pannello serve lo stesso.
        let mut people = self.client.iter_participants(peer);
        while info.members.len() < MEMBERS
            && let Ok(Some(person)) = people.next().await
        {
            let id = person.user.id().to_string();
            if let Ok(Some(reference)) = person.user.to_ref().await {
                learn(&self.peers, id.clone(), reference);
            }
            let name = [person.user.first_name(), person.user.last_name()].into_iter().flatten().collect::<Vec<_>>().join(" ");
            self.hub.update_live(&self.account, &id, |live| seen(live, person.user.status()));
            info.members.push(Member {
                online: false,
                me: person.user.is_self(),
                name: if person.user.is_self() { t!("Tu", "You").into() } else if name.is_empty() { t!("Account eliminato", "Deleted account").into() } else { name },
                admin: matches!(person.role, Role::Creator(_) | Role::Admin(_)),
                address: id.clone(),
                id,
            });
        }
        self.hub.store.batch(|c| {
            info.members.iter().filter(|m| !m.me).try_for_each(|m| store::put_name(c, &self.account, &m.id, &m.name, 1))
        })?;
        info.total = info.total.max(info.members.len());
        info.members.sort_by_key(|m| (!m.me, !m.admin, m.name.to_lowercase()));
        self.hub.update_live(&self.account, chat, |live| live.group = Some(info));
        Ok(())
    }
}

/// Gli errori che capitano scrivendo, in parole normali.
/// Il testo di un annuncio, senza le immagini.
fn read_ad(raw: tl::types::SponsoredMessage) -> Ad {
    let shortest = f64::from(raw.min_display_duration.unwrap_or(0));
    Ad {
        recommended: raw.recommended,
        can_report: raw.can_report,
        title: raw.title,
        text: raw.message,
        url: raw.url,
        button: raw.button_text,
        info: [raw.sponsor_info, raw.additional_info].into_iter().flatten().collect::<Vec<_>>().join("\n\n"),
        color: match raw.color {
            Some(tl::enums::PeerColor::Color(c)) => c.color,
            _ => None,
        },
        id: raw.random_id,
        lasts: (shortest, f64::from(raw.max_display_duration.unwrap_or(0)).max(shortest)),
        ..Default::default()
    }
}

fn human(e: &anyhow::Error) -> String {
    let text = format!("{e:#}");
    let known = [
        ("CHAT_WRITE_FORBIDDEN", t!("in questa chat non puoi scrivere", "you can't write in this chat")),
        ("CHAT_SEND_", t!("gli amministratori non permettono di inviare questo", "admins don't allow sending this")),
        ("AD_EXPIRED", t!("questo annuncio è scaduto", "this ad has expired")),
        ("PREMIUM_ACCOUNT_REQUIRED", t!("nascondere gli annunci richiede Telegram Premium", "hiding ads requires Telegram Premium")),
        ("USER_BANNED_IN_CHANNEL", t!("Telegram ti impedisce di scrivere nei gruppi pubblici", "Telegram is keeping you from writing in public groups")),
        ("CHAT_ADMIN_REQUIRED", t!("serve essere amministratore", "you need to be an admin")),
        ("REACTION_INVALID", t!("questa reazione non è ammessa qui", "this reaction isn't allowed here")),
        ("MESSAGE_EDIT_TIME_EXPIRED", t!("è passato troppo tempo per modificarlo", "it's too late to edit it")),
        ("MESSAGE_NOT_MODIFIED", t!("il testo è uguale a prima", "the text is the same as before")),
        ("FLOOD_WAIT", t!("troppi invii in poco tempo: riprova tra qualche minuto", "too many messages in a short time: try again in a few minutes")),
        ("SLOWMODE_WAIT", t!("in questo gruppo si scrive un messaggio alla volta: aspetta un po'", "slow mode is on in this group: wait a little")),
        ("PEER_FLOOD", t!("troppi messaggi a persone nuove: Telegram ti ha limitato per un po'", "too many messages to new people: Telegram limited you for a while")),
    ];
    known.iter().find(|(code, _)| text.contains(code)).map_or(text.clone(), |(_, plain)| plain.to_string())
}

/// Le persone taggate: "nome<US>numero", da cercare nel testo. Telegram conta in unità UTF-16.
fn tags(text: &str, mentions: &[String]) -> Vec<tl::enums::MessageEntity> {
    let mut found: Vec<tl::types::MessageEntityMentionName> = Vec::new();
    for (name, id) in mentions.iter().filter_map(|m| m.split_once('\u{1f}')) {
        let (Ok(user_id), shown) = (id.parse(), format!("@{name}")) else { continue };
        for (at, _) in text.match_indices(&shown) {
            let offset = text[..at].encode_utf16().count() as i32;
            // "@Anna" non deve prendersi un pezzo di "@Anna Rossi", che viene prima perché più lungo.
            if found.iter().all(|f| offset < f.offset || offset >= f.offset + f.length) {
                found.push(tl::types::MessageEntityMentionName { offset, length: shown.encode_utf16().count() as i32, user_id });
            }
        }
    }
    found.sort_by_key(|f| f.offset);
    found.into_iter().map(Into::into).collect()
}

/// Telegram vuole il testo senza segni e i formati a parte, con posizioni in unità UTF-16.
fn dressed(text: &str) -> (String, Vec<tl::enums::MessageEntity>) {
    use crate::ui::text::{Style, pieces};
    let pieces = pieces(text);
    let whole: String = pieces.iter().map(|(text, _)| text.as_str()).collect();
    let mut found = Vec::new();
    let kinds: [fn(&Style) -> bool; 5] = [|s| s.bold, |s| s.italic, |s| s.strike, |s| s.code, |s| s.quote];
    for (kind, has) in kinds.iter().enumerate() {
        let (mut at, mut start) = (0, None);
        // Un tratto in più, vuoto, chiude ciò che arriva fino in fondo.
        for (text, style) in pieces.iter().map(|(t, s)| (t.as_str(), *s)).chain([("", Style::default())]) {
            match (has(&style), start) {
                (true, None) => start = Some(at),
                (false, Some(offset)) => {
                    let length = at - offset;
                    let several = kind == 3 && whole.encode_utf16().skip(offset as usize).take(length as usize).any(|c| c == u16::from(b'\n'));
                    found.push(match kind {
                        0 => tl::types::MessageEntityBold { offset, length }.into(),
                        1 => tl::types::MessageEntityItalic { offset, length }.into(),
                        2 => tl::types::MessageEntityStrike { offset, length }.into(),
                        3 if several => tl::types::MessageEntityPre { offset, length, language: String::new() }.into(),
                        3 => tl::types::MessageEntityCode { offset, length }.into(),
                        _ => tl::types::MessageEntityBlockquote { collapsed: false, offset, length }.into(),
                    });
                    start = None;
                }
                _ => {}
            }
            at += text.encode_utf16().count() as i32;
        }
    }
    (whole, found)
}

/// Il contrario: i formati di Telegram diventano i segni che Piuma mostra e lascia modificare.
fn marked(text: &str, entities: &[tl::enums::MessageEntity]) -> String {
    use tl::enums::MessageEntity as E;
    let units: Vec<u16> = text.encode_utf16().collect();
    // Per ogni segno: posizione, se apre, quanto è lungo il tratto, ordine tra quelli uguali, che cosa scrivere.
    let mut signs: Vec<(usize, bool, usize, usize, &str)> = Vec::new();
    for entity in entities {
        let (offset, length, order, mark) = match entity {
            E::Bold(e) => (e.offset, e.length, 0, "*"),
            E::Italic(e) => (e.offset, e.length, 1, "_"),
            E::Strike(e) => (e.offset, e.length, 2, "~"),
            E::Code(e) => (e.offset, e.length, 3, "`"),
            E::Pre(e) => (e.offset, e.length, 3, "```"),
            E::Blockquote(e) => (e.offset, e.length, 4, "> "),
            _ => continue,
        };
        let (from, to) = (offset.max(0) as usize, ((offset + length).max(0) as usize).min(units.len()));
        if from >= to {
            continue;
        }
        let space = |at: usize| char::from_u32(units[at].into()).is_some_and(char::is_whitespace);
        let word = |at: usize| char::from_u32(units[at].into()).is_none_or(char::is_alphanumeric);
        let mut start = from;
        // Dentro una riga alla volta, come vogliono i segni; il blocco di codice invece le tiene insieme.
        for end in from..=to {
            if end < to && (units[end] != u16::from(b'\n') || mark == "```") {
                continue;
            }
            let (mut a, mut b) = (start, end);
            start = end + 1;
            while a < b && space(a) {
                a += 1;
            }
            while b > a && space(b - 1) {
                b -= 1;
            }
            // In mezzo a una parola il segno si leggerebbe com'è scritto.
            let loose = mark == "> " || mark == "```" || ((a == 0 || !word(a - 1)) && (b == units.len() || !word(b)));
            if a == b || !loose {
                continue;
            }
            signs.push((a, true, usize::MAX - (b - a), order, mark));
            if mark != "> " {
                signs.push((b, false, b - a, 9 - order, mark));
            }
        }
    }
    // La citazione va prima di tutto, a inizio riga; poi prima si chiude e dopo si apre.
    signs.sort_by_key(|&(at, opens, len, order, mark)| (at, opens, mark != "> ", len, order));
    let mut out = String::with_capacity(text.len() + signs.len());
    let mut done = 0;
    for (at, .., mark) in signs {
        out.push_str(&String::from_utf16_lossy(&units[done..at]));
        out.push_str(mark);
        done = at;
    }
    out + &String::from_utf16_lossy(&units[done..])
}

/// L'onda di un vocale: Telegram la vuole a cinque bit per valore, uno in fila all'altro.
fn five_bits(wave: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; (wave.len() * 5).div_ceil(8)];
    for (index, value) in wave.iter().enumerate() {
        let level = u16::from((*value).min(100)) * 31 / 100;
        let (byte, shift) = (index * 5 / 8, index * 5 % 8);
        let bits = level << shift;
        out[byte] |= bits as u8;
        if bits > 0xFF {
            out[byte + 1] |= (bits >> 8) as u8;
        }
    }
    out
}

fn extension_of(mime: &str) -> &'static str {
    match mime {
        "video/mp4" => "mp4",
        "video/quicktime" => "mov",
        "audio/ogg" => "ogg",
        "audio/mpeg" => "mp3",
        "audio/mp4" => "m4a",
        "image/jpeg" => "jpg",
        "image/png" => "png",
        "image/webp" => "webp",
        "application/pdf" => "pdf",
        _ => "bin",
    }
}

/// Telegram manda video, vocali e musica come documenti: a distinguerli è il tipo.
fn document_kind(mime: &str) -> Kind {
    match mime {
        "audio/ogg" => Kind::Voice,
        m if m.starts_with("video/") => Kind::Video,
        m if m.starts_with("audio/") => Kind::Audio,
        _ => Kind::Document,
    }
}

/// Foto e video che si autodistruggono: si guardano dal telefono, perché qui non se ne deve tenere copia.
fn expires(message: &tl::enums::Message) -> bool {
    use tl::enums::MessageMedia as M;
    let tl::enums::Message::Message(message) = message else { return false };
    match &message.media {
        Some(M::Photo(photo)) => photo.ttl_seconds.is_some(),
        Some(M::Document(document)) => document.ttl_seconds.is_some(),
        _ => false,
    }
}

fn convert(message: &Message) -> Option<Msg> {
    let kind = match message.media() {
        Some(Media::Photo(_)) => Kind::Image,
        Some(Media::Sticker(_)) => Kind::Sticker,
        Some(Media::Document(ref d)) => document_kind(d.mime_type().unwrap_or_default()),
        Some(Media::Contact(_)) => Kind::Contact,
        Some(Media::Poll(_)) => Kind::Poll,
        Some(Media::Geo(_) | Media::GeoLive(_) | Media::Venue(_)) => Kind::Location,
        _ => Kind::Text,
    };
    if kind == Kind::Text && message.text().is_empty() {
        return None;
    }
    let mut text = marked(message.text(), message.fmt_entities().map_or(&[], Vec::as_slice));
    if let Some(Media::Document(d)) = message.media() {
        match kind {
            Kind::Voice => {
                let seconds = d.duration().unwrap_or(0.0) as u32;
                text = format!("{}:{:02}", seconds / 60, seconds % 60);
            }
            Kind::Document if text.is_empty() => text = d.name().unwrap_or_default().to_string(),
            _ => {}
        }
    }
    Some(Msg {
        id: number(message.id()),
        edited: message.edit_date().is_some() && !message.edit_hide(),
        ts: message.date().as_second(),
        from_me: message.outgoing(),
        sender: message.sender().map(|p| p.id().to_string()).unwrap_or_default(),
        text,
        once: if expires(&message.raw) { store::once::PHONE_ONLY } else { 0 },
        kind,
        status: delivery::SENT,
        ..Default::default()
    })
}

// La sessione dà accesso all'account: il file è leggibile solo dall'utente.
type SavedSession = (i32, Vec<DcOption>, Vec<PeerInfo>, UpdatesState);

fn load_session(path: &Path) -> Result<PersistentSession> {
    let inner = MemorySession::default();
    let peers = match std::fs::read(path) {
        Ok(bytes) => {
            let (home_dc, options, peers, updates_state): SavedSession =
                serde_json::from_slice(&bytes).context(t!("sessione Telegram illeggibile", "couldn't read the Telegram session"))?;
            let mut data = SessionData { home_dc, updates_state, ..Default::default() };
            data.dc_options.extend(options.into_iter().map(|o| (o.id, o)));
            data.peer_infos.extend(peers.iter().map(|p| (p.id(), p.clone())));
            return Ok(PersistentSession::new(MemorySession::from(data), peers));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(e.into()),
    };
    Ok(PersistentSession::new(inner, peers))
}

async fn save_session(path: &Path, session: &PersistentSession) -> Result<()> {
    let data = session.snapshot().await?;
    let bytes = serde_json::to_vec(&data)?;
    let temporary: PathBuf = path.with_extension("tmp");
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&temporary)?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    std::fs::rename(temporary, path)?;
    Ok(())
}

use session::PersistentSession;

mod session {
    //! `MemorySession` non si può elencare dall'esterno: si tiene traccia di ciò che va salvato.
    use std::collections::{HashMap, HashSet};
    use std::sync::Mutex;

    use grammers_session::storages::{MemorySession, MemorySessionError};
    use grammers_session::types::PeerId;
    use grammers_session::BoxFuture;

    use super::*;

    pub struct PersistentSession {
        inner: MemorySession,
        peers: Mutex<HashSet<PeerId>>,
        options: Mutex<HashSet<i32>>,
    }

    impl PersistentSession {
        pub fn new(inner: MemorySession, peers: Vec<PeerInfo>) -> Self {
            let ids: HashMap<PeerId, ()> = peers.iter().map(|p| (p.id(), ())).collect();
            Self { inner, peers: Mutex::new(ids.into_keys().collect()), options: Mutex::new((1..=5).collect()) }
        }

        pub async fn snapshot(&self) -> Result<SavedSession> {
            let options: Vec<i32> = self.options.lock().unwrap_or_else(|p| p.into_inner()).iter().copied().collect();
            let ids: Vec<PeerId> = self.peers.lock().unwrap_or_else(|p| p.into_inner()).iter().copied().collect();
            let mut saved_options = Vec::new();
            for id in options {
                saved_options.extend(self.inner.dc_option(id)?);
            }
            let mut saved_peers = Vec::new();
            for id in ids {
                saved_peers.extend(self.inner.peer(id).await?);
            }
            Ok((self.inner.home_dc_id()?, saved_options, saved_peers, self.inner.updates_state().await?))
        }
    }

    impl Session for PersistentSession {
        type Error = MemorySessionError;

        fn home_dc_id(&self) -> Result<i32, Self::Error> {
            self.inner.home_dc_id()
        }
        fn set_home_dc_id(&self, dc_id: i32) -> BoxFuture<'_, Result<(), Self::Error>> {
            self.inner.set_home_dc_id(dc_id)
        }
        fn dc_option(&self, dc_id: i32) -> Result<Option<DcOption>, Self::Error> {
            self.inner.dc_option(dc_id)
        }
        fn set_dc_option(&self, option: &DcOption) -> BoxFuture<'_, Result<(), Self::Error>> {
            self.options.lock().unwrap_or_else(|p| p.into_inner()).insert(option.id);
            self.inner.set_dc_option(option)
        }
        fn peer(&self, peer: PeerId) -> BoxFuture<'_, Result<Option<PeerInfo>, Self::Error>> {
            self.inner.peer(peer)
        }
        fn cache_peer(&self, peer: PeerInfo) -> BoxFuture<'_, Result<(), Self::Error>> {
            self.peers.lock().unwrap_or_else(|p| p.into_inner()).insert(peer.id());
            self.inner.cache_peer(peer)
        }
        fn updates_state(&self) -> BoxFuture<'_, Result<UpdatesState, Self::Error>> {
            self.inner.updates_state()
        }
        fn set_update_state(&self, update: UpdateState) -> BoxFuture<'_, Result<(), Self::Error>> {
            self.inner.set_update_state(update)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn il_codice_da_inquadrare_e_un_link_di_telegram() {
        assert_eq!(login_link(&[0xfb, 0xff, 0x01]), "tg://login?token=-_8B");
        let short = tl::types::UpdateShort { update: tl::enums::Update::LoginToken, date: 0 };
        assert!(scanned(&UpdatesLike::Updates(tl::enums::Updates::UpdateShort(short))));
        assert!(!scanned(&UpdatesLike::Updates(tl::enums::Updates::TooLong)));
        let moved = tl::types::auth::LoginTokenMigrateTo { dc_id: 4, token: vec![7] };
        assert!(matches!(entered(Ok(tl::enums::auth::LoginToken::MigrateTo(moved))), Ok(Scan::Elsewhere((4, token))) if token == [7]));
    }

    #[test]
    fn un_guasto_di_rete_passa_un_accesso_revocato_no() {
        let rpc = |code| InvocationError::Rpc(grammers_mtsender::RpcError { code, name: "PROVA".into(), value: None, caused_by: None });
        for e in [InvocationError::Dropped("x"), InvocationError::Io(std::io::ErrorKind::NetworkUnreachable.into()), rpc(500), rpc(-503), rpc(420)] {
            assert!(passing(&e.into()));
        }
        assert!(!passing(&rpc(401).into()));
        assert!(!passing(&anyhow!("archivio pieno")));
    }

    #[test]
    fn le_reazioni_nuove_ai_propri_messaggi_si_segnalano_una_volta() {
        use tl::enums::{MessagePeerReaction, MessageReactions, Reaction, ReactionCount};
        let store = crate::store::Store::in_memory().unwrap();
        let heart = || Reaction::Emoji(tl::types::ReactionEmoji { emoticon: "❤".into() });
        let from = |user_id, unread, my| MessagePeerReaction::Reaction(tl::types::MessagePeerReaction {
            big: false, unread, my, date: 100, reaction: heart(),
            peer_id: tl::types::PeerUser { user_id }.into(),
        });
        let all = |count, min, chosen_order, people| MessageReactions::Reactions(tl::types::MessageReactions {
            min, can_see_list: true, reactions_as_tags: false, top_reactors: None, recent_reactions: Some(people),
            results: vec![ReactionCount::Count(tl::types::ReactionCount { chosen_order, reaction: heart(), count })],
        });
        let keep = |found: Option<&MessageReactions>| {
            let mut new = Vec::new();
            store.batch(|c| { new = keep_reactions(c, "tg-1", "7", "1", found)?; Ok(()) }).unwrap();
            new
        };
        let own = || {
            let mut own = None;
            store.batch(|c| { own = store::own_reaction(c, "tg-1", "7", "1")?; Ok(()) }).unwrap();
            own
        };
        // La propria e quelle già lette, o ai messaggi altrui, non si segnalano.
        let first = all(3, false, Some(0), vec![from(5, true, false), from(6, false, false), from(9, false, true)]);
        assert_eq!(keep(Some(&first)), [("5".to_string(), "❤".to_string(), 100)]);
        assert!(keep(Some(&first)).is_empty());
        // La forma ridotta non fa dimenticare la propria.
        keep(Some(&all(3, true, None, vec![from(5, true, false)])));
        assert_eq!(own().as_deref(), Some("❤"));
        keep(None);
        assert_eq!(own(), None);
    }

    #[tokio::test]
    async fn una_linea_muta_si_abbandona() {
        let silent = std::future::pending::<Result<(), InvocationError>>();
        let e = within(Duration::from_millis(20), silent).await.unwrap_err();
        assert!(passing(&e.into()));
    }

    /// Parla davvero con Telegram, con una chiave finta: si lancia a mano.
    #[tokio::test]
    #[ignore]
    async fn chiave_sbagliata() {
        let session = Arc::new(MemorySession::default());
        let SenderPool { runner, handle, .. } = SenderPool::new(session, 1);
        let client = Client::new(handle);
        tokio::spawn(runner.run());
        println!("PRIMO {:?}", client.is_authorized().await);
        let request = tl::functions::auth::ExportLoginToken { api_id: 1, api_hash: "0".repeat(32), except_ids: Vec::new() };
        println!("CODICE {:?}", entered(client.invoke(&request).await).err());
    }

    #[test]
    fn i_formati_vanno_e_tornano_da_telegram() {
        for text in ["ciao", "🎂 *Anna* arriva _oggi_", "*_tutto_*", "~no~ `let a` *a b*", "> citata\ne poi", "```a\nb``` fine", "*uno*\n*due*"] {
            let (plain, entities) = dressed(text);
            assert!(!plain.contains(['*', '~', '`']), "{plain}");
            assert_eq!(marked(&plain, &entities), text);
        }
        let (plain, entities) = dressed("🎂 *Anna*");
        let tl::enums::MessageEntity::Bold(bold) = &entities[0] else { panic!() };
        assert_eq!((plain.as_str(), bold.offset, bold.length), ("🎂 Anna", 3, 4));
        // In mezzo a una parola, e con gli spazi ai bordi.
        let bold = |offset, length| vec![tl::types::MessageEntityBold { offset, length }.into()];
        assert_eq!(marked("parola", &bold(0, 3)), "parola");
        assert_eq!(marked("ciao Anna ", &bold(4, 6)), "ciao *Anna* ");
        assert_eq!(marked("a", &bold(0, 40)), "*a*");
    }

    #[test]
    fn i_nomi_taggati_su_telegram() {
        let mentions = ["Anna Rossi\u{1f}2".to_string(), "Anna\u{1f}1".into()];
        let found: Vec<_> = tags("🎂 @Anna Rossi e @Anna", &mentions)
            .into_iter()
            .map(|e| match e {
                tl::enums::MessageEntity::MentionName(m) => (m.offset, m.length, m.user_id),
                _ => unreachable!(),
            })
            .collect();
        assert_eq!(found, [(3, 11, 2), (17, 5, 1)]);
    }

    #[test]
    fn l_onda_si_stringe_a_cinque_bit() {
        assert_eq!(five_bits(&[100; 8]), [0xFF; 5]);
        assert_eq!(five_bits(&[0, 100]), [0xE0, 0x03]);
    }

    #[tokio::test]
    async fn la_sessione_sopravvive_al_riavvio() {
        let dir = std::env::temp_dir().join(format!("piuma-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("tg.session.json");
        let session = load_session(&path).unwrap();
        session.set_home_dc_id(4).await.unwrap();
        let mut option = session.dc_option(4).unwrap().unwrap();
        option.auth_key = Some([7; 256]);
        session.set_dc_option(&option).await.unwrap();
        save_session(&path, &session).await.unwrap();

        let again = load_session(&path).unwrap();
        assert_eq!(again.home_dc_id().unwrap(), 4);
        assert_eq!(again.dc_option(4).unwrap().unwrap().auth_key, Some([7; 256]));
        #[cfg(unix)]
        assert_eq!(std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(&path).unwrap().permissions()) & 0o777, 0o600);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
