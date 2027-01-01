//! Punto d'incontro tra i collegamenti (in background) e la finestra.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::{mpsc, watch};

use crate::actions::Action;
use crate::calls::Calls;
use crate::permission::Blocked;
use crate::notify;
use crate::scribe::Scribe;
use crate::update::Updater;
use crate::store::{ChatRow, Kind, Network, STATUS_CHAT, Store};

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    Connecting,
    Qr(String),
    NeedPhone,
    NeedCode,
    NeedPassword(String),
    /// Tacitus: su quale server, e con che nome.
    NeedServer,
    NeedName,
    /// Il proprio ID Tacitus, per entrare in un'identità che esiste già.
    NeedId,
    /// Il codice da approvare su un altro dispositivo.
    Pairing(String),
    Syncing(String),
    Online,
    /// Scollegato dal telefono: serve un nuovo abbinamento.
    LoggedOut,
    Error(String),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Vague {
    Recently,
    Week,
    Month,
}

/// Se scaricare foto e file di una persona. In ordine di prudenza.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Consent {
    Allow,
    #[default]
    Ask,
    Block,
}

/// Informazioni che cambiano di continuo e non vanno su disco.
#[derive(Clone, Debug, Default)]
pub struct Live {
    /// Chi sta scrivendo o registrando, con l'ora dell'ultimo segnale.
    pub typing: Option<(String, bool, i64)>,
    pub online: bool,
    /// Telegram dice fino a quando vale "in linea". Zero: finché non cambia.
    pub expires: i64,
    pub last_seen: Option<i64>,
    /// Chi nasconde l'ora su Telegram lascia sapere solo questo.
    pub vague: Option<Vague>,
    /// La chat aperta: se il collegamento cade, l'ultimo accesso va chiesto di nuovo.
    pub watched: bool,
    pub about: String,
    pub blocked: bool,
    /// Su Telegram: è tra i contatti salvati.
    pub contact: bool,
    pub group: Option<GroupInfo>,
    /// Su Tacitus: chi è nella chiamata di gruppo in corso, me compreso.
    pub in_call: Vec<String>,
    /// Su Tacitus: se accettare le sue foto. Per la chat vuota, `Block` li rifiuta a tutti.
    pub files: Consent,
    /// Su Tacitus: chi non ha ancora potuto leggere qualcosa che ho scritto da qui.
    pub unreached: Vec<String>,
    /// Messaggi sponsorizzati da Telegram, e quando sono stati chiesti.
    pub ads: Vec<Ad>,
    pub ads_at: i64,
    /// Annunci da mostrare sopra il video che si sta guardando.
    pub film: FilmAds,
}

impl Live {
    /// In linea adesso. Telegram dice anche fino a quando vale.
    pub fn here(&self) -> bool {
        self.online && (self.expires == 0 || self.expires > jiff::Timestamp::now().as_second())
    }
}

/// Secondi di visione prima del primo annuncio e tra uno e l'altro, scelti da Telegram.
#[derive(Clone, Debug, Default)]
pub struct FilmAds {
    pub start: f64,
    pub between: f64,
    pub ads: Vec<Ad>,
}

/// Una persona, un gruppo o un canale trovato in tutto Telegram.
#[derive(Clone, Debug, Default)]
pub struct Hit {
    pub id: String,
    pub title: String,
    pub handle: String,
    pub people: Option<i32>,
    pub role: i64,
    /// C'è se è un risultato a pagamento.
    pub ad: Option<Ad>,
}

#[derive(Clone, Debug, Default)]
pub struct Found {
    pub query: String,
    pub hits: Vec<Hit>,
    pub done: bool,
    pub error: Option<String>,
}

/// Un messaggio sponsorizzato ufficiale di Telegram.
#[derive(Clone, Debug, Default)]
pub struct Ad {
    pub id: Vec<u8>,
    pub recommended: bool,
    pub can_report: bool,
    pub title: String,
    pub text: String,
    pub url: String,
    pub button: String,
    /// Chi paga, se Telegram lo dice.
    pub info: String,
    pub color: Option<i32>,
    pub portrait: Option<String>,
    pub picture: Option<String>,
    pub video: bool,
    /// Domanda e motivi da scegliere per completare una segnalazione.
    pub reasons: Option<(String, Vec<(String, Vec<u8>)>)>,
    /// Nei video: dopo quanti secondi si può chiudere e dopo quanti sparisce da solo.
    pub lasts: (f64, f64),
}

#[derive(Clone, Debug, Default)]
pub struct GroupInfo {
    pub description: String,
    pub members: Vec<Member>,
    pub i_am_admin: bool,
    pub only_admins_write: bool,
    pub only_admins_edit: bool,
    pub invite: String,
    /// Quante persone ci sono in tutto: nei gruppi Telegram grandi `members` è solo una parte.
    pub total: usize,
    /// Gruppi della stessa community.
    pub subgroups: Vec<Subgroup>,
}

#[derive(Clone, Debug, Default)]
pub struct Subgroup {
    pub id: String,
    pub name: String,
    pub people: Option<u32>,
    pub joined: bool,
    pub announcements: bool,
}

/// Al posto di una persona, vuol dire tutto il gruppo: nel testo diventa "@all".
pub const EVERYONE: &str = "all";
/// Oltre questo numero, solo chi amministra può chiamare tutti.
const EVERYONE_LIMIT: usize = 32;

impl GroupInfo {
    pub fn can_call_everyone(&self) -> bool {
        self.i_am_admin || self.members.len() <= EVERYONE_LIMIT
    }
}

#[derive(Clone, Debug, Default)]
pub struct Member {
    pub id: String,
    pub name: String,
    pub admin: bool,
    pub me: bool,
    /// Su Tacitus lo dice il gruppo, anche di chi non è tra i contatti.
    pub online: bool,
    /// Come il gruppo chiama questa persona: serve per le menzioni.
    pub address: String,
}

/// Avviso per la finestra: esito di un'azione o messaggio in arrivo.
#[derive(Clone, Debug)]
pub enum Notice {
    Done(String),
    Failed(String),
    Call { from: String },
    /// Manca il permesso per il microfono o la fotocamera.
    Blocked(Blocked),
    /// Contenuto da mostrare una volta e poi cancellare.
    ShowOnce { path: PathBuf, kind: Kind },
    /// Una chat appena creata o trovata, da aprire.
    Open { account: String, chat: String },
}

tokio::task_local! {
    /// Gli avvisi dell'azione in corso, quando l'ha chiesta un altro programma.
    static HEARD: Arc<Mutex<Vec<Notice>>>;
}

pub struct Hub {
    pub store: Store,
    pub dir: PathBuf,
    pub ctx: eframe::egui::Context,
    statuses: Mutex<HashMap<String, Status>>,
    revision: AtomicU64,
    redrawn: Mutex<Vec<String>>,
    live: Mutex<HashMap<(String, String), Live>>,
    found: Mutex<HashMap<String, Found>>,
    /// La chat aperta nella finestra: account e identificativo.
    viewing: Mutex<Option<(String, String)>>,
    notices: Mutex<Vec<Notice>>,
    /// File che i server non hanno più: inutile riprovare o mostrarne il posto vuoto.
    missing: Mutex<HashSet<String>>,
    outbox: Mutex<HashMap<String, mpsc::UnboundedSender<Action>>>,
    /// Chi aspetta l'esito di un'azione chiesta da fuori, e il numero della prossima.
    asked: Mutex<HashMap<u64, std::sync::mpsc::Sender<Vec<Notice>>>>,
    tickets: AtomicU64,
    /// Suona quando c'è qualcosa da inviare.
    bell: watch::Sender<()>,
    pub calls: Calls,
    pub scribe: Scribe,
    pub update: Updater,
}

impl Hub {
    pub fn new(store: Store, dir: PathBuf, ctx: eframe::egui::Context) -> Arc<Self> {
        Arc::new(Self {
            store,
            dir,
            ctx,
            statuses: Mutex::default(),
            revision: AtomicU64::new(1),
            redrawn: Mutex::default(),
            live: Mutex::default(),
            found: Mutex::default(),
            viewing: Mutex::default(),
            notices: Mutex::default(),
            missing: Mutex::default(),
            outbox: Mutex::default(),
            asked: Mutex::default(),
            tickets: AtomicU64::new(1),
            bell: watch::Sender::new(()),
            calls: Calls::default(),
            scribe: Scribe::default(),
            update: Updater::default(),
        })
    }

    pub fn set_status(&self, account: &str, status: Status) {
        self.statuses
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(account.into(), status);
        self.changed();
    }

    pub fn status(&self, account: &str) -> Option<Status> {
        self.statuses
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(account)
            .cloned()
    }

    /// Avvisa la finestra che ci sono dati nuovi, al massimo una decina di volte al secondo.
    pub fn changed(&self) {
        self.revision.fetch_add(1, Ordering::Relaxed);
        self.ctx.request_repaint_after(Duration::from_millis(100));
    }

    /// Fa comparire la finestra della chiamata anche se Piuma è nascosta. Se è ridotta, ci pensa `App::logic`.
    pub fn surface(&self) {
        notify::unhide();
        self.changed();
    }

    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::Relaxed)
    }

    /// Scrive nell'archivio segnalando eventuali errori senza fermare il collegamento.
    pub fn save(&self, account: &str, result: anyhow::Result<()>) {
        match result {
            Ok(()) => self.changed(),
            Err(e) => self.set_status(account, Status::Error(tf!("Archivio locale: {e}", "Local archive: {e}"))),
        }
    }

    pub fn live(&self, account: &str, chat: &str) -> Live {
        let live = self.live.lock().unwrap_or_else(|p| p.into_inner());
        live.get(&(account.into(), chat.into())).cloned().unwrap_or_default()
    }

    pub fn is_online(&self, account: &str, person: &str) -> bool {
        let live = self.live.lock().unwrap_or_else(|p| p.into_inner());
        live.get(&(account.into(), person.into())).is_some_and(Live::here)
    }

    /// Chi del gruppo è in linea, tolto chi guarda.
    pub fn here(&self, account: &str, member: &Member) -> bool {
        !member.me && (member.online || self.is_online(account, &member.id))
    }

    pub fn update_live(&self, account: &str, chat: &str, change: impl FnOnce(&mut Live)) {
        change(self.live.lock().unwrap_or_else(|p| p.into_inner()).entry((account.into(), chat.into())).or_default());
        self.changed();
    }

    /// Un'immagine cambiata senza cambiare nome: chi la mostra deve rileggerla.
    pub fn redrawn(&self, path: &std::path::Path) {
        self.redrawn.lock().unwrap_or_else(|p| p.into_inner()).push(path.to_string_lossy().into_owned());
        self.changed();
    }

    pub fn take_redrawn(&self) -> Vec<String> {
        std::mem::take(&mut *self.redrawn.lock().unwrap_or_else(|p| p.into_inner()))
    }

    /// D'ora in poi interessa solo questa chat.
    pub fn watch(&self, account: &str, chat: &str) {
        let mut live = self.live.lock().unwrap_or_else(|p| p.into_inner());
        live.iter_mut().filter(|((a, _), _)| a == account).for_each(|(_, l)| l.watched = false);
        live.entry((account.into(), chat.into())).or_default().watched = true;
    }

    /// Senza collegamento non si sa più chi è in linea.
    pub fn forget_online(&self, account: &str) {
        let mut live = self.live.lock().unwrap_or_else(|p| p.into_inner());
        live.iter_mut().filter(|((a, _), _)| a == account).for_each(|(_, l)| {
            (l.online, l.in_call) = (false, Vec::new());
            l.group.iter_mut().flat_map(|g| &mut g.members).for_each(|m| m.online = false);
        });
    }

    /// La chat aperta, di cui interessa sapere se l'altra persona è in linea.
    pub fn watched(&self, account: &str) -> Option<String> {
        let live = self.live.lock().unwrap_or_else(|p| p.into_inner());
        live.iter().find(|((a, _), l)| a == account && l.watched).map(|((_, chat), _)| chat.clone())
    }

    pub fn found(&self, account: &str) -> Found {
        self.found.lock().unwrap_or_else(|p| p.into_inner()).get(account).cloned().unwrap_or_default()
    }

    /// I risultati di prima restano finché arrivano i nuovi.
    pub fn look_for(&self, account: &str, query: &str) {
        let mut found = self.found.lock().unwrap_or_else(|p| p.into_inner());
        let found = found.entry(account.into()).or_default();
        (found.query, found.done, found.error) = (query.into(), false, None);
        if query.is_empty() {
            found.hits.clear();
        }
    }

    /// Una risposta lenta a una ricerca già cambiata si butta.
    pub fn answer(&self, account: &str, answer: Found) {
        if let Some(found) = self.found.lock().unwrap_or_else(|p| p.into_inner()).get_mut(account)
            && found.query == answer.query
        {
            *found = answer;
        }
        self.changed();
    }

    /// Lo stesso annuncio, ovunque sia: in una chat, sopra un video o tra i risultati. `change` dice se tenerlo.
    pub fn each_ad(&self, account: &str, change: impl Fn(&mut Ad) -> bool) {
        for ((owner, _), live) in self.live.lock().unwrap_or_else(|p| p.into_inner()).iter_mut() {
            if owner == account {
                live.ads.retain_mut(&change);
                live.film.ads.retain_mut(&change);
            }
        }
        if let Some(found) = self.found.lock().unwrap_or_else(|p| p.into_inner()).get_mut(account) {
            found.hits.retain_mut(|hit| hit.ad.as_mut().is_none_or(&change));
        }
        self.changed();
    }

    pub fn set_missing(&self, id: &str) {
        self.missing.lock().unwrap_or_else(|p| p.into_inner()).insert(id.into());
        self.changed();
    }

    pub fn is_missing(&self, id: &str) -> bool {
        self.missing.lock().unwrap_or_else(|p| p.into_inner()).contains(id)
    }

    fn alerts(&self) -> bool {
        self.store.setting("notifications").as_deref() != Some("0")
    }

    pub fn set_viewing(&self, chat: Option<(&str, &str)>) {
        let mut viewing = self.viewing.lock().unwrap_or_else(|p| p.into_inner());
        if viewing.as_ref().map(|(a, c)| (a.as_str(), c.as_str())) != chat {
            *viewing = chat.map(|(a, c)| (a.into(), c.into()));
            if let Some((account, chat)) = chat {
                notify::opened(account, chat);
            }
        }
    }

    fn reading(&self, active: bool, account: &str, chat: &str) -> bool {
        active && self.viewing.lock().unwrap_or_else(|p| p.into_inner()).as_ref().is_some_and(|(a, c)| a == account && c == chat)
    }

    /// Si avvisa se non lo si sta già leggendo, e mai per arretrati, chat silenziate o archiviate.
    fn worth_an_alert(&self, account: &str, chat: &str, ts: i64) -> Option<ChatRow> {
        if !self.alerts() || jiff::Timestamp::now().as_second() - ts > 120 || self.reading(notify::active(), account, chat) {
            return None;
        }
        self.store.chat(account, chat).filter(|row| !row.muted() && !row.archived && chat != STATUS_CHAT)
    }

    /// Un messaggio nuovo.
    pub fn incoming(&self, account: &str, chat: &str, id: &str, ts: i64, sender: &str, text: &str) {
        let Some(row) = self.worth_an_alert(account, chat, ts) else { return };
        let sender = if row.is_group() { sender } else { "" };
        let text = &self.store.readable(account, text);
        notify::message(self, notify::Alert { account, chat, id, title: &row.title, sender, text, reaction: false });
    }

    /// Qualcuno ha reagito: si avvisa solo se il messaggio è dell'utente.
    pub fn reacted(&self, account: &str, chat: &str, id: &str, ts: i64, sender: &str, emoji: &str) {
        if let Err(e) = self.store.tell("reaction", account, chat, id, sender, emoji) {
            eprintln!("api: {e:#}");
        }
        if self.store.setting("notify_reactions").as_deref() == Some("0") {
            return;
        }
        let Some(row) = self.worth_an_alert(account, chat, ts) else { return };
        let Some(text) = self.reaction_text(account, chat, id, emoji, row.network) else { return };
        let name = self.store.name(account, sender);
        let id = &format!("{emoji} {sender} {id}");
        notify::message(self, notify::Alert { account, chat, id, title: &row.title, sender: if row.is_group() { &name } else { "" }, text: &text, reaction: true });
    }

    fn reaction_text(&self, account: &str, chat: &str, id: &str, emoji: &str, network: Network) -> Option<String> {
        const LONG: usize = 80;
        let about = match self.store.message(account, chat, id) {
            Some(msg) if !msg.from_me => return None,
            Some(msg) => self.store.readable(account, &msg.summary()),
            // Telegram dice da sé quali reazioni sono ai propri messaggi, anche se in archivio non ci sono.
            None if network == Network::Telegram => String::new(),
            None => return None,
        };
        let mut short: String = about.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(LONG).collect();
        if about.chars().count() > LONG {
            short.push('…');
        }
        Some(if short.is_empty() {
            tf!("Ha reagito con {emoji} a un tuo messaggio", "Reacted with {emoji} to your message")
        } else {
            tf!("Ha reagito con {emoji} a “{short}”", "Reacted with {emoji} to “{short}”")
        })
    }

    /// Dove mandare le azioni che non passano dalla finestra, come la risposta da una notifica.
    pub fn connect(&self, account: &str, sender: mpsc::UnboundedSender<Action>) {
        self.outbox.lock().unwrap_or_else(|p| p.into_inner()).insert(account.into(), sender);
    }

    pub fn can_act(&self, account: &str) -> bool {
        self.outbox.lock().unwrap_or_else(|p| p.into_inner()).contains_key(account)
    }

    pub fn bell(&self) -> watch::Receiver<()> {
        self.bell.subscribe()
    }

    pub fn ring(&self) {
        self.bell.send_replace(());
    }

    /// Dice che cosa non è andato; se manca un permesso, anche dove darlo.
    pub fn complain(&self, e: &anyhow::Error) {
        self.notify(match e.downcast_ref::<Blocked>() {
            Some(blocked) => Notice::Blocked(*blocked),
            None => Notice::Failed(format!("{e:#}")),
        });
    }

    pub fn act(&self, account: &str, action: Action) {
        let Some(action) = crate::queue::accept(self, account, action) else { return };
        let sent = self.outbox.lock().unwrap_or_else(|p| p.into_inner()).get(account).is_some_and(|s| s.send(action).is_ok());
        if !sent {
            self.notify(Notice::Failed(t!("Questo account non è collegato", "This account isn't connected").into()));
        }
    }

    /// Come `act`, ma aspetta: restituisce gli avvisi che la finestra avrebbe mostrato. Niente se il tempo non basta.
    pub fn ask(&self, account: &str, action: Action, patience: Duration) -> Option<Vec<Notice>> {
        let ticket = self.tickets.fetch_add(1, Ordering::Relaxed);
        let (tell, told) = std::sync::mpsc::channel();
        self.asked.lock().unwrap_or_else(|p| p.into_inner()).insert(ticket, tell);
        let action = Action::Asked { ticket, action: Box::new(action) };
        let sent = self.outbox.lock().unwrap_or_else(|p| p.into_inner()).get(account).is_some_and(|s| s.send(action).is_ok());
        let heard = if sent { told.recv_timeout(patience).ok() } else { None };
        self.asked.lock().unwrap_or_else(|p| p.into_inner()).remove(&ticket);
        heard
    }

    /// Esegue un'azione raccogliendo i suoi avvisi, che vanno a chi l'ha chiesta e non alla finestra.
    pub async fn hear(&self, ticket: u64, work: impl Future<Output = ()>) {
        let heard = Arc::new(Mutex::new(Vec::new()));
        HEARD.scope(heard.clone(), work).await;
        let heard = std::mem::take(&mut *heard.lock().unwrap_or_else(|p| p.into_inner()));
        if let Some(tell) = self.asked.lock().unwrap_or_else(|p| p.into_inner()).remove(&ticket) {
            let _ = tell.send(heard);
        } else {
            // Chi aspettava ha rinunciato: lo dice la finestra.
            heard.into_iter().filter(|n| matches!(n, Notice::Failed(_))).for_each(|n| self.notify(n));
        }
    }

    pub fn notify(&self, notice: Notice) {
        let mut notice = Some(notice);
        let _ = HEARD.try_with(|heard| heard.lock().unwrap_or_else(|p| p.into_inner()).extend(notice.take()));
        let Some(notice) = notice else { return };
        if let Notice::Call { from } = &notice
            && self.alerts()
        {
            notify::call(self, from, false);
        }
        self.notices.lock().unwrap_or_else(|p| p.into_inner()).push(notice);
        self.changed();
    }

    pub fn take_notices(&self) -> Vec<Notice> {
        std::mem::take(&mut *self.notices.lock().unwrap_or_else(|p| p.into_inner()))
    }

    /// Cartella degli allegati scaricati per un account.
    pub fn media_dir(&self, account: &str) -> std::io::Result<PathBuf> {
        let dir = self.dir.join("media").join(account);
        std::fs::create_dir_all(&dir)?;
        Ok(dir)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tace_solo_per_la_chat_che_si_sta_leggendo() {
        let hub = Hub::new(Store::in_memory().unwrap(), std::env::temp_dir(), Default::default());
        assert!(!hub.reading(true, "tg-1", "7"));
        hub.set_viewing(Some(("tg-1", "7")));
        assert!(hub.reading(true, "tg-1", "7"));
        // Un'altra chat, un altro account con lo stesso numero, o Piuma dietro alle altre finestre.
        assert!(!hub.reading(true, "tg-1", "8") && !hub.reading(true, "tg-2", "7") && !hub.reading(false, "tg-1", "7"));
        hub.set_viewing(None);
        assert!(!hub.reading(true, "tg-1", "7"));
    }

    #[test]
    fn avvisa_solo_per_le_reazioni_ai_propri_messaggi() {
        let hub = Hub::new(Store::in_memory().unwrap(), std::env::temp_dir(), Default::default());
        for (id, from_me) in [("mio", true), ("suo", false)] {
            hub.store.put_message("wa-1", "c", &crate::store::Msg { id: id.into(), ts: 1, from_me, text: "Ci vediamo\nalle otto".into(), ..Default::default() }, false).unwrap();
        }
        let text = |id: &str, network| hub.reaction_text("wa-1", "c", id, "👍", network);
        assert!(text("mio", Network::WhatsApp).unwrap().ends_with("👍 a “Ci vediamo alle otto”"));
        assert!(text("suo", Network::WhatsApp).is_none() && text("ignoto", Network::WhatsApp).is_none());
        assert!(text("ignoto", Network::Telegram).is_some());
    }
}
