//! Punto d'incontro tra i collegamenti (in background) e la finestra.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::mpsc;

use crate::actions::Action;
use crate::calls::Calls;
use crate::notify;
use crate::scribe::Scribe;
use crate::update::Updater;
use crate::store::{Kind, STATUS_CHAT, Store};

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    Connecting,
    Qr(String),
    NeedPhone,
    NeedCode,
    NeedPassword(String),
    Syncing(String),
    Online,
    /// Scollegato dal telefono: serve un nuovo abbinamento.
    LoggedOut,
    Error(String),
}

/// Informazioni che cambiano di continuo e non vanno su disco.
#[derive(Clone, Debug, Default)]
pub struct Live {
    /// Chi sta scrivendo o registrando, con l'ora dell'ultimo segnale.
    pub typing: Option<(String, bool, i64)>,
    pub online: bool,
    pub last_seen: Option<i64>,
    pub about: String,
    pub blocked: bool,
    pub group: Option<GroupInfo>,
    /// Messaggi sponsorizzati da Telegram, e quando sono stati chiesti.
    pub ads: Vec<Ad>,
    pub ads_at: i64,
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
    /// Come il gruppo chiama questa persona: serve per le menzioni.
    pub address: String,
}

/// Avviso per la finestra: esito di un'azione o messaggio in arrivo.
#[derive(Clone, Debug)]
pub enum Notice {
    Done(String),
    Failed(String),
    Call { from: String },
    /// Contenuto da mostrare una volta e poi cancellare.
    ShowOnce { path: PathBuf, kind: Kind },
    /// Una chat appena creata o trovata, da aprire.
    Open { account: String, chat: String },
}

pub struct Hub {
    pub store: Store,
    pub dir: PathBuf,
    pub ctx: eframe::egui::Context,
    statuses: Mutex<HashMap<String, Status>>,
    revision: AtomicU64,
    live: Mutex<HashMap<(String, String), Live>>,
    notices: Mutex<Vec<Notice>>,
    /// File che i server non hanno più: inutile riprovare o mostrarne il posto vuoto.
    missing: Mutex<HashSet<String>>,
    outbox: Mutex<HashMap<String, mpsc::UnboundedSender<Action>>>,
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
            live: Mutex::default(),
            notices: Mutex::default(),
            missing: Mutex::default(),
            outbox: Mutex::default(),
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

    pub fn update_live(&self, account: &str, chat: &str, change: impl FnOnce(&mut Live)) {
        change(self.live.lock().unwrap_or_else(|p| p.into_inner()).entry((account.into(), chat.into())).or_default());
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

    /// Un messaggio nuovo: si avvisa solo se Piuma non è davanti, e mai per arretrati, chat silenziate o archiviate.
    pub fn incoming(&self, account: &str, chat: &str, id: &str, ts: i64, sender: &str, text: &str) {
        if !self.alerts() || jiff::Timestamp::now().as_second() - ts > 120 || notify::active() {
            return;
        }
        let Some(row) = self.store.chat(account, chat) else { return };
        if row.muted() || row.archived || chat == STATUS_CHAT {
            return;
        }
        let sender = if row.is_group() { sender } else { "" };
        let text = &self.store.readable(account, text);
        notify::message(self, notify::Alert { account, chat, id, title: &row.title, sender, text });
    }

    /// Dove mandare le azioni che non passano dalla finestra, come la risposta da una notifica.
    pub fn connect(&self, account: &str, sender: mpsc::UnboundedSender<Action>) {
        self.outbox.lock().unwrap_or_else(|p| p.into_inner()).insert(account.into(), sender);
    }

    pub fn can_act(&self, account: &str) -> bool {
        self.outbox.lock().unwrap_or_else(|p| p.into_inner()).contains_key(account)
    }

    pub fn act(&self, account: &str, action: Action) {
        let sent = self.outbox.lock().unwrap_or_else(|p| p.into_inner()).get(account).is_some_and(|s| s.send(action).is_ok());
        if !sent {
            self.notify(Notice::Failed(t!("Questo account non è collegato", "This account isn't connected").into()));
        }
    }

    pub fn notify(&self, notice: Notice) {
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
