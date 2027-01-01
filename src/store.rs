//! Archivio locale. I messaggi stanno su disco: in memoria c'è solo ciò che si vede.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Network {
    #[default]
    WhatsApp,
    Telegram,
    Tacitus,
}

impl Network {
    pub fn name(self) -> &'static str {
        match self {
            Network::WhatsApp => "WhatsApp",
            Network::Telegram => "Telegram",
            Network::Tacitus => "Tacitus",
        }
    }

    pub fn code(self) -> &'static str {
        match self {
            Network::WhatsApp => "wa",
            Network::Telegram => "tg",
            Network::Tacitus => "tc",
        }
    }

    fn from_code(code: &str) -> Self {
        match code {
            "tg" => Network::Telegram,
            "tc" => Network::Tacitus,
            _ => Network::WhatsApp,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Account {
    pub id: String,
    pub network: Network,
    pub label: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ChatRow {
    pub account: String,
    pub network: Network,
    pub id: String,
    pub title: String,
    pub preview: String,
    pub draft: String,
    pub ts: i64,
    pub unread: i64,
    pub archived: bool,
    pub pinned: bool,
    /// Millisecondi; -1 = per sempre, 0 = attiva.
    pub muted_until: i64,
    pub ephemeral: u32,
    /// Vedi `role`.
    pub role: i64,
    /// Community di cui fa parte: identificativo e nome.
    pub parent: String,
    pub community: String,
    /// Aperta dalla ricerca di Telegram, senza farne parte: non sta nell'elenco.
    pub visiting: bool,
}

/// Che cos'è una chat, quando l'identificativo non basta a dirlo.
pub mod role {
    pub const PLAIN: i64 = 0;
    /// La community in sé: contiene gruppi, non messaggi.
    pub const COMMUNITY: i64 = 1;
    /// Il gruppo degli annunci di una community.
    pub const ANNOUNCEMENTS: i64 = 2;
    pub const TELEGRAM_GROUP: i64 = 3;
    pub const TELEGRAM_CHANNEL: i64 = 4;
    pub const TELEGRAM_BOT: i64 = 5;
    pub const TACITUS_GROUP: i64 = 6;
    /// Una persona chiede di poter scrivere: aspetta un sì o un no.
    pub const TACITUS_REQUEST: i64 = 7;
    /// La richiesta mandata da qui, finché non viene accettata.
    pub const TACITUS_WAITING: i64 = 8;
    pub const TACITUS_INVITE: i64 = 9;
    /// Le note a sé stessi.
    pub const TACITUS_NOTES: i64 = 10;
}

/// Raccolte del pannello informazioni.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum Shelf {
    Media,
    Documents,
    Links,
}

impl ChatRow {
    pub fn is_group(&self) -> bool {
        self.id.ends_with("@g.us") || matches!(self.role, role::TELEGRAM_GROUP | role::TACITUS_GROUP)
    }

    pub fn is_channel(&self) -> bool {
        self.id.ends_with("@newsletter") || self.role == role::TELEGRAM_CHANNEL
    }

    pub fn muted(&self) -> bool {
        self.muted_until == -1 || self.muted_until > jiff::Timestamp::now().as_millisecond()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Kind {
    #[default]
    Text,
    Image,
    Video,
    Audio,
    Voice,
    Document,
    Sticker,
    Contact,
    Location,
    Poll,
    /// Un video breve e muto, che gira da solo.
    Gif,
}

const KINDS: [Kind; 11] = [
    Kind::Text, Kind::Image, Kind::Video, Kind::Audio, Kind::Voice, Kind::Document, Kind::Sticker, Kind::Contact,
    Kind::Location, Kind::Poll, Kind::Gif,
];

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::Text => "",
            Kind::Image => t!("Foto", "Photo"),
            Kind::Video => t!("Video", "Video"),
            Kind::Audio => "Audio",
            Kind::Voice => t!("Messaggio vocale", "Voice message"),
            Kind::Document => t!("Documento", "Document"),
            Kind::Sticker => "Sticker",
            Kind::Contact => t!("Contatto", "Contact"),
            Kind::Location => t!("Posizione", "Location"),
            Kind::Poll => t!("Sondaggio", "Poll"),
            Kind::Gif => "GIF",
        }
    }

    pub fn has_file(self) -> bool {
        matches!(self, Kind::Image | Kind::Video | Kind::Audio | Kind::Voice | Kind::Document | Kind::Sticker | Kind::Gif)
    }

    fn from_db(value: i64) -> Self {
        KINDS.get(value as usize).copied().unwrap_or_default()
    }
}

/// Stato di un messaggio inviato. Non torna mai indietro, tranne l'errore.
pub mod delivery {
    pub const FAILED: i64 = -1;
    pub const PENDING: i64 = 0;
    pub const SENT: i64 = 1;
    pub const DELIVERED: i64 = 2;
    pub const READ: i64 = 3;
}

/// Messaggi da vedere una volta sola.
pub mod once {
    /// Arrivato e non ancora aperto.
    pub const SEALED: i64 = 1;
    /// Già aperto (o inviato da qui): il contenuto non esiste più.
    pub const SPENT: i64 = 2;
    /// WhatsApp lo consegna solo al telefono.
    pub const PHONE_ONLY: i64 = 3;
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Reaction {
    pub emoji: String,
    pub count: usize,
    pub mine: bool,
    /// Chi l'ha messa, oltre all'utente. Può mancare qualcuno: Telegram a volte dice solo quanti sono.
    pub who: Vec<String>,
}

impl Reaction {
    /// Quante persone hanno reagito senza che se ne sappia il nome.
    pub fn unnamed(&self) -> usize {
        self.count.saturating_sub(self.who.len() + usize::from(self.mine))
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PollOption {
    pub name: String,
    pub votes: usize,
    pub mine: bool,
    /// Chi l'ha scelta, oltre all'utente.
    pub who: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Msg {
    pub id: String,
    pub ts: i64,
    pub from_me: bool,
    /// Identificativo di chi scrive (o nome, per Telegram).
    pub sender: String,
    /// Nome da mostrare; calcolato in lettura.
    pub sender_name: String,
    pub text: String,
    pub kind: Kind,
    pub status: i64,
    pub edited: bool,
    pub deleted: bool,
    pub starred: bool,
    /// Fissato nella chat: lo riempie chi mostra la conversazione.
    pub pinned: bool,
    pub quote_id: String,
    pub quote_sender: String,
    pub quote_text: String,
    /// File scaricato sul Mac, se c'è.
    pub file: String,
    /// Da vedere una volta sola; vedi `once`.
    pub once: i64,
    /// Messaggio originale: serve per scaricare, inoltrare, citare e votare. Non viene caricato negli elenchi.
    pub raw: Vec<u8>,
    /// Il messaggio di cui questo è un'altra copia, e se è di qualità migliore. Vedi `fold`.
    pub copy_of: Option<(String, bool)>,
    pub reactions: Vec<Reaction>,
    /// Per i miei: chi l'ha letto e quando, dal primo. Lo riempie l'interfaccia per la chat aperta.
    pub read: Vec<(String, i64)>,
    pub poll: Vec<PollOption>,
}

impl Msg {
    /// Riga di anteprima: "Foto: didascalia", oppure il testo.
    pub fn summary(&self) -> String {
        if self.deleted {
            return t!("Messaggio eliminato", "Deleted message").into();
        }
        if self.once > 0 {
            let what = if self.kind == Kind::Text { t!("Messaggio", "Message") } else { self.kind.label() };
            return tf!("{what} da vedere una volta", "{what}, view once");
        }
        let text = self.text.split_whitespace().collect::<Vec<_>>().join(" ");
        match (self.kind.label(), text.is_empty()) {
            ("", _) => text,
            (label, true) => label.into(),
            (label, false) => format!("{label}: {text}"),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Section {
    #[default]
    Chats,
    Archived,
    Channels,
}

/// Una persona di un gruppo e l'ultimo messaggio che ha letto.
#[derive(Clone, Debug)]
pub struct Reader {
    pub id: String,
    pub name: String,
    pub msg: String,
    /// Quando l'ha letto.
    pub ts: i64,
    /// Quando il messaggio era stato inviato.
    pub sent: i64,
}

pub const STATUS_CHAT: &str = "status@broadcast";

#[derive(Clone)]
pub struct Store(Arc<Mutex<Connection>>);

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS settings(key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS accounts(id TEXT PRIMARY KEY, network TEXT NOT NULL, label TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS chats(
  account TEXT NOT NULL, id TEXT NOT NULL, title TEXT NOT NULL DEFAULT '',
  preview TEXT NOT NULL DEFAULT '', ts INTEGER NOT NULL DEFAULT 0, unread INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY(account, id)) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS chats_ts ON chats(ts DESC);
CREATE TABLE IF NOT EXISTS messages(
  account TEXT NOT NULL, chat TEXT NOT NULL, id TEXT NOT NULL, ts INTEGER NOT NULL,
  from_me INTEGER NOT NULL, sender TEXT NOT NULL, text TEXT NOT NULL,
  PRIMARY KEY(account, chat, id)) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS messages_ts ON messages(account, chat, ts);
-- rank: 1 = nome scelto dal contatto, 2 = nome in rubrica
CREATE TABLE IF NOT EXISTS names(
  account TEXT NOT NULL, id TEXT NOT NULL, name TEXT NOT NULL, rank INTEGER NOT NULL,
  PRIMARY KEY(account, id)) WITHOUT ROWID;
";

/// Modifiche successive allo schema iniziale, una voce per versione.
const MIGRATIONS: [&str; 12] = ["
ALTER TABLE chats ADD COLUMN draft TEXT NOT NULL DEFAULT '';
ALTER TABLE chats ADD COLUMN archived INTEGER NOT NULL DEFAULT 0;
ALTER TABLE chats ADD COLUMN pinned INTEGER NOT NULL DEFAULT 0;
ALTER TABLE chats ADD COLUMN muted_until INTEGER NOT NULL DEFAULT 0;
ALTER TABLE chats ADD COLUMN ephemeral INTEGER NOT NULL DEFAULT 0;
ALTER TABLE messages ADD COLUMN kind INTEGER NOT NULL DEFAULT 0;
ALTER TABLE messages ADD COLUMN status INTEGER NOT NULL DEFAULT 1;
ALTER TABLE messages ADD COLUMN edited INTEGER NOT NULL DEFAULT 0;
ALTER TABLE messages ADD COLUMN deleted INTEGER NOT NULL DEFAULT 0;
ALTER TABLE messages ADD COLUMN starred INTEGER NOT NULL DEFAULT 0;
ALTER TABLE messages ADD COLUMN quote_id TEXT NOT NULL DEFAULT '';
ALTER TABLE messages ADD COLUMN quote_sender TEXT NOT NULL DEFAULT '';
ALTER TABLE messages ADD COLUMN quote_text TEXT NOT NULL DEFAULT '';
ALTER TABLE messages ADD COLUMN file TEXT NOT NULL DEFAULT '';
ALTER TABLE messages ADD COLUMN once INTEGER NOT NULL DEFAULT 0;
ALTER TABLE messages ADD COLUMN raw BLOB NOT NULL DEFAULT x'';
CREATE TABLE reactions(
  account TEXT NOT NULL, chat TEXT NOT NULL, msg TEXT NOT NULL, sender TEXT NOT NULL, emoji TEXT NOT NULL,
  PRIMARY KEY(account, chat, msg, sender)) WITHOUT ROWID;
CREATE TABLE poll_options(
  account TEXT NOT NULL, chat TEXT NOT NULL, msg TEXT NOT NULL, position INTEGER NOT NULL, name TEXT NOT NULL,
  PRIMARY KEY(account, chat, msg, position)) WITHOUT ROWID;
CREATE TABLE poll_votes(
  account TEXT NOT NULL, chat TEXT NOT NULL, msg TEXT NOT NULL, voter TEXT NOT NULL, name TEXT NOT NULL,
  PRIMARY KEY(account, chat, msg, voter, name)) WITHOUT ROWID;
", "
ALTER TABLE chats ADD COLUMN role INTEGER NOT NULL DEFAULT 0;
ALTER TABLE chats ADD COLUMN parent TEXT NOT NULL DEFAULT '';
-- loose: trovato cercando media, fuori dal tratto di cronologia già scaricato
ALTER TABLE messages ADD COLUMN loose INTEGER NOT NULL DEFAULT 0;
", "
-- WhatsApp dà a ogni persona un codice anonimo e un numero: qui si ricorda la coppia
CREATE TABLE aliases(
  account TEXT NOT NULL, lid TEXT NOT NULL, phone TEXT NOT NULL,
  PRIMARY KEY(account, lid)) WITHOUT ROWID;
UPDATE chats SET title='' WHERE id NOT LIKE '%@g.us' AND title LIKE '+%' AND (title LIKE '%∙%' OR title LIKE '%•%');
DELETE FROM names WHERE name LIKE '+%' AND (name LIKE '%∙%' OR name LIKE '%•%');
", "
ALTER TABLE chats ADD COLUMN pin_order INTEGER NOT NULL DEFAULT 0;
CREATE INDEX messages_kind ON messages(account, kind, ts);
-- chi ha letto i messaggi inviati nei gruppi
CREATE TABLE receipts(
  account TEXT NOT NULL, chat TEXT NOT NULL, msg TEXT NOT NULL, reader TEXT NOT NULL, ts INTEGER NOT NULL,
  PRIMARY KEY(account, chat, msg, reader)) WITHOUT ROWID;
-- adesivi preferiti: raw è il riferimento di WhatsApp al file
CREATE TABLE stickers(
  account TEXT NOT NULL, hash TEXT NOT NULL, raw BLOB NOT NULL, ts INTEGER NOT NULL,
  PRIMARY KEY(account, hash)) WITHOUT ROWID;
", "
-- il testo dei vocali trascritti sul Mac
CREATE TABLE transcripts(
  account TEXT NOT NULL, chat TEXT NOT NULL, msg TEXT NOT NULL, text TEXT NOT NULL,
  PRIMARY KEY(account, chat, msg)) WITHOUT ROWID;
", "
-- chat di Telegram trovate cercando e aperte senza farne parte
ALTER TABLE chats ADD COLUMN visiting INTEGER NOT NULL DEFAULT 0;
", "
-- quante persone vale la riga: più di una quando Telegram dice solo il totale, e allora chi reagisce è '+' con l'emoji
ALTER TABLE reactions ADD COLUMN people INTEGER NOT NULL DEFAULT 1;
", "
-- messaggi da inviare: due = da quando riprovare; state = in attesa, consegnato e non confermato, fermo
CREATE TABLE queue(
  seq INTEGER PRIMARY KEY AUTOINCREMENT, account TEXT NOT NULL, chat TEXT NOT NULL, msg TEXT NOT NULL,
  action TEXT NOT NULL, born INTEGER NOT NULL, due INTEGER NOT NULL DEFAULT 0, tries INTEGER NOT NULL DEFAULT 0,
  state INTEGER NOT NULL DEFAULT 0, UNIQUE(account, chat, msg));
", "
-- ciò che l'API racconta agli altri programmi: si scrive solo se è accesa. detail = emoji, oppure il numero di prima
CREATE TABLE events(
  seq INTEGER PRIMARY KEY AUTOINCREMENT, ts INTEGER NOT NULL DEFAULT (CAST(strftime('%s','now') AS INTEGER)), kind TEXT NOT NULL,
  account TEXT NOT NULL, chat TEXT NOT NULL, msg TEXT NOT NULL, sender TEXT NOT NULL DEFAULT '', detail TEXT NOT NULL DEFAULT '');
-- indirizzi da chiamare a ogni evento; cursor = l'ultimo consegnato
CREATE TABLE hooks(
  id TEXT PRIMARY KEY, url TEXT NOT NULL, secret TEXT NOT NULL, kinds TEXT NOT NULL DEFAULT '', cursor INTEGER NOT NULL,
  tries INTEGER NOT NULL DEFAULT 0, due INTEGER NOT NULL DEFAULT 0, error TEXT NOT NULL DEFAULT '') WITHOUT ROWID;
-- ciò che un'AI collegata chiede di fare alla finestra aperta
CREATE TABLE requests(
  seq INTEGER PRIMARY KEY AUTOINCREMENT, born INTEGER NOT NULL, name TEXT NOT NULL, arguments TEXT NOT NULL,
  taken INTEGER NOT NULL DEFAULT 0, answer TEXT);
CREATE TRIGGER event_new AFTER INSERT ON messages
WHEN NEW.loose=0 AND NEW.chat<>'status@broadcast' AND (NEW.from_me=0 OR NEW.status>0)
  AND NEW.ts>CAST(strftime('%s','now') AS INTEGER)-86400 AND (SELECT value FROM settings WHERE key='api')='1'
BEGIN
  INSERT INTO events(kind,account,chat,msg,sender)
  VALUES(CASE WHEN NEW.from_me THEN 'message.sent' ELSE 'message.received' END, NEW.account, NEW.chat, NEW.id, NEW.sender);
END;
CREATE TRIGGER event_status AFTER UPDATE OF status ON messages
WHEN NEW.from_me=1 AND NEW.status<>OLD.status AND NEW.status<>0 AND NEW.chat<>'status@broadcast'
  AND (SELECT value FROM settings WHERE key='api')='1'
BEGIN
  INSERT INTO events(kind,account,chat,msg,detail)
  VALUES(CASE NEW.status WHEN 1 THEN 'message.sent' WHEN 2 THEN 'message.delivered' WHEN 3 THEN 'message.read' ELSE 'message.failed' END,
    NEW.account, NEW.chat, NEW.id, CASE WHEN OLD.id<>NEW.id THEN OLD.id ELSE '' END);
END;
CREATE TRIGGER event_edit AFTER UPDATE OF text ON messages
WHEN NEW.edited=1 AND NEW.deleted=0 AND NEW.text<>OLD.text AND (SELECT value FROM settings WHERE key='api')='1'
BEGIN
  INSERT INTO events(kind,account,chat,msg,sender) VALUES('message.edited', NEW.account, NEW.chat, NEW.id, NEW.sender);
END;
CREATE TRIGGER event_deleted AFTER UPDATE OF deleted ON messages
WHEN NEW.deleted=1 AND OLD.deleted=0 AND (SELECT value FROM settings WHERE key='api')='1'
BEGIN
  INSERT INTO events(kind,account,chat,msg,sender) VALUES('message.deleted', NEW.account, NEW.chat, NEW.id, NEW.sender);
END;
", "
-- foto e video che WhatsApp manda due volte: id è la copia, parent il messaggio che si vede
CREATE TABLE copies(
  account TEXT NOT NULL, chat TEXT NOT NULL, id TEXT NOT NULL, parent TEXT NOT NULL, better INTEGER NOT NULL,
  PRIMARY KEY(account, chat, id)) WITHOUT ROWID;
CREATE INDEX copies_parent ON copies(account, chat, parent);
", "
-- identità, contatti, gruppi e chiavi di Tacitus: il telefono qui non c'è, stanno solo in questo archivio
CREATE TABLE tacitus(
  account TEXT NOT NULL, kind TEXT NOT NULL, id TEXT NOT NULL, value TEXT NOT NULL,
  PRIMARY KEY(account, kind, id)) WITHOUT ROWID;
-- l'ordine di arrivo tra messaggi dello stesso secondo; dove la rete non lo garantisce resta zero
ALTER TABLE messages ADD COLUMN place INTEGER NOT NULL DEFAULT 0;
", "
-- i messaggi fissati dentro una chat; at è in millesimi, come lo scrive chi fissa
CREATE TABLE pins(
  account TEXT NOT NULL, chat TEXT NOT NULL, msg TEXT NOT NULL, at INTEGER NOT NULL,
  PRIMARY KEY(account, chat, msg)) WITHOUT ROWID;
"];

const MESSAGE_COLUMNS: &str = "m.id, m.ts, m.from_me, m.sender, COALESCE(n.name, m.sender), m.text, m.kind, m.status,
 m.edited, m.deleted, m.starred, m.quote_id, m.quote_sender, m.quote_text, m.file, m.once, m.account";

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        Self::init(Connection::open(path)?)
    }

    /// Per il collegamento alle AI, accanto all'app aperta: non tocca i messaggi in attesa.
    pub fn open_shared(path: &Path) -> Result<Self> {
        let conn = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        let version: usize = conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))? as usize;
        if version != MIGRATIONS.len() {
            anyhow::bail!(t!("apri prima Piuma, così aggiorna l'archivio", "open Piuma first, so it updates the archive"));
        }
        Ok(Self(Arc::new(Mutex::new(conn))))
    }

    /// Cambia quando un altro processo scrive nell'archivio.
    pub fn data_version(&self) -> i64 {
        self.db().query_row("PRAGMA data_version", [], |r| r.get(0)).unwrap_or(0)
    }

    pub fn transcript(&self, account: &str, chat: &str, id: &str) -> Option<String> {
        self.db()
            .query_row("SELECT text FROM transcripts WHERE account=?1 AND chat=?2 AND msg=?3", [account, chat, id], |r| r.get(0))
            .ok()
    }

    pub fn transcripts(&self, account: &str, chat: &str) -> std::collections::HashMap<String, String> {
        let conn = self.db();
        let read = || -> rusqlite::Result<_> {
            let mut stmt = conn.prepare_cached("SELECT msg, text FROM transcripts WHERE account=?1 AND chat=?2")?;
            stmt.query_map([account, chat], |r| Ok((r.get(0)?, r.get(1)?)))?.collect()
        };
        read().unwrap_or_default()
    }

    pub fn set_transcript(&self, account: &str, chat: &str, id: &str, text: &str) -> Result<()> {
        self.run(
            "INSERT INTO transcripts VALUES(?1,?2,?3,?4) ON CONFLICT DO UPDATE SET text=excluded.text",
            params![account, chat, id, text],
        )
    }

    /// In tutte le chat e negli account, dal più recente.
    pub fn search_everywhere(&self, text: &str, limit: usize) -> Result<Vec<(String, String, Msg)>> {
        let places: Vec<(String, String, String)> = {
            let conn = self.db();
            let mut stmt = conn.prepare_cached(
                "SELECT account, chat, id FROM messages WHERE deleted=0 AND loose=0 AND once=0 AND instr(lower(text), lower(?1))>0
                 ORDER BY ts DESC LIMIT ?2",
            )?;
            stmt.query_map(params![text, limit as i64], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<rusqlite::Result<_>>()?
        };
        Ok(places.into_iter().filter_map(|(a, c, id)| self.message(&a, &c, &id).map(|m| (a, c, m))).collect())
    }

    pub fn in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Self> {
        conn.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA cache_size=-2048;",
        )?;
        conn.execute_batch(SCHEMA)?;
        let version: usize = conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))? as usize;
        for (index, migration) in MIGRATIONS.iter().enumerate().skip(version) {
            conn.execute_batch(&format!("BEGIN; {migration} PRAGMA user_version={}; COMMIT;", index + 1))?;
        }
        // Le chat solo visitate non si conservano, a meno che ci sia una bozza.
        conn.execute_batch(
            "BEGIN;
             DELETE FROM messages WHERE (account, chat) IN (SELECT account, id FROM chats WHERE visiting=1 AND draft='');
             DELETE FROM chats WHERE visiting=1 AND draft='';
             COMMIT;",
        )?;
        // Ciò che era in attesa quando l'app si è chiusa non è partito, a meno che sia ancora in coda.
        conn.execute(
            "UPDATE messages SET status=-1 WHERE status=0 AND NOT EXISTS
             (SELECT 1 FROM queue q WHERE q.account=messages.account AND q.chat=messages.chat AND q.msg=messages.id AND q.state<2)",
            [],
        )?;
        Ok(Self(Arc::new(Mutex::new(conn))))
    }

    fn db(&self) -> MutexGuard<'_, Connection> {
        self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Raggruppa molte scritture in una sola transazione (cronologia iniziale).
    pub fn batch(&self, work: impl FnOnce(&Connection) -> rusqlite::Result<()>) -> Result<()> {
        let mut conn = self.db();
        let tx = conn.transaction()?;
        work(&tx)?;
        tx.commit()?;
        Ok(())
    }

    /// Un evento per chi usa l'API, se è accesa. I messaggi nuovi e i loro stati si raccontano da soli: vedi `event_new`.
    pub fn tell(&self, kind: &str, account: &str, chat: &str, id: &str, sender: &str, detail: &str) -> Result<()> {
        self.run(
            "INSERT INTO events(kind,account,chat,msg,sender,detail) SELECT ?1,?2,?3,?4,?5,?6 WHERE (SELECT value FROM settings WHERE key='api')='1'",
            [kind, account, chat, id, sender, detail],
        )
    }

    /// Una lettura qualsiasi, per le tabelle che appartengono a un solo modulo.
    pub fn read<T>(&self, sql: &str, values: impl rusqlite::Params, row: impl FnMut(&rusqlite::Row) -> rusqlite::Result<T>) -> Result<Vec<T>> {
        let conn = self.db();
        let mut stmt = conn.prepare_cached(sql)?;
        Ok(stmt.query_map(values, row)?.collect::<rusqlite::Result<_>>()?)
    }

    pub fn setting(&self, key: &str) -> Option<String> {
        self.db()
            .query_row("SELECT value FROM settings WHERE key=?1", [key], |r| r.get(0))
            .optional()
            .ok()
            .flatten()
    }

    /// Le conferme di lettura si possono togliere solo su WhatsApp: le regole di Telegram vietano alle app di nasconderle.
    pub fn sends_receipts(&self, network: Network) -> bool {
        network == Network::Telegram || self.setting("read_receipts").as_deref() != Some("0")
    }

    /// I valori di un'impostazione e di quelle che la precisano dopo i due punti.
    pub fn settings_under(&self, key: &str) -> Vec<String> {
        let conn = self.db();
        let read = || -> rusqlite::Result<Vec<String>> {
            conn.prepare_cached("SELECT value FROM settings WHERE key=?1 OR instr(key, ?1 || ':')=1")?.query_map([key], |r| r.get(0))?.collect()
        };
        read().unwrap_or_default()
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        self.db().execute(
            "INSERT INTO settings VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            [key, value],
        )?;
        Ok(())
    }

    pub fn accounts(&self) -> Result<Vec<Account>> {
        let conn = self.db();
        let mut stmt = conn.prepare("SELECT id, network, label FROM accounts ORDER BY rowid")?;
        let rows = stmt.query_map([], |r| {
            Ok(Account {
                id: r.get(0)?,
                network: Network::from_code(&r.get::<_, String>(1)?),
                label: r.get(2)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn add_account(&self, network: Network) -> Result<Account> {
        let existing = self.accounts()?;
        let number = (1..)
            .find(|n| !existing.iter().any(|a| a.id == format!("{}-{n}", network.code())))
            .unwrap_or(1);
        let name = network.name();
        let account = Account {
            id: format!("{}-{number}", network.code()),
            network,
            label: format!("{name} {number}"),
        };
        self.db().execute(
            "INSERT INTO accounts VALUES(?1,?2,?3)",
            [&account.id, network.code(), &account.label],
        )?;
        Ok(account)
    }

    /// Chat di tutti gli account (o di uno solo): prima le fissate, poi dalla più recente.
    pub fn chats(&self, account: Option<&str>, search: &str, section: Section, limit: usize) -> Result<Vec<ChatRow>> {
        self.rows(account, search, section, limit, false, None)
    }

    /// Solo quelle con qualcosa da leggere. `open` è la chat aperta: resta in elenco anche se si è appena letta.
    pub fn unread_chats(&self, account: Option<&str>, section: Section, limit: usize, open: Option<(&str, &str)>) -> Result<Vec<ChatRow>> {
        self.rows(account, "", section, limit, false, Some(open.unwrap_or_default()))
    }

    /// `visited`: anche le chat aperte dalla ricerca di Telegram, che nell'elenco non stanno.
    fn rows(&self, account: Option<&str>, search: &str, section: Section, limit: usize, visited: bool, unread: Option<(&str, &str)>) -> Result<Vec<ChatRow>> {
        let conn = self.db();
        // Cercando si guardano anche le chat archiviate.
        let place = match section {
            Section::Chats if search.is_empty() => "archived=0 AND id NOT LIKE '%@newsletter'",
            Section::Chats => "id NOT LIKE '%@newsletter'",
            Section::Archived => "archived=1",
            Section::Channels => "id LIKE '%@newsletter'",
        };
        let mut stmt = conn.prepare_cached(&format!(
            "SELECT * FROM (
               SELECT c.account, a.network, c.id, COALESCE(NULLIF(c.title,''), n.name, '') AS title, c.preview, c.ts,
                      c.unread, c.draft, c.archived, c.pinned, c.muted_until, c.ephemeral, c.role, c.parent, c.pin_order, c.visiting,
                      COALESCE((SELECT name FROM names WHERE account=c.account AND id=c.parent), '') AS community
               FROM chats c JOIN accounts a ON a.id=c.account
               LEFT JOIN names n ON n.account=c.account AND n.id=c.id
               WHERE (?1 IS NULL OR c.account=?1) AND c.id<>'{STATUS_CHAT}' AND c.role<>1)
             WHERE {place} AND (visiting=0 OR ?4) AND (?5 IS NULL OR unread<>0 OR (account=?5 AND id=?6)) AND (?2<>'' OR ts>0 OR pinned>0 OR archived=1 OR unread<>0) AND (?2='' OR instr(lower(title), lower(?2))>0 OR instr(lower(community), lower(?2))>0 OR instr(id, ?2)>0)
             ORDER BY pinned>0 DESC, CASE WHEN pinned>0 THEN pin_order ELSE 0 END, pinned=0 AND draft<>'' DESC, ts DESC LIMIT ?3",
        ))?;
        let rows = stmt.query_map(params![account, search, limit as i64, visited, unread.map(|o| o.0), unread.map(|o| o.1)], |r| {
            let id: String = r.get(2)?;
            let title: String = r.get(3)?;
            Ok(ChatRow {
                account: r.get(0)?,
                network: Network::from_code(&r.get::<_, String>(1)?),
                title: if title.is_empty() { fallback_title(&id) } else { title },
                id,
                preview: with_names(&conn, &r.get::<_, String>(0)?, in_language(r.get(4)?, crate::lang::english())),
                ts: r.get(5)?,
                unread: r.get(6)?,
                draft: r.get(7)?,
                archived: r.get(8)?,
                pinned: r.get::<_, i64>(9)? > 0,
                muted_until: r.get(10)?,
                ephemeral: r.get(11)?,
                role: r.get(12)?,
                parent: r.get(13)?,
                visiting: r.get(15)?,
                community: r.get(16)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Messaggi da leggere per account, senza le chat silenziate o archiviate.
    pub fn unread_counts(&self) -> Result<HashMap<String, i64>> {
        let now = jiff::Timestamp::now().as_millisecond();
        let conn = self.db();
        let mut stmt = conn.prepare_cached(
            "SELECT account, SUM(MAX(unread, 0)) FROM chats
             WHERE archived=0 AND visiting=0 AND role<>1 AND muted_until>=0 AND muted_until<=?1 GROUP BY account",
        )?;
        let rows = stmt.query_map([now], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Il testo come si legge in chat, con i nomi al posto dei numeri nelle menzioni.
    pub fn readable(&self, account: &str, text: &str) -> String {
        with_names(&self.db(), account, text.into())
    }

    pub fn chat(&self, account: &str, id: &str) -> Option<ChatRow> {
        // Pochi risultati: l'identificativo è quasi unico tra gli account.
        [Section::Chats, Section::Archived, Section::Channels]
            .into_iter()
            .find_map(|s| self.rows(Some(account), id, s, 20, true, None).ok()?.into_iter().find(|c| c.id == id))
    }

    pub fn has_chat(&self, account: &str, id: &str) -> bool {
        self.db().query_row("SELECT 1 FROM chats WHERE account=?1 AND id=?2", [account, id], |_| Ok(())).is_ok()
    }

    /// Prepara una chat trovata cercando, senza metterla nell'elenco. Una già presente resta com'è.
    pub fn visit(&self, account: &str, id: &str, title: &str, role: i64) -> Result<()> {
        if self.has_chat(account, id) {
            return Ok(());
        }
        self.batch(|c| {
            put_chat(c, account, id, Some(title), 0, None)?;
            put_role(c, account, id, role, "")?;
            c.execute("UPDATE chats SET visiting=1 WHERE account=?1 AND id=?2", [account, id]).map(drop)
        })
    }

    /// Nome in rubrica, o il numero leggibile.
    pub fn name(&self, account: &str, id: &str) -> String {
        self.known_name(account, id).unwrap_or_else(|| fallback_title(id))
    }

    /// Vero se il nome viene dalla rubrica, e non da come la persona si fa chiamare.
    pub fn saved_contact(&self, account: &str, id: &str) -> bool {
        self.db().query_row("SELECT rank>=2 FROM names WHERE account=?1 AND id=?2", [account, id], |r| r.get(0)).unwrap_or(false)
    }

    pub fn known_name(&self, account: &str, id: &str) -> Option<String> {
        self.db().query_row("SELECT name FROM names WHERE account=?1 AND id=?2", [account, id], |r| r.get(0)).ok()
    }

    /// L'identificativo con cui Piuma conosce questa persona: il numero, quando si sa.
    pub fn canonical(&self, account: &str, id: &str) -> String {
        canonical(&self.db(), account, id)
    }

    /// Il codice anonimo di chi ha questo numero, se si conosce.
    pub fn anonymous(&self, account: &str, phone: &str) -> Option<String> {
        self.db().query_row("SELECT lid FROM aliases WHERE account=?1 AND phone=?2", [account, phone], |r| r.get(0)).ok()
    }

    /// Unisce i doppioni: ogni coppia è (codice anonimo, numero).
    pub fn link_people(&self, account: &str, pairs: &[(String, String)]) -> Result<()> {
        self.batch(|c| link_people(c, account, pairs))
    }

    /// Persone conosciute, per scegliere destinatari e partecipanti.
    pub fn people(&self, account: &str, search: &str, limit: usize) -> Result<Vec<(String, String)>> {
        let conn = self.db();
        let mut stmt = conn.prepare_cached(
            "SELECT id, name FROM names WHERE account=?1 AND (id LIKE '%@s.whatsapp.net'
              OR EXISTS(SELECT 1 FROM tacitus t WHERE t.account=?1 AND t.kind='contact' AND t.id=names.id AND json_extract(t.value,'$.active')))
             AND (?2='' OR instr(lower(name), lower(?2))>0 OR instr(id, ?2)>0) ORDER BY rank DESC, lower(name) LIMIT ?3",
        )?;
        let rows = stmt.query_map(params![account, search, limit as i64], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Ultimi `limit` messaggi della chat, in ordine cronologico.
    /// Nello stesso secondo, su Tacitus, vale l'ordine di arrivo: il server consegna in fila.
    pub fn messages(&self, account: &str, chat: &str, limit: usize) -> Result<Vec<Msg>> {
        let mut messages = self.select_messages(
            "m.account=?1 AND m.chat=?2 AND m.loose=0 ORDER BY m.ts DESC, m.place DESC, m.id DESC LIMIT ?3",
            params![account, chat, limit as i64],
        )?;
        messages.reverse();
        let conn = self.db();
        for msg in &mut messages {
            load_extras(&conn, account, chat, msg)?;
        }
        Ok(messages)
    }

    pub fn message(&self, account: &str, chat: &str, id: &str) -> Option<Msg> {
        self.select_messages("m.account=?1 AND m.chat=?2 AND m.id=?3", params![account, chat, id]).ok()?.pop()
    }

    /// Le risposte di un sondaggio, in ordine.
    pub fn poll_options(&self, account: &str, chat: &str, id: &str) -> Vec<PollOption> {
        let Some(mut msg) = self.message(account, chat, id).filter(|m| m.kind == Kind::Poll) else { return Vec::new() };
        let _ = load_extras(&self.db(), account, chat, &mut msg);
        msg.poll
    }

    pub fn votes_of(&self, account: &str, chat: &str, id: &str, voter: &str) -> Vec<String> {
        self.read("SELECT name FROM poll_votes WHERE account=?1 AND chat=?2 AND msg=?3 AND voter=?4", [account, chat, id, voter], |r| r.get(0)).unwrap_or_default()
    }

    /// Ricerca nel testo di una chat, dal più recente.
    pub fn search_messages(&self, account: &str, chat: &str, text: &str, limit: usize) -> Result<Vec<Msg>> {
        self.select_messages(
            "m.account=?1 AND m.chat=?2 AND m.deleted=0 AND m.loose=0 AND instr(lower(m.text), lower(?3))>0 ORDER BY m.ts DESC LIMIT ?4",
            params![account, chat, text, limit as i64],
        )
    }

    /// Media, documenti o link di una chat, dal più recente. Mai quelli da vedere una volta.
    pub fn shelf(&self, account: &str, chat: &str, shelf: Shelf, limit: usize) -> Result<Vec<Msg>> {
        let what = match shelf {
            Shelf::Media => format!("m.kind IN ({}, {}, {})", Kind::Image as i64, Kind::Video as i64, Kind::Gif as i64),
            Shelf::Documents => format!("m.kind={}", Kind::Document as i64),
            Shelf::Links => "(instr(m.text, 'https://')>0 OR instr(m.text, 'http://')>0)".into(),
        };
        self.select_messages(
            &format!("m.account=?1 AND m.chat=?2 AND m.deleted=0 AND m.once=0 AND {what} ORDER BY m.ts DESC LIMIT ?3"),
            params![account, chat, limit as i64],
        )
    }

    /// La chat in cui si trova un messaggio.
    pub fn chat_of(&self, account: &str, id: &str) -> Option<String> {
        self.db().query_row("SELECT chat FROM messages WHERE account=?1 AND id=?2", [account, id], |r| r.get(0)).ok()
    }

    /// Le GIF ricevute e inviate, dalla più recente.
    pub fn gifs(&self, account: &str, limit: usize) -> Result<Vec<Msg>> {
        self.select_messages(
            "m.account=?1 AND m.kind=?2 AND m.deleted=0 AND m.once=0 ORDER BY m.ts DESC LIMIT ?3",
            params![account, Kind::Gif as i64, limit as i64],
        )
    }

    /// Video il cui contenuto originale risponde a `is_gif`: diventano GIF.
    pub fn mark_gifs(&self, account: &str, is_gif: impl Fn(&[u8]) -> bool) -> Result<usize> {
        let found: Vec<(String, String)> = {
            let conn = self.db();
            let mut stmt = conn.prepare("SELECT chat, id, raw FROM messages WHERE account=?1 AND kind=?2 AND length(raw)>0")?;
            let rows = stmt.query_map(params![account, Kind::Video as i64], |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, Vec<u8>>(2)?)))?;
            let rows = rows.collect::<rusqlite::Result<Vec<_>>>()?;
            rows.into_iter().filter(|(_, _, raw)| is_gif(raw)).map(|(chat, id, _)| (chat, id)).collect()
        };
        self.batch(|c| {
            for (chat, id) in &found {
                c.execute("UPDATE messages SET kind=?4 WHERE account=?1 AND chat=?2 AND id=?3", params![account, chat, id, Kind::Gif as i64])?;
            }
            Ok(())
        })?;
        Ok(found.len())
    }

    /// Unisce le foto doppie arrivate prima che Piuma le riconoscesse. `read` dice di chi è copia un originale, se è migliore, e l'originale ripulito.
    pub fn merge_copies(&self, account: &str, read: impl Fn(&[u8]) -> Option<(String, bool, Vec<u8>)>) -> Result<usize> {
        let found: Vec<_> = {
            let conn = self.db();
            let mut stmt = conn.prepare("SELECT chat, id, raw FROM messages WHERE account=?1 AND kind IN (?2,?3) AND loose=0 AND deleted=0 AND length(raw)>0")?;
            let rows = stmt.query_map(params![account, Kind::Image as i64, Kind::Video as i64], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Vec<u8>>(2)?))
            })?;
            let mut found = Vec::new();
            for row in rows {
                let (chat, id, raw) = row?;
                if let Some((parent, better, raw)) = read(&raw) {
                    found.push((chat, id, parent, better, raw));
                }
            }
            found
        };
        let mut merged = 0;
        self.batch(|c| {
            for (chat, id, parent, better, raw) in &found {
                c.execute("INSERT OR IGNORE INTO copies VALUES(?1,?2,?3,?4,?5)", params![account, chat, id, parent, better])?;
                c.execute("UPDATE messages SET raw=?4 WHERE account=?1 AND chat=?2 AND id=?3", params![account, chat, id, raw])?;
                merged += usize::from(fold_stored(c, account, chat, id, parent, *better)?);
            }
            Ok(())
        })?;
        Ok(merged)
    }

    /// Gruppi di una community presenti nell'elenco.
    pub fn set_role(&self, account: &str, chat: &str, role: i64, parent: &str) -> Result<()> {
        self.batch(|c| put_role(c, account, chat, role, parent))
    }

    pub fn starred(&self, account: &str, chat: &str) -> Result<Vec<Msg>> {
        self.select_messages(
            "m.account=?1 AND m.chat=?2 AND m.starred=1 ORDER BY m.ts DESC LIMIT 200",
            params![account, chat],
        )
    }

    /// Stati delle ultime 24 ore: gli altri sono scaduti.
    pub fn statuses(&self, account: &str, now: i64) -> Result<Vec<Msg>> {
        self.select_messages(
            "m.account=?1 AND m.chat=?2 AND m.ts>?3 AND m.deleted=0 ORDER BY m.sender, m.ts",
            params![account, STATUS_CHAT, now - 86_400],
        )
    }

    /// Messaggi ricevuti e non ancora letti: (id, mittente).
    pub fn unread_messages(&self, account: &str, chat: &str) -> Result<Vec<(String, String)>> {
        let conn = self.db();
        let mut stmt = conn.prepare_cached(
            "SELECT id, sender FROM messages WHERE account=?1 AND chat=?2 AND from_me=0 ORDER BY ts DESC
             LIMIT (SELECT MAX(unread,0) FROM chats WHERE account=?1 AND id=?2)",
        )?;
        let rows = stmt.query_map([account, chat], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    fn select_messages(&self, filter: &str, values: impl rusqlite::Params) -> Result<Vec<Msg>> {
        let conn = self.db();
        let mut stmt = conn.prepare_cached(&format!(
            "SELECT {MESSAGE_COLUMNS} FROM messages m LEFT JOIN names n ON n.account=m.account AND n.id=m.sender WHERE {filter}"
        ))?;
        let rows = stmt.query_map(values, |r| {
            let name: String = r.get(4)?;
            let account: String = r.get(16)?;
            Ok(Msg {
                id: r.get(0)?,
                ts: r.get(1)?,
                from_me: r.get(2)?,
                sender: r.get(3)?,
                sender_name: if name.contains('@') { fallback_title(&name) } else { name },
                text: with_names(&conn, &account, r.get(5)?),
                kind: Kind::from_db(r.get(6)?),
                status: r.get(7)?,
                edited: r.get(8)?,
                deleted: r.get(9)?,
                starred: r.get(10)?,
                quote_id: r.get(11)?,
                quote_sender: person(&conn, &account, r.get(12)?),
                quote_text: with_names(&conn, &account, r.get(13)?),
                file: r.get(14)?,
                once: r.get(15)?,
                ..Default::default()
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn raw(&self, account: &str, chat: &str, id: &str) -> Option<Vec<u8>> {
        self.db()
            .query_row("SELECT raw FROM messages WHERE account=?1 AND chat=?2 AND id=?3", [account, chat, id], |r| r.get(0))
            .ok()
            .filter(|raw: &Vec<u8>| !raw.is_empty())
    }

    /// Esegue una singola scrittura.
    pub fn run(&self, sql: &str, values: impl rusqlite::Params) -> Result<()> {
        self.db().prepare_cached(sql)?.execute(values)?;
        Ok(())
    }

    pub fn set_draft(&self, account: &str, chat: &str, text: &str) -> Result<()> {
        self.run("UPDATE chats SET draft=?3 WHERE account=?1 AND id=?2", params![account, chat, text])
    }

    pub fn set_unread(&self, account: &str, chat: &str, unread: i64) -> Result<()> {
        self.run("UPDATE chats SET unread=?3 WHERE account=?1 AND id=?2", params![account, chat, unread])
    }

    pub fn set_archived(&self, account: &str, chat: &str, on: bool) -> Result<()> {
        self.run("UPDATE chats SET archived=?3 WHERE account=?1 AND id=?2", params![account, chat, on])
    }

    pub fn set_pinned(&self, account: &str, chat: &str, on: bool) -> Result<()> {
        // Chi arriva si mette in fondo; chi è già fissato resta dov'è.
        self.run(
            "UPDATE chats SET pinned=?3, pin_order=CASE WHEN ?3=0 THEN 0 WHEN pinned>0 THEN pin_order ELSE (SELECT MAX(pin_order)+1 FROM chats) END
             WHERE account=?1 AND id=?2",
            params![account, chat, on],
        )
    }

    /// Nuovo ordine delle chat fissate. Se se ne vede solo una parte, le altre tengono il loro posto.
    pub fn order_pins(&self, wanted: &[(String, String)]) -> Result<()> {
        let mut all: Vec<(String, String)> = self
            .chats(None, "", Section::Chats, 1000)?
            .into_iter()
            .take_while(|c| c.pinned)
            .map(|c| (c.account, c.id))
            .collect();
        let mut next = wanted.iter();
        for slot in all.iter_mut().filter(|slot| wanted.contains(slot)) {
            if let Some(key) = next.next() {
                *slot = key.clone();
            }
        }
        self.batch(|c| {
            for (index, (account, chat)) in all.iter().enumerate() {
                c.execute("UPDATE chats SET pin_order=?3 WHERE account=?1 AND id=?2", params![account, chat, index as i64 + 1])?;
            }
            Ok(())
        })
    }

    /// Fin dove ha letto ciascuno: messaggio, persona, nome e momento.
    pub fn readers(&self, account: &str, chat: &str) -> Result<Vec<Reader>> {
        let conn = self.db();
        let mut stmt = conn.prepare_cached(
            "SELECT r.reader, COALESCE(n.name, ''), m.id, r.ts, MAX(m.ts) FROM receipts r
             JOIN messages m ON m.account=r.account AND m.chat=r.chat AND m.id=r.msg
             LEFT JOIN names n ON n.account=r.account AND n.id=r.reader
             WHERE r.account=?1 AND r.chat=?2 GROUP BY r.reader ORDER BY r.ts",
        )?;
        let rows = stmt.query_map([account, chat], |r| {
            Ok(Reader { id: r.get(0)?, name: r.get(1)?, msg: r.get(2)?, ts: r.get(3)?, sent: r.get(4)? })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Chi ha letto ogni mio messaggio e quando, dal primo che ha letto.
    pub fn read_times(&self, account: &str, chat: &str, since: i64) -> Result<HashMap<String, Vec<(String, i64)>>> {
        let conn = self.db();
        let mut stmt = conn.prepare_cached(
            "SELECT r.msg, COALESCE(n.name, '+' || substr(r.reader, 1, instr(r.reader || '@', '@') - 1)), r.ts FROM receipts r
             JOIN messages m ON m.account=r.account AND m.chat=r.chat AND m.id=r.msg
             LEFT JOIN names n ON n.account=r.account AND n.id=r.reader
             WHERE r.account=?1 AND r.chat=?2 AND m.from_me=1 AND m.ts>=?3 ORDER BY r.ts",
        )?;
        let mut found: HashMap<String, Vec<(String, i64)>> = HashMap::new();
        for row in stmt.query_map(params![account, chat, since], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))? {
            let (msg, name, ts): (String, String, i64) = row?;
            found.entry(msg).or_default().push((name, ts));
        }
        Ok(found)
    }

    /// Il mio ultimo messaggio letto, se non si sa ancora a che ora.
    pub fn last_read(&self, account: &str, chat: &str) -> Option<String> {
        let last: String = self
            .db()
            .query_row(
                "SELECT id FROM messages WHERE account=?1 AND chat=?2 AND from_me=1 AND status>=?3 ORDER BY ts DESC, id DESC LIMIT 1",
                params![account, chat, delivery::READ],
                |r| r.get(0),
            )
            .ok()?;
        (self.read_by(account, chat, &last) == 0).then_some(last)
    }

    /// Su Telegram le conferme dicono solo fin dove si è letto.
    pub fn read_up_to(&self, account: &str, chat: &str, id: &str) -> Result<()> {
        self.run(
            "UPDATE messages SET status=?4 WHERE account=?1 AND chat=?2 AND id<=?3 AND from_me=1 AND status BETWEEN 1 AND ?4-1",
            params![account, chat, id, delivery::READ],
        )
    }

    /// Eliminati altrove. Fuori dai canali Telegram dice solo il numero, che è unico tra tutte le altre chat.
    pub fn forget_ids(&self, account: &str, channel: Option<&str>, ids: &[String]) -> Result<()> {
        let chats: Vec<(String, String)> = {
            let conn = self.db();
            let mut stmt = conn.prepare_cached(
                "SELECT chat FROM messages WHERE account=?1 AND id=?2 AND CASE WHEN ?3 IS NULL THEN chat NOT LIKE '-100%' ELSE chat=?3 END",
            )?;
            let mut found = Vec::new();
            for id in ids {
                for chat in stmt.query_map(params![account, id, channel], |r| r.get(0))? {
                    found.push((chat?, id.clone()));
                }
            }
            found
        };
        chats.iter().try_for_each(|(chat, id)| {
            self.tell("message.deleted", account, chat, id, "", "")?;
            self.forget_message(account, chat, id)
        })
    }

    pub fn set_quote(&self, account: &str, chat: &str, id: &str, quote: &Msg) -> Result<()> {
        self.run(
            "UPDATE messages SET quote_id=?4, quote_sender=?5, quote_text=?6 WHERE account=?1 AND chat=?2 AND id=?3",
            params![account, chat, id, quote.quote_id, quote.quote_sender, quote.quote_text],
        )
    }

    pub fn read_by(&self, account: &str, chat: &str, msg: &str) -> i64 {
        self.db()
            .query_row("SELECT COUNT(*) FROM receipts WHERE account=?1 AND chat=?2 AND msg=?3", [account, chat, msg], |r| r.get(0))
            .unwrap_or(0)
    }

    /// Contenuto originale e file degli adesivi passati nelle chat, dal più recente.
    pub fn sticker_messages(&self, account: &str, limit: usize) -> Result<Vec<(Vec<u8>, String)>> {
        let conn = self.db();
        let mut stmt = conn.prepare_cached(
            "SELECT raw, file FROM messages WHERE account=?1 AND kind=?2 AND deleted=0 AND once=0 AND length(raw)>0 ORDER BY ts DESC LIMIT ?3",
        )?;
        let rows = stmt.query_map(params![account, Kind::Sticker as i64, limit as i64], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn favorite_stickers(&self, account: &str) -> Result<Vec<(String, Vec<u8>)>> {
        let conn = self.db();
        let mut stmt = conn.prepare_cached("SELECT hash, raw FROM stickers WHERE account=?1 ORDER BY ts DESC")?;
        let rows = stmt.query_map([account], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// `raw` vuoto toglie l'adesivo dai preferiti.
    pub fn set_favorite_sticker(&self, account: &str, hash: &str, raw: &[u8], ts: i64) -> Result<()> {
        if raw.is_empty() {
            return self.run("DELETE FROM stickers WHERE account=?1 AND hash=?2", params![account, hash]);
        }
        self.run("INSERT INTO stickers VALUES(?1,?2,?3,?4) ON CONFLICT DO UPDATE SET raw=excluded.raw", params![account, hash, raw, ts])
    }

    pub fn set_muted(&self, account: &str, chat: &str, until: i64) -> Result<()> {
        self.run("UPDATE chats SET muted_until=?3 WHERE account=?1 AND id=?2", params![account, chat, until])
    }

    pub fn set_ephemeral(&self, account: &str, chat: &str, seconds: u32) -> Result<()> {
        self.run("UPDATE chats SET ephemeral=?3 WHERE account=?1 AND id=?2", params![account, chat, seconds])
    }

    pub fn set_starred(&self, account: &str, chat: &str, id: &str, on: bool) -> Result<()> {
        self.run("UPDATE messages SET starred=?4 WHERE account=?1 AND chat=?2 AND id=?3", params![account, chat, id, on])
    }

    pub fn set_file(&self, account: &str, chat: &str, id: &str, file: &str) -> Result<()> {
        self.run("UPDATE messages SET file=?4 WHERE account=?1 AND chat=?2 AND id=?3", params![account, chat, id, file])
    }

    /// Dopo l'apertura il contenuto non deve restare da nessuna parte.
    pub fn spend(&self, account: &str, chat: &str, id: &str) -> Result<()> {
        self.run(
            "UPDATE messages SET once=2, raw=x'', file='', text='' WHERE account=?1 AND chat=?2 AND id=?3",
            [account, chat, id],
        )
    }

    /// Lo stato avanza soltanto: una conferma arrivata in ritardo non toglie la lettura.
    pub fn advance_status(&self, account: &str, chat: &str, id: &str, status: i64) -> Result<()> {
        self.run(
            "UPDATE messages SET status=?4 WHERE account=?1 AND chat=?2 AND id=?3 AND from_me=1 AND status<?4",
            params![account, chat, id, status],
        )
    }

    pub fn fail(&self, account: &str, chat: &str, id: &str) -> Result<()> {
        self.run(
            "UPDATE messages SET status=-1 WHERE account=?1 AND chat=?2 AND id=?3 AND status=0",
            params![account, chat, id],
        )
    }

    pub fn edit(&self, account: &str, chat: &str, id: &str, text: &str) -> Result<()> {
        self.batch(|c| edit(c, account, chat, id, text))
    }

    pub fn mark_deleted(&self, account: &str, chat: &str, id: &str) -> Result<()> {
        self.batch(|c| mark_deleted(c, account, chat, id))
    }

    /// Toglie il messaggio solo da questo archivio.
    pub fn forget_message(&self, account: &str, chat: &str, id: &str) -> Result<()> {
        self.batch(|c| {
            for (table, column) in [("messages", "id"), ("reactions", "msg"), ("poll_options", "msg"), ("poll_votes", "msg"), ("pins", "msg")] {
                c.execute(&format!("DELETE FROM {table} WHERE account=?1 AND chat=?2 AND {column}=?3"), [account, chat, id])?;
            }
            refresh_preview(c, account, chat)
        })
    }

    pub fn clear_chat(&self, account: &str, chat: &str, remove: bool) -> Result<()> {
        self.batch(|c| {
            for table in ["messages", "reactions", "poll_options", "poll_votes", "receipts", "copies", "pins"] {
                c.execute(&format!("DELETE FROM {table} WHERE account=?1 AND chat=?2"), [account, chat])?;
            }
            if remove {
                c.execute("DELETE FROM chats WHERE account=?1 AND id=?2", [account, chat])?;
                return Ok(());
            }
            c.execute("UPDATE chats SET preview='', unread=0 WHERE account=?1 AND id=?2", [account, chat])?;
            Ok(())
        })
    }

    pub fn react(&self, account: &str, chat: &str, msg: &str, sender: &str, emoji: &str) -> Result<()> {
        self.batch(|c| react(c, account, chat, msg, sender, emoji).map(drop))
    }

    /// Fissa un messaggio nella chat, o lo toglie se non c'è un'ora. Oltre [`PINS`] esce il più vecchio.
    pub fn pin_message(&self, account: &str, chat: &str, msg: &str, at: Option<u64>) -> Result<()> {
        self.batch(|c| pin_message(c, account, chat, msg, at))
    }

    /// I messaggi fissati nella chat, dal più recente.
    pub fn pins(&self, account: &str, chat: &str) -> Vec<String> {
        let all = "SELECT p.msg FROM pins p JOIN messages m ON m.account=p.account AND m.chat=p.chat AND m.id=p.msg
                   WHERE p.account=?1 AND p.chat=?2 AND m.deleted=0 ORDER BY p.at DESC, p.msg DESC";
        self.read(all, [account, chat], |r| r.get(0)).unwrap_or_default()
    }

    pub fn own_reaction(&self, account: &str, chat: &str, msg: &str) -> Option<String> {
        own_reaction(&self.db(), account, chat, msg).ok().flatten()
    }

    pub fn vote(&self, account: &str, chat: &str, msg: &str, voter: &str, names: &[String]) -> Result<()> {
        self.batch(|c| {
            c.execute("DELETE FROM poll_votes WHERE account=?1 AND chat=?2 AND msg=?3 AND voter=?4", [account, chat, msg, voter])?;
            for name in names {
                c.execute("INSERT OR IGNORE INTO poll_votes VALUES(?1,?2,?3,?4,?5)", [account, chat, msg, voter, name])?;
            }
            Ok(())
        })
    }

    pub fn rename_account(&self, id: &str, label: &str) -> Result<()> {
        self.run("UPDATE accounts SET label=?2 WHERE id=?1", [id, label])
    }

    pub fn remove_account(&self, id: &str) -> Result<()> {
        self.batch(|c| {
            for table in ["messages", "chats", "names", "reactions", "poll_options", "poll_votes", "queue", "events", "copies", "pins", "tacitus"] {
                c.execute(&format!("DELETE FROM {table} WHERE account=?1"), [id])?;
            }
            c.execute("DELETE FROM settings WHERE instr(key, 'wall:' || ?1 || ':')=1", [id])?;
            c.execute("DELETE FROM accounts WHERE id=?1", [id])?;
            Ok(())
        })
    }

    pub fn put_message(&self, account: &str, chat: &str, msg: &Msg, count_unread: bool) -> Result<()> {
        self.batch(|c| put_message(c, account, chat, msg, count_unread))
    }

    pub fn put_name(&self, account: &str, id: &str, name: &str, rank: i64) -> Result<()> {
        self.batch(|c| put_name(c, account, id, name, rank))
    }
}

/// "39333…@s.whatsapp.net" diventa "+39333…"; gli altri identificativi restano leggibili.
pub fn fallback_title(id: &str) -> String {
    match id.split_once('@') {
        Some((user, "s.whatsapp.net")) => format!("+{user}"),
        Some((_, "g.us")) => t!("Gruppo senza nome", "Unnamed group").into(),
        Some((_, "newsletter")) => t!("Canale senza nome", "Unnamed channel").into(),
        Some(_) => t!("Contatto senza nome", "Unnamed contact").into(),
        None => id.into(),
    }
}

/// Chiave usata per le reazioni e i voti dell'utente, uguale su tutti gli account.
pub const ME: &str = "me";

/// Inizio della chiave di chi ha reagito senza che Telegram ne dica il nome.
const CROWD: char = '+';

fn load_extras(c: &Connection, account: &str, chat: &str, msg: &mut Msg) -> rusqlite::Result<()> {
    let mut stmt = c.prepare_cached(
        "SELECT r.emoji, r.sender, r.people, COALESCE(n.name, '') FROM reactions r
         LEFT JOIN names n ON n.account=r.account AND n.id=r.sender
         WHERE r.account=?1 AND r.chat=?2 AND r.msg=?3 ORDER BY r.emoji, n.name, r.sender",
    )?;
    let mut rows = stmt.query([account, chat, &msg.id])?;
    while let Some(r) = rows.next()? {
        let (emoji, sender, people, name): (String, String, i64, String) = (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?);
        if msg.reactions.last().is_none_or(|last| last.emoji != emoji) {
            msg.reactions.push(Reaction { emoji, ..Default::default() });
        }
        let Some(reaction) = msg.reactions.last_mut() else { continue };
        reaction.count += people as usize;
        // Un numero di Telegram senza nome non dice niente a nessuno.
        let known = !name.is_empty() || !(sender.starts_with(CROWD) || sender.parse::<i64>().is_ok());
        if sender == ME {
            reaction.mine = true;
        } else if known {
            reaction.who.push(if name.is_empty() { fallback_title(&sender) } else { name });
        }
    }
    msg.reactions.sort_by_key(|r| std::cmp::Reverse(r.count));
    if msg.kind == Kind::Poll {
        msg.poll = c
            .prepare_cached(
                "SELECT o.name, COUNT(v.voter), COALESCE(MAX(v.voter='me'),0) FROM poll_options o
                 LEFT JOIN poll_votes v ON v.account=o.account AND v.chat=o.chat AND v.msg=o.msg AND v.name=o.name
                 WHERE o.account=?1 AND o.chat=?2 AND o.msg=?3 GROUP BY o.position ORDER BY o.position",
            )?
            .query_map([account, chat, &msg.id], |r| {
                Ok(PollOption { name: r.get(0)?, votes: r.get::<_, i64>(1)? as usize, mine: r.get(2)?, who: Vec::new() })
            })?
            .collect::<rusqlite::Result<_>>()?;
        let mut stmt = c.prepare_cached(
            "SELECT v.name, v.voter, COALESCE(n.name, '') FROM poll_votes v
             LEFT JOIN names n ON n.account=v.account AND n.id=v.voter
             WHERE v.account=?1 AND v.chat=?2 AND v.msg=?3 AND v.voter<>'me' ORDER BY n.name, v.voter",
        )?;
        let mut rows = stmt.query([account, chat, &msg.id])?;
        while let Some(r) = rows.next()? {
            let (choice, voter, name): (String, String, String) = (r.get(0)?, r.get(1)?, r.get(2)?);
            if let Some(option) = msg.poll.iter_mut().find(|o| o.name == choice) {
                option.who.push(if name.is_empty() { fallback_title(&voter) } else { name });
            }
        }
    }
    Ok(())
}

pub fn put_message(
    c: &Connection,
    account: &str,
    chat: &str,
    msg: &Msg,
    count_unread: bool,
) -> rusqlite::Result<()> {
    if let Some((parent, better)) = msg.copy_of.as_ref().filter(|(parent, _)| *parent != msg.id) {
        c.prepare_cached("INSERT OR IGNORE INTO copies VALUES(?1,?2,?3,?4,?5)")?.execute(params![account, chat, msg.id, parent, better])?;
        if fold(c, account, chat, msg, parent, *better)? {
            return Ok(());
        }
    }
    let is_new = !c
        .prepare_cached("SELECT 1 FROM messages WHERE account=?1 AND chat=?2 AND id=?3 AND loose=0")?
        .exists([account, chat, &msg.id])?;
    // Se il messaggio c'è già non si toccano modifiche, eliminazioni e stelle.
    c.prepare_cached(
        "INSERT INTO messages(account,chat,id,ts,from_me,sender,text,kind,status,starred,quote_id,quote_sender,quote_text,file,raw,once,place)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,
           CASE WHEN ?1 LIKE 'tc%' THEN (SELECT COALESCE(MAX(place),0)+1 FROM messages WHERE account=?1 AND chat=?2 AND ts=?4) ELSE 0 END)
         ON CONFLICT DO UPDATE SET loose=0, status=MAX(status, excluded.status),
           kind=CASE WHEN status<=0 THEN excluded.kind ELSE kind END,
           file=CASE WHEN status<=0 AND excluded.file<>'' THEN excluded.file ELSE file END,
           text=CASE WHEN edited OR deleted OR once=2 THEN text ELSE excluded.text END,
           raw=CASE WHEN length(excluded.raw)>0 AND once<>2 AND NOT deleted THEN excluded.raw ELSE raw END",
    )?
    .execute(params![
        account, chat, msg.id, msg.ts, msg.from_me, msg.sender, msg.text, msg.kind as i64, msg.status, msg.starred,
        msg.quote_id, msg.quote_sender, msg.quote_text, msg.file, msg.raw, msg.once
    ])?;
    for (position, option) in msg.poll.iter().enumerate() {
        c.prepare_cached("INSERT OR IGNORE INTO poll_options VALUES(?1,?2,?3,?4,?5)")?
            .execute(params![account, chat, msg.id, position as i64, option.name])?;
    }
    if !is_new {
        // L'anteprima si rilegge dall'archivio: il messaggio potrebbe essere stato eliminato o modificato.
        return refresh_preview(c, account, chat);
    }
    let unread = i64::from(count_unread && !msg.from_me);
    c.prepare_cached(
        "INSERT INTO chats(account,id,preview,ts,unread) VALUES(?1,?2,?3,?4,?5)
         ON CONFLICT DO UPDATE SET
           preview=CASE WHEN excluded.ts>=ts OR preview='' THEN excluded.preview ELSE preview END,
           ts=MAX(ts, excluded.ts), unread=MAX(unread,0)+excluded.unread",
    )?
    .execute(params![account, chat, preview(msg), msg.ts, unread])?;
    // La cronologia arriva dal più recente: la copia può essere già qui, da sola.
    let copies: Vec<(String, bool)> = c
        .prepare_cached("SELECT id, better FROM copies WHERE account=?1 AND chat=?2 AND parent=?3")?
        .query_map([account, chat, &msg.id], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (id, better) in copies {
        fold_stored(c, account, chat, &id, &msg.id, better)?;
    }
    Ok(())
}

/// Una foto in HD arriva due volte, prima normale e poi grande: come sul telefono diventa un messaggio solo, con la copia migliore.
/// Falso se il primo messaggio qui non c'è: allora la copia si mostra da sola.
fn fold(c: &Connection, account: &str, chat: &str, copy: &Msg, parent: &str, better: bool) -> rusqlite::Result<bool> {
    let found = c
        .prepare_cached("SELECT file<>'' FROM messages WHERE account=?1 AND chat=?2 AND id=?3 AND loose=0")?
        .query_row([account, chat, parent], |r| r.get::<_, bool>(0))
        .optional()?;
    let Some(downloaded) = found else { return Ok(false) };
    // Un file vecchio già scaricato si tiene: quello grande potrebbe non essere più sui server.
    let recent = copy.ts > jiff::Timestamp::now().as_second() - 86_400;
    if better && (!copy.file.is_empty() || !downloaded || recent) {
        c.prepare_cached(
            "UPDATE messages SET raw=?4, file=CASE WHEN ?5<>'' THEN ?5 ELSE file END, text=CASE WHEN text='' THEN ?6 ELSE text END
             WHERE account=?1 AND chat=?2 AND id=?3 AND deleted=0 AND once=0",
        )?
        .execute(params![account, chat, parent, copy.raw, copy.file, copy.text])?;
    }
    Ok(true)
}

/// Come `fold`, per una copia che è già in archivio come messaggio a sé. Reazioni, stella e risposte passano al primo.
fn fold_stored(c: &Connection, account: &str, chat: &str, id: &str, parent: &str, better: bool) -> rusqlite::Result<bool> {
    if id == parent {
        return Ok(false);
    }
    let copy = c
        .prepare_cached("SELECT ts, text, file, raw, starred FROM messages WHERE account=?1 AND chat=?2 AND id=?3 AND loose=0")?
        .query_row([account, chat, id], |r| {
            Ok(Msg { ts: r.get(0)?, text: r.get(1)?, file: r.get(2)?, raw: r.get(3)?, starred: r.get(4)?, ..Default::default() })
        })
        .optional()?;
    let Some(copy) = copy else { return Ok(false) };
    if !fold(c, account, chat, &copy, parent, better)? {
        return Ok(false);
    }
    c.execute("UPDATE messages SET starred=MAX(starred,?4) WHERE account=?1 AND chat=?2 AND id=?3", params![account, chat, parent, copy.starred])?;
    c.execute("UPDATE messages SET quote_id=?4 WHERE account=?1 AND chat=?2 AND quote_id=?3", [account, chat, id, parent])?;
    c.execute("UPDATE OR IGNORE reactions SET msg=?4 WHERE account=?1 AND chat=?2 AND msg=?3", [account, chat, id, parent])?;
    for (table, column) in [("messages", "id"), ("reactions", "msg"), ("receipts", "msg")] {
        c.execute(&format!("DELETE FROM {table} WHERE account=?1 AND chat=?2 AND {column}=?3"), [account, chat, id])?;
    }
    refresh_preview(c, account, chat)?;
    Ok(true)
}

/// Il messaggio che si vede, se `id` è una sua copia.
pub fn whole(c: &Connection, account: &str, chat: &str, id: &str) -> String {
    let seen = "SELECT parent FROM copies p WHERE account=?1 AND chat=?2 AND id=?3
                AND NOT EXISTS (SELECT 1 FROM messages m WHERE m.account=p.account AND m.chat=p.chat AND m.id=p.id)";
    c.prepare_cached(seen).and_then(|mut s| s.query_row([account, chat, id], |r| r.get(0))).unwrap_or_else(|_| id.into())
}

/// Messaggio trovato cercando media: finisce nelle raccolte ma non nella conversazione, che altrimenti avrebbe dei buchi.
pub fn put_loose(c: &Connection, account: &str, chat: &str, msg: &Msg) -> rusqlite::Result<()> {
    c.prepare_cached(
        "INSERT OR IGNORE INTO messages(account,chat,id,ts,from_me,sender,text,kind,status,file,loose)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,1)",
    )?
    .execute(params![account, chat, msg.id, msg.ts, msg.from_me, msg.sender, msg.text, msg.kind as i64, msg.status, msg.file])?;
    Ok(())
}

pub fn put_role(c: &Connection, account: &str, chat: &str, role: i64, parent: &str) -> rusqlite::Result<()> {
    c.prepare_cached("UPDATE chats SET role=?3, parent=?4 WHERE account=?1 AND id=?2")?.execute(params![account, chat, role, parent])?;
    Ok(())
}

fn preview(msg: &Msg) -> String {
    let text: String = msg.summary().chars().take(90).collect();
    if msg.from_me { tf!("Tu: {text}", "You: {text}") } else { text }
}

/// Ricalcola l'anteprima dopo una modifica o un'eliminazione.
fn refresh_preview(c: &Connection, account: &str, chat: &str) -> rusqlite::Result<()> {
    let last = c
        .query_row(
            "SELECT text, kind, deleted, from_me, once FROM messages WHERE account=?1 AND chat=?2 AND loose=0 ORDER BY ts DESC, id DESC LIMIT 1",
            [account, chat],
            |r| {
                Ok(Msg {
                    text: r.get(0)?,
                    kind: Kind::from_db(r.get(1)?),
                    deleted: r.get(2)?,
                    from_me: r.get(3)?,
                    once: r.get(4)?,
                    ..Default::default()
                })
            },
        )
        .optional()?;
    let text = last.as_ref().map(preview).unwrap_or_default();
    c.execute("UPDATE chats SET preview=?3 WHERE account=?1 AND id=?2", [account, chat, &text])?;
    Ok(())
}

pub fn put_receipt(c: &Connection, account: &str, chat: &str, msg: &str, reader: &str, ts: i64) -> rusqlite::Result<()> {
    c.prepare_cached("INSERT OR IGNORE INTO receipts VALUES(?1,?2,?3,?4,?5)")?.execute(params![account, chat, msg, reader, ts])?;
    Ok(())
}

pub fn edit(c: &Connection, account: &str, chat: &str, id: &str, text: &str) -> rusqlite::Result<()> {
    c.execute(
        "UPDATE messages SET text=?4, edited=1 WHERE account=?1 AND chat=?2 AND id=?3 AND deleted=0",
        [account, chat, id, text],
    )?;
    refresh_preview(c, account, chat)
}

/// Eliminato per tutti: del contenuto non si conserva nulla.
pub fn mark_deleted(c: &Connection, account: &str, chat: &str, id: &str) -> rusqlite::Result<()> {
    c.execute(
        "UPDATE messages SET deleted=1, text='', kind=0, file='', raw=x'', quote_text='', quote_id=''
         WHERE account=?1 AND chat=?2 AND id=?3",
        [account, chat, id],
    )?;
    c.execute("DELETE FROM reactions WHERE account=?1 AND chat=?2 AND msg=?3", [account, chat, id])?;
    refresh_preview(c, account, chat)
}

fn reactors(c: &Connection, account: &str, chat: &str, msg: &str) -> rusqlite::Result<Vec<(String, String, i64)>> {
    c.prepare_cached("SELECT sender, emoji, people FROM reactions WHERE account=?1 AND chat=?2 AND msg=?3")?
        .query_map([account, chat, msg], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect()
}

pub fn own_reaction(c: &Connection, account: &str, chat: &str, msg: &str) -> rusqlite::Result<Option<String>> {
    Ok(reactors(c, account, chat, msg)?.into_iter().find(|(who, ..)| who == ME).map(|(_, emoji, _)| emoji))
}

/// Tutte le reazioni di un messaggio, come le manda Telegram: qualche nome, e quante sono per emoji.
/// Senza totali restano quelli di prima. Restituisce chi degli altri ha appena reagito, e con che cosa.
pub fn set_reactions(
    c: &Connection,
    account: &str,
    chat: &str,
    msg: &str,
    people: &[(String, String)],
    totals: Option<&[(String, i64)]>,
) -> rusqlite::Result<Vec<(String, String)>> {
    let before = reactors(c, account, chat, msg)?;
    let mut now: Vec<(String, String)> = Vec::new();
    for (who, emoji) in people {
        if !now.iter().any(|(w, _)| w == who) {
            now.push((who.clone(), emoji.clone()));
        }
    }
    let mut left: Vec<(String, i64)> = totals.map(<[_]>::to_vec).unwrap_or_default();
    if totals.is_none() {
        for (_, emoji, people) in &before {
            match left.iter_mut().find(|(e, _)| e == emoji) {
                Some((_, count)) => *count += people,
                None => left.push((emoji.clone(), *people)),
            }
        }
    }
    let mut add = c.prepare_cached("INSERT OR REPLACE INTO reactions(account,chat,msg,sender,emoji,people) VALUES(?1,?2,?3,?4,?5,?6)")?;
    c.prepare_cached("DELETE FROM reactions WHERE account=?1 AND chat=?2 AND msg=?3")?.execute([account, chat, msg])?;
    for (who, emoji) in &now {
        add.execute(params![account, chat, msg, who, emoji, 1])?;
    }
    for (emoji, count) in left {
        let rest = count - now.iter().filter(|(_, e)| *e == emoji).count() as i64;
        if rest > 0 {
            add.execute(params![account, chat, msg, format!("{CROWD}{emoji}"), emoji, rest])?;
        }
    }
    now.retain(|(who, emoji)| who != ME && !before.iter().any(|(w, e, _)| w == who && e == emoji));
    Ok(now)
}

/// Una reazione per persona; un'emoji vuota la toglie. Vero se prima non c'era.
pub fn react(c: &Connection, account: &str, chat: &str, msg: &str, sender: &str, emoji: &str) -> rusqlite::Result<bool> {
    let known = reactors(c, account, chat, msg)?.iter().any(|(w, e, _)| w == sender && e == emoji);
    if emoji.is_empty() {
        c.execute("DELETE FROM reactions WHERE account=?1 AND chat=?2 AND msg=?3 AND sender=?4", [account, chat, msg, sender])?;
    } else {
        c.execute("INSERT OR REPLACE INTO reactions(account,chat,msg,sender,emoji) VALUES(?1,?2,?3,?4,?5)", [account, chat, msg, sender, emoji])?;
    }
    Ok(!known && !emoji.is_empty())
}

/// Quanti messaggi si possono fissare in una chat.
const PINS: i64 = 25;

pub fn pin_message(c: &Connection, account: &str, chat: &str, msg: &str, at: Option<u64>) -> rusqlite::Result<()> {
    let Some(at) = at else {
        return c.execute("DELETE FROM pins WHERE account=?1 AND chat=?2 AND msg=?3", [account, chat, msg]).map(drop);
    };
    c.execute("INSERT OR REPLACE INTO pins VALUES(?1,?2,?3,?4)", params![account, chat, msg, at as i64])?;
    c.execute(
        "DELETE FROM pins WHERE account=?1 AND chat=?2 AND msg NOT IN (SELECT msg FROM pins WHERE account=?1 AND chat=?2 ORDER BY at DESC, msg DESC LIMIT ?3)",
        params![account, chat, PINS],
    )
    .map(drop)
}

/// "+39∙∙∙∙∙∙12": WhatsApp lo manda al posto del nome di chi non è in rubrica.
fn masked(name: &str) -> bool {
    name.starts_with('+') && name.contains(['∙', '•'])
}

pub fn canonical(c: &Connection, account: &str, id: &str) -> String {
    if !id.ends_with("@lid") {
        return id.into();
    }
    c.prepare_cached("SELECT phone FROM aliases WHERE account=?1 AND lid=?2")
        .and_then(|mut s| s.query_row([account, id], |r| r.get(0)))
        .unwrap_or_else(|_| id.into())
}

pub fn link_people(c: &Connection, account: &str, pairs: &[(String, String)]) -> rusqlite::Result<()> {
    let mut news = 0;
    for (lid, phone) in pairs {
        news += c
            .prepare_cached("INSERT INTO aliases VALUES(?1,?2,?3) ON CONFLICT DO UPDATE SET phone=excluded.phone WHERE phone<>excluded.phone")?
            .execute([account, lid, phone])?;
    }
    if news == 0 {
        return Ok(());
    }
    let mut touched = Vec::new();
    {
        let mut stmt = c.prepare("SELECT c.id, a.phone FROM chats c JOIN aliases a ON a.account=c.account AND a.lid=c.id WHERE c.account=?1")?;
        for row in stmt.query_map([account], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
            touched.push(row?);
        }
    }
    for (lid, phone) in &touched {
        let moved = c.execute("UPDATE OR IGNORE chats SET id=?3 WHERE account=?1 AND id=?2", [account, lid, phone])?;
        if moved == 0 {
            c.execute(
                "UPDATE chats SET title=COALESCE(NULLIF(chats.title,''), o.title), ts=MAX(chats.ts, o.ts),
                   unread=CASE WHEN chats.unread<0 OR o.unread<0 THEN MIN(chats.unread, o.unread) ELSE chats.unread+o.unread END,
                   draft=COALESCE(NULLIF(chats.draft,''), o.draft), pinned=MAX(chats.pinned, o.pinned),
                   archived=MIN(chats.archived, o.archived), muted_until=CASE WHEN chats.muted_until=0 THEN o.muted_until ELSE chats.muted_until END
                 FROM chats o WHERE o.account=?1 AND o.id=?2 AND chats.account=?1 AND chats.id=?3",
                [account, lid, phone],
            )?;
            c.execute("DELETE FROM chats WHERE account=?1 AND id=?2", [account, lid])?;
        }
        for table in ["messages", "reactions", "poll_options", "poll_votes", "queue", "copies"] {
            c.execute(&format!("UPDATE OR IGNORE {table} SET chat=?3 WHERE account=?1 AND chat=?2"), [account, lid, phone])?;
            c.execute(&format!("DELETE FROM {table} WHERE account=?1 AND chat=?2"), [account, lid])?;
        }
        refresh_preview(c, account, phone)?;
    }
    for (table, column) in [("messages", "sender"), ("messages", "quote_sender"), ("reactions", "sender"), ("poll_votes", "voter"), ("receipts", "reader")] {
        c.execute(
            &format!(
                "UPDATE OR IGNORE {table} SET {column}=(SELECT phone FROM aliases a WHERE a.account=?1 AND a.lid={column})
                 WHERE account=?1 AND {column} IN (SELECT lid FROM aliases WHERE account=?1)"
            ),
            [account],
        )?;
    }
    c.execute(
        "INSERT INTO names SELECT n.account, a.phone, n.name, n.rank FROM names n JOIN aliases a ON a.account=n.account AND a.lid=n.id WHERE n.account=?1
         ON CONFLICT DO UPDATE SET name=excluded.name, rank=excluded.rank WHERE excluded.rank>names.rank",
        [account],
    )?;
    c.execute("DELETE FROM names WHERE account=?1 AND id IN (SELECT lid FROM aliases WHERE account=?1)", [account])?;
    Ok(())
}

/// Chi è stato citato: arriva come identificativo, si mostra il nome.
fn person(c: &Connection, account: &str, id: String) -> String {
    if !id.contains('@') {
        return id;
    }
    let id = canonical(c, account, &id);
    let mine = c
        .prepare_cached("SELECT 1 FROM settings WHERE key='me '||?1 AND value=?2")
        .and_then(|mut s| s.exists([account, &id]))
        .unwrap_or(false);
    if mine {
        return t!("Tu", "You").into();
    }
    c.prepare_cached("SELECT name FROM names WHERE account=?1 AND id=?2")
        .and_then(|mut s| s.query_row([account, &id], |r| r.get(0)))
        .unwrap_or_else(|_| fallback_title(&id))
}

/// Le anteprime sono salvate nella lingua di quando sono arrivate: qui le parole di Piuma passano a quella scelta ora.
fn in_language(text: String, english: bool) -> String {
    const WORDS: [(&str, &str); 10] = [
        ("Foto", "Photo"), ("Messaggio vocale", "Voice message"), ("Documento", "Document"), ("Contatto", "Contact"),
        ("Posizione", "Location"), ("Sondaggio", "Poll"), ("Messaggio eliminato", "Deleted message"),
        ("Foto da vedere una volta", "Photo, view once"), ("Video da vedere una volta", "Video, view once"),
        ("Messaggio vocale da vedere una volta", "Voice message, view once"),
    ];
    let (old_me, me) = if english { ("Tu: ", "You: ") } else { ("You: ", "Tu: ") };
    let (start, rest) = match text.strip_prefix(old_me) {
        Some(rest) => (me, rest),
        None => text.strip_prefix(me).map_or(("", text.as_str()), |rest| (me, rest)),
    };
    for (it, en) in WORDS {
        let (old, new) = if english { (it, en) } else { (en, it) };
        if let Some(tail) = rest.strip_prefix(old).filter(|tail| tail.is_empty() || tail.starts_with(": ")) {
            return format!("{start}{new}{tail}");
        }
    }
    format!("{start}{rest}")
}

/// Nei testi le menzioni arrivano come "@" e un numero: al suo posto si mostra il nome.
fn with_names(c: &Connection, account: &str, text: String) -> String {
    let mut out = String::new();
    let mut rest = text.as_str();
    while let Some(at) = rest.find('@') {
        let tail = &rest[at + 1..];
        let digits = tail.len() - tail.trim_start_matches(|ch: char| ch.is_ascii_digit()).len();
        out.push_str(&rest[..=at]);
        let user = &tail[..digits];
        let name = if digits < 7 {
            None
        } else {
            ["lid", "s.whatsapp.net"].iter().find_map(|server| {
                let id = canonical(c, account, &format!("{user}@{server}"));
                c.prepare_cached("SELECT name FROM names WHERE account=?1 AND id=?2")
                    .and_then(|mut s| s.query_row([account, &id], |r| r.get::<_, String>(0)))
                    .ok()
            })
        };
        out.push_str(name.as_deref().unwrap_or(user));
        rest = &tail[digits..];
    }
    if out.is_empty() {
        return text;
    }
    out.push_str(rest);
    out
}

/// Registra una chat; valori assenti non cancellano quelli già noti.
pub fn put_chat(
    c: &Connection,
    account: &str,
    id: &str,
    title: Option<&str>,
    ts: i64,
    unread: Option<i64>,
) -> rusqlite::Result<()> {
    let title = title.filter(|title| id.ends_with("@g.us") || !masked(title));
    c.prepare_cached(
        "INSERT INTO chats(account,id,title,ts,unread) VALUES(?1,?2,COALESCE(?3,''),?4,COALESCE(?5,0))
         ON CONFLICT DO UPDATE SET title=COALESCE(NULLIF(?3,''),title), ts=MAX(ts,?4), unread=COALESCE(?5,unread)",
    )?
    .execute(params![account, id, title, ts, unread])?;
    Ok(())
}

/// Una chat visitata diventa una chat vera: ci si è entrati, o si è scritto.
pub fn settle(c: &Connection, account: &str, id: &str) -> rusqlite::Result<()> {
    c.prepare_cached("UPDATE chats SET visiting=0 WHERE account=?1 AND id=?2 AND visiting=1")?.execute([account, id]).map(drop)
}

pub fn put_name(c: &Connection, account: &str, id: &str, name: &str, rank: i64) -> rusqlite::Result<()> {
    if name.trim().is_empty() || masked(name.trim()) {
        return Ok(());
    }
    c.prepare_cached(
        "INSERT INTO names VALUES(?1,?2,?3,?4)
         ON CONFLICT DO UPDATE SET name=excluded.name, rank=excluded.rank WHERE excluded.rank>=rank",
    )?
    .execute(params![account, id, name.trim(), rank])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn le_anteprime_seguono_la_lingua() {
        let to = |text: &str, english| in_language(text.into(), english);
        assert_eq!(to("Tu: Foto: al mare", true), "You: Photo: al mare");
        assert_eq!(to("You: Voice message", false), "Tu: Messaggio vocale");
        assert_eq!(to("Fotografia bella", true), "Fotografia bella");
        assert_eq!(to("Tu: ciao", false), "Tu: ciao");
    }

    #[test]
    fn una_chat_visitata_non_entra_nell_elenco() {
        let store = Store::in_memory().unwrap();
        let account = store.add_account(Network::Telegram).unwrap().id;
        let msg = Msg { id: "1".into(), ts: 10, text: "ciao".into(), ..Default::default() };
        store.put_message(&account, "7", &msg, true).unwrap();
        store.visit(&account, "7", "Vera", role::PLAIN).unwrap();
        store.visit(&account, "-100", "Canale", role::TELEGRAM_CHANNEL).unwrap();
        store.put_message(&account, "-100", &msg, false).unwrap();
        let listed = |search: &str| store.chats(None, search, Section::Chats, 10).unwrap().into_iter().map(|c| c.id).collect::<Vec<_>>();
        assert_eq!((listed(""), listed("canale")), (vec!["7".to_string()], vec![]));
        assert!(store.chat(&account, "-100").unwrap().visiting && !store.chat(&account, "7").unwrap().visiting);
        // Al riavvio se ne va solo la visita, con i suoi messaggi.
        let folder = std::env::temp_dir().join(format!("piuma-prova-visite-{}.db", std::process::id()));
        store.db().execute("VACUUM INTO ?1", [folder.to_string_lossy()]).unwrap();
        let again = Store::open(&folder).unwrap();
        assert!(again.chat(&account, "-100").is_none() && again.messages(&account, "-100", 9).unwrap().is_empty());
        assert_eq!(again.messages(&account, "7", 9).unwrap().len(), 1);
        drop(again);
        for end in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{end}", folder.display()));
        }
        store.batch(|c| settle(c, &account, "-100")).unwrap();
        assert_eq!(listed("canale"), ["-100"]);
    }

    #[test]
    fn codice_anonimo_e_numero_sono_la_stessa_persona() {
        let store = Store::in_memory().unwrap();
        let account = store.add_account(Network::WhatsApp).unwrap().id;
        let (lid, phone) = ("777000777@lid", "39333@s.whatsapp.net");
        let msg = |id: &str, ts, text: &str, sender: &str| Msg { id: id.into(), ts, text: text.into(), sender: sender.into(), ..Default::default() };
        store.batch(|c| put_chat(c, &account, lid, Some("+39∙∙∙∙∙∙33"), 1, None)).unwrap();
        store.put_message(&account, lid, &msg("a", 20, "nuovo", lid), true).unwrap();
        store.put_message(&account, phone, &msg("b", 10, "vecchio", phone), true).unwrap();
        store.put_message(&account, "g@g.us", &msg("c", 5, "ciao @777000777 e @12", lid), true).unwrap();
        store.put_name(&account, lid, "Soprannome", 1).unwrap();
        store.put_name(&account, phone, "+39∙∙∙∙∙∙33", 2).unwrap();
        store.link_people(&account, &[(lid.into(), phone.into())]).unwrap();
        let chats = store.chats(None, "", Section::Chats, 10).unwrap();
        assert_eq!(chats.len(), 2, "una sola chat per persona, più il gruppo");
        assert_eq!((chats[0].id.as_str(), chats[0].title.as_str(), chats[0].preview.as_str(), chats[0].unread), (phone, "Soprannome", "nuovo", 2));
        assert_eq!(store.messages(&account, phone, 10).unwrap().len(), 2);
        let group = &store.messages(&account, "g@g.us", 10).unwrap()[0];
        assert_eq!((group.sender_name.as_str(), group.text.as_str()), ("Soprannome", "ciao @Soprannome e @12"));
        assert_eq!(store.canonical(&account, lid), phone);
    }


    #[test]
    fn i_media_trovati_dopo_non_bucano_la_conversazione() {
        let store = Store::in_memory().unwrap();
        let account = store.add_account(Network::Telegram).unwrap().id;
        let photo = |id: &str, ts, once| Msg { id: id.into(), ts, kind: Kind::Image, once, ..Default::default() };
        store.put_message(&account, "7", &Msg { id: "9".into(), ts: 90, text: "vedi https://example.com".into(), ..Default::default() }, false).unwrap();
        store.put_message(&account, "7", &photo("8", 80, once::SEALED), false).unwrap();
        store.batch(|c| put_loose(c, &account, "7", &photo("1", 10, 0))).unwrap();
        let ids = |list: Vec<Msg>| list.into_iter().map(|m| m.id).collect::<Vec<_>>();
        assert_eq!(ids(store.messages(&account, "7", 50).unwrap()), ["8", "9"]);
        assert_eq!(ids(store.shelf(&account, "7", Shelf::Media, 50).unwrap()), ["1"], "mai le foto da vedere una volta");
        assert_eq!(ids(store.shelf(&account, "7", Shelf::Links, 50).unwrap()), ["9"]);
        // Quando la cronologia arriva fin lì, il messaggio entra nella conversazione.
        store.put_message(&account, "7", &photo("1", 10, 0), false).unwrap();
        assert_eq!(ids(store.messages(&account, "7", 50).unwrap()), ["1", "8", "9"]);
    }

    #[test]
    fn la_community_non_e_una_chat_ma_da_il_nome_ai_suoi_gruppi() {
        let store = Store::in_memory().unwrap();
        let account = store.add_account(Network::WhatsApp).unwrap().id;
        store
            .batch(|c| {
                put_name(c, &account, "c@g.us", "Quartiere", 2)?;
                put_chat(c, &account, "c@g.us", Some("Quartiere"), 5, None)?;
                put_role(c, &account, "c@g.us", role::COMMUNITY, "")?;
                put_chat(c, &account, "a@g.us", Some("Avvisi"), 5, None)?;
                put_role(c, &account, "a@g.us", role::ANNOUNCEMENTS, "c@g.us")?;
                put_chat(c, &account, "muto@g.us", Some("Mai usato"), 0, None)
            })
            .unwrap();
        let chats = store.chats(None, "", Section::Chats, 50).unwrap();
        assert_eq!(chats.iter().map(|c| c.title.as_str()).collect::<Vec<_>>(), ["Avvisi"]);
        assert_eq!(chats[0].community, "Quartiere");
        assert_eq!(store.chats(None, "quartiere", Section::Chats, 50).unwrap().len(), 1);
        assert!(store.chat(&account, "muto@g.us").is_some());
    }


    fn msg(id: &str, ts: i64, text: &str) -> Msg {
        Msg { id: id.into(), ts, sender: CHAT.into(), text: text.into(), ..Default::default() }
    }

    fn store() -> Store {
        let s = Store::in_memory().unwrap();
        s.add_account(Network::WhatsApp).unwrap();
        s
    }

    const CHAT: &str = "39111@s.whatsapp.net";

    #[test]
    fn stesso_messaggio_due_volte_non_si_duplica() {
        let s = store();
        s.put_message("wa-1", CHAT, &msg("A", 10, "ciao"), true).unwrap();
        s.put_message("wa-1", CHAT, &msg("A", 10, "ciao"), true).unwrap();
        assert_eq!(s.messages("wa-1", CHAT, 10).unwrap().len(), 1);
        assert_eq!(s.chats(None, "", Section::Chats, 10).unwrap()[0].unread, 1);
    }

    #[test]
    fn un_messaggio_vecchio_non_cambia_l_anteprima() {
        let s = store();
        s.put_message("wa-1", CHAT, &msg("B", 20, "nuovo"), true).unwrap();
        s.put_message("wa-1", CHAT, &msg("A", 10, "vecchio"), false).unwrap();
        let chat = &s.chats(None, "", Section::Chats, 10).unwrap()[0];
        assert_eq!((chat.preview.as_str(), chat.ts), ("nuovo", 20));
        let ids: Vec<_> = s.messages("wa-1", CHAT, 10).unwrap().into_iter().map(|m| m.id).collect();
        assert_eq!(ids, ["A", "B"]);
    }

    #[test]
    fn ognuno_ha_letto_fino_a_un_punto() {
        let s = store();
        for (id, ts) in [("A", 10), ("B", 20)] {
            s.put_message("wa-1", "1@g.us", &Msg { from_me: true, ..msg(id, ts, "x") }, false).unwrap();
        }
        s.batch(|c| {
            put_receipt(c, "wa-1", "1@g.us", "A", "anna", 11)?;
            put_receipt(c, "wa-1", "1@g.us", "B", "anna", 21)?;
            put_receipt(c, "wa-1", "1@g.us", "A", "luca", 12)
        })
        .unwrap();
        let mut found: Vec<_> = s.readers("wa-1", "1@g.us").unwrap().into_iter().map(|r| (r.id, r.msg, r.ts)).collect();
        found.sort();
        assert_eq!(found, [("anna".into(), "B".into(), 21), ("luca".into(), "A".into(), 12)]);
        assert_eq!(s.read_by("wa-1", "1@g.us", "A"), 2);
        let times = s.read_times("wa-1", "1@g.us", 0).unwrap();
        assert_eq!(times["A"].iter().map(|r| r.1).collect::<Vec<_>>(), [11, 12]);
        assert_eq!(s.read_times("wa-1", "1@g.us", 15).unwrap().len(), 1, "solo i messaggi a schermo");
    }

    #[test]
    fn l_ora_di_lettura_si_chiede_solo_se_manca() {
        let s = store();
        let mine = |id: &str, ts, status| Msg { from_me: true, status, ..msg(id, ts, "x") };
        s.put_message("wa-1", "7", &mine("A", 10, delivery::READ), false).unwrap();
        s.put_message("wa-1", "7", &mine("B", 20, delivery::DELIVERED), false).unwrap();
        assert_eq!(s.last_read("wa-1", "7").as_deref(), Some("A"));
        s.batch(|c| put_receipt(c, "wa-1", "7", "A", "7", 12)).unwrap();
        assert_eq!(s.last_read("wa-1", "7"), None);
        assert_eq!(s.read_times("wa-1", "7", 0).unwrap()["A"][0].1, 12);
    }

    #[test]
    fn negli_avvisi_le_menzioni_hanno_un_nome() {
        let s = store();
        s.put_name("wa-1", "391234567890@s.whatsapp.net", "Anna Rossi", 2).unwrap();
        s.put_name("wa-1", "123456789012345@lid", "Bruno", 2).unwrap();
        assert_eq!(s.readable("wa-1", "@391234567890 e @123456789012345, ci siete?"), "@Anna Rossi e @Bruno, ci siete?");
        assert_eq!(s.readable("wa-1", "scrivi a info@esempio.it"), "scrivi a info@esempio.it");
    }

    #[test]
    fn il_nome_in_rubrica_vince() {
        let s = store();
        s.put_message("wa-1", CHAT, &msg("A", 10, "x"), false).unwrap();
        assert_eq!(s.chats(None, "", Section::Chats, 10).unwrap()[0].title, "+39111");
        s.put_name("wa-1", CHAT, "Anna Rossi", 2).unwrap();
        s.put_name("wa-1", CHAT, "annina", 1).unwrap();
        assert_eq!(s.chats(None, "", Section::Chats, 10).unwrap()[0].title, "Anna Rossi");
        assert_eq!(s.chats(None, "rossi", Section::Chats, 10).unwrap().len(), 1);
        assert_eq!(s.chats(None, "bianchi", Section::Chats, 10).unwrap().len(), 0);
    }

    #[test]
    fn una_foto_in_hd_resta_un_messaggio_solo() {
        let now = jiff::Timestamp::now().as_second();
        let small = |ts| Msg { kind: Kind::Image, raw: b"piccola".to_vec(), text: "mare".into(), ..msg("A", ts, "") };
        let large = |ts| Msg { kind: Kind::Image, raw: b"grande".to_vec(), copy_of: Some(("A".into(), true)), ..msg("B", ts, "") };
        // Dal vivo: prima la piccola, già scaricata, poi la grande.
        let s = store();
        s.put_message("wa-1", CHAT, &small(now), true).unwrap();
        s.set_file("wa-1", CHAT, "A", "/a.jpg").unwrap();
        s.put_message("wa-1", CHAT, &large(now + 1), true).unwrap();
        let all = s.messages("wa-1", CHAT, 10).unwrap();
        assert_eq!((all.len(), all[0].id.as_str(), all[0].file.as_str()), (1, "A", "/a.jpg"));
        assert_eq!(s.raw("wa-1", CHAT, "A").unwrap(), b"grande");
        assert_eq!(s.chats(None, "", Section::Chats, 10).unwrap()[0].unread, 1);
        assert_eq!(whole(&s.db(), "wa-1", CHAT, "B"), "A");
        // Dalla cronologia, dal più recente: la grande arriva da sola e poi trova la sua piccola.
        let s = store();
        s.put_message("wa-1", CHAT, &large(20), false).unwrap();
        assert_eq!(whole(&s.db(), "wa-1", CHAT, "B"), "B");
        s.react("wa-1", CHAT, "B", "39111", "👍").unwrap();
        s.put_message("wa-1", CHAT, &small(19), false).unwrap();
        let all = s.messages("wa-1", CHAT, 10).unwrap();
        assert_eq!((all.len(), all[0].id.as_str(), all[0].reactions.len()), (1, "A", 1));
        assert_eq!(s.raw("wa-1", CHAT, "A").unwrap(), b"grande");
    }

    #[test]
    fn le_foto_doppie_di_prima_si_uniscono_senza_perdere_i_file() {
        let s = store();
        let photo = |id: &str, ts, raw: &[u8]| Msg { kind: Kind::Image, raw: raw.to_vec(), ..msg(id, ts, "") };
        for (id, ts, raw) in [("A", 10, "a"), ("A2", 11, "A"), ("B", 20, "b"), ("B2", 21, "B"), ("C", 30, "c")] {
            s.put_message("wa-1", CHAT, &photo(id, ts, raw.as_bytes()), false).unwrap();
        }
        s.set_file("wa-1", CHAT, "A", "/a.jpg").unwrap();
        s.set_file("wa-1", CHAT, "B", "/b.jpg").unwrap();
        s.set_file("wa-1", CHAT, "B2", "/b2.jpg").unwrap();
        let read = |raw: &[u8]| raw[0].is_ascii_uppercase().then(|| ((raw[0] as char).to_string(), true, raw.to_vec()));
        assert_eq!(s.merge_copies("wa-1", read).unwrap(), 2);
        let found: Vec<_> = s.messages("wa-1", CHAT, 10).unwrap().into_iter().map(|m| (m.id, m.file)).collect();
        // Di A la grande non era scaricata: resta la piccola. Di B c'era, e la sostituisce.
        assert_eq!(found, [("A".into(), "/a.jpg".into()), ("B".into(), "/b2.jpg".into()), ("C".to_string(), String::new())]);
        assert_eq!(s.raw("wa-1", CHAT, "A").unwrap(), b"a");
        assert_eq!(s.merge_copies("wa-1", read).unwrap(), 0);
    }

    #[test]
    fn da_leggere_tiene_anche_la_chat_aperta() {
        let s = store();
        for (chat, unread) in [("1@g.us", true), ("2@g.us", false), ("3@g.us", false)] {
            s.put_message("wa-1", chat, &msg("A", 10, "x"), unread).unwrap();
        }
        let ids = |open| s.unread_chats(None, Section::Chats, 10, open).unwrap().into_iter().map(|c| c.id).collect::<Vec<_>>();
        assert_eq!(ids(None), ["1@g.us"]);
        let mut with_open = ids(Some(("wa-1", "2@g.us")));
        with_open.sort();
        assert_eq!(with_open, ["1@g.us", "2@g.us"]);
        assert_eq!(s.chats(None, "", Section::Chats, 10).unwrap().len(), 3);
    }

    #[test]
    fn account_separati_e_casella_unica() {
        let s = store();
        let second = s.add_account(Network::WhatsApp).unwrap();
        assert_eq!(second.id, "wa-2");
        s.put_message("wa-1", CHAT, &msg("A", 10, "uno"), false).unwrap();
        s.put_message("wa-2", CHAT, &msg("A", 20, "due"), false).unwrap();
        assert_eq!(s.chats(None, "", Section::Chats, 10).unwrap().len(), 2);
        assert_eq!(s.chats(Some("wa-1"), "", Section::Chats, 10).unwrap()[0].preview, "uno");
        assert_eq!(s.messages("wa-2", CHAT, 10).unwrap()[0].text, "due");
    }

    #[test]
    fn eliminare_per_tutti_cancella_il_contenuto() {
        let s = store();
        let mut m = msg("A", 10, "segreto");
        m.raw = vec![1, 2, 3];
        s.put_message("wa-1", CHAT, &m, true).unwrap();
        s.react("wa-1", CHAT, "A", "x", "❤").unwrap();
        s.mark_deleted("wa-1", CHAT, "A").unwrap();
        // Un nuovo arrivo dello stesso messaggio non lo fa ricomparire.
        s.put_message("wa-1", CHAT, &msg("A", 10, "segreto"), true).unwrap();
        let m = &s.messages("wa-1", CHAT, 10).unwrap()[0];
        assert!(m.deleted && m.text.is_empty() && m.reactions.is_empty());
        assert_eq!(s.raw("wa-1", CHAT, "A"), None);
        assert_eq!(s.chat("wa-1", CHAT).unwrap().preview, "Messaggio eliminato");
    }

    #[test]
    fn un_messaggio_da_vedere_una_volta_non_lascia_tracce() {
        let s = store();
        let mut m = msg("A", 10, "didascalia");
        (m.kind, m.once, m.raw) = (Kind::Image, once::SEALED, vec![1, 2, 3]);
        s.put_message("wa-1", CHAT, &m, true).unwrap();
        assert_eq!(s.chat("wa-1", CHAT).unwrap().preview, "Foto da vedere una volta");
        s.spend("wa-1", CHAT, "A").unwrap();
        // Neppure se il telefono lo rimanda.
        s.put_message("wa-1", CHAT, &m, true).unwrap();
        assert_eq!(s.raw("wa-1", CHAT, "A"), None);
        assert_eq!(s.message("wa-1", CHAT, "A").unwrap().once, once::SPENT);
    }

    #[test]
    fn lo_stato_di_invio_non_torna_indietro() {
        let s = store();
        let mut m = msg("A", 10, "x");
        m.from_me = true;
        s.put_message("wa-1", CHAT, &m, false).unwrap();
        s.advance_status("wa-1", CHAT, "A", delivery::READ).unwrap();
        s.advance_status("wa-1", CHAT, "A", delivery::DELIVERED).unwrap();
        s.fail("wa-1", CHAT, "A").unwrap();
        assert_eq!(s.message("wa-1", CHAT, "A").unwrap().status, delivery::READ);
    }

    #[test]
    fn di_ogni_reazione_si_sa_chi_l_ha_messa() {
        let s = store();
        s.put_message("tg-1", CHAT, &msg("P", 10, "Quando?"), false).unwrap();
        s.put_name("tg-1", "11", "Anna", 1).unwrap();
        let pair = |who: &str, emoji: &str| (who.to_string(), emoji.to_string());
        let set = |people: &[(String, String)], totals: Option<&[(String, i64)]>| {
            let mut new = Vec::new();
            s.batch(|c| { new = set_reactions(c, "tg-1", CHAT, "P", people, totals)?; Ok(()) }).unwrap();
            new
        };
        let read = || s.messages("tg-1", CHAT, 10).unwrap()[0].reactions.clone();
        // Cinque cuori, ma Telegram dice il nome di due persone: di una Piuma non sa ancora il nome.
        let totals = [("❤".to_string(), 5), ("👍".to_string(), 1)];
        let people = [pair("11", "❤"), pair("12", "❤"), pair(ME, "👍")];
        assert_eq!(set(&people, Some(&totals)), [pair("11", "❤"), pair("12", "❤")]);
        let found = read();
        assert_eq!((found[0].count, found[0].who.clone(), found[0].unnamed()), (5, vec!["Anna".to_string()], 4));
        assert!(found[1].mine && found[1].unnamed() == 0);
        // Lo stesso elenco un'altra volta non è una novità; un'emoji cambiata sì.
        assert!(set(&people, Some(&totals)).is_empty());
        assert_eq!(set(&[pair("11", "👍")], Some(&[("👍".to_string(), 1)])), [pair("11", "👍")]);
        // Senza totali si aggiungono solo i nomi.
        set(&[], Some(&totals));
        set(&[pair("11", "❤")], None);
        assert_eq!((read()[0].count, read()[0].who.len()), (5, 1));
        set(&[], Some(&[]));
        assert!(read().is_empty());
        // Chi non è in rubrica su WhatsApp ha comunque il suo numero.
        s.react("tg-1", CHAT, "P", "39333@s.whatsapp.net", "❤").unwrap();
        assert_eq!(read()[0].who, ["+39333"]);
        assert!(!s.db().unchecked_transaction().and_then(|t| react(&t, "tg-1", CHAT, "P", "39333@s.whatsapp.net", "❤")).unwrap());
    }

    #[test]
    fn una_reazione_e_un_voto_per_persona() {
        let s = store();
        let mut m = msg("P", 10, "Quando?");
        m.kind = Kind::Poll;
        m.poll = ["Lun", "Mar"].map(|name| PollOption { name: name.into(), ..Default::default() }).to_vec();
        s.put_message("wa-1", CHAT, &m, false).unwrap();
        s.react("wa-1", CHAT, "P", ME, "👍").unwrap();
        s.react("wa-1", CHAT, "P", ME, "❤").unwrap();
        s.vote("wa-1", CHAT, "P", ME, &["Lun".into()]).unwrap();
        s.vote("wa-1", CHAT, "P", ME, &["Mar".into()]).unwrap();
        s.vote("wa-1", CHAT, "P", "altro", &["Mar".into()]).unwrap();
        let m = &s.messages("wa-1", CHAT, 10).unwrap()[0];
        assert_eq!(m.reactions, [Reaction { emoji: "❤".into(), count: 1, mine: true, who: vec![] }]);
        assert_eq!(m.poll.iter().map(|o| (o.votes, o.mine)).collect::<Vec<_>>(), [(0, false), (2, true)]);
        // Un voto si legge con il nome di chi l'ha dato; se il nome non si conosce, con il numero.
        s.put_name("wa-1", "altro", "Anna Rossi", 1).unwrap();
        s.vote("wa-1", CHAT, "P", "393331234567@s.whatsapp.net", &["Lun".into()]).unwrap();
        let m = s.message("wa-1", CHAT, "P").map(|_| s.poll_options("wa-1", CHAT, "P")).unwrap();
        assert_eq!(m.iter().map(|o| o.who.join(", ")).collect::<Vec<_>>(), ["+393331234567", "Anna Rossi"]);
    }

    #[test]
    fn in_alto_ci_stanno_piu_di_tre_chat() {
        let s = store();
        let all: Vec<String> = (0..12).map(|n| format!("{n}@g.us")).collect();
        for (n, id) in all.iter().enumerate() {
            s.put_message("wa-1", id, &msg("A", n as i64, "x"), true).unwrap();
        }
        for id in &all[..9] {
            s.set_pinned("wa-1", id, true).unwrap();
        }
        let pinned: Vec<_> = s.chats(None, "", Section::Chats, 100).unwrap().into_iter().filter(|c| c.pinned).map(|c| c.id).collect();
        assert_eq!(pinned, all[..9]);
    }

    #[test]
    fn fissate_archiviate_e_non_lette() {
        let s = store();
        for (n, id) in ["1@g.us", "2@g.us", "3@g.us"].into_iter().enumerate() {
            s.put_message("wa-1", id, &msg("A", n as i64, "x"), true).unwrap();
        }
        s.set_pinned("wa-1", "1@g.us", true).unwrap();
        s.set_archived("wa-1", "3@g.us", true).unwrap();
        let ids = |section| s.chats(None, "", section, 10).unwrap().into_iter().map(|c| c.id).collect::<Vec<_>>();
        assert_eq!(ids(Section::Chats), ["1@g.us", "2@g.us"]);
        assert_eq!(ids(Section::Archived), ["3@g.us"]);
        assert_eq!(s.unread_messages("wa-1", "2@g.us").unwrap().len(), 1);
        s.set_unread("wa-1", "2@g.us", 0).unwrap();
        assert!(s.unread_messages("wa-1", "2@g.us").unwrap().is_empty());
    }

    #[test]
    fn un_archivio_della_prima_versione_si_aggiorna() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(SCHEMA).unwrap();
        conn.execute_batch(
            "INSERT INTO accounts VALUES('wa-1','wa','WhatsApp 1');
             INSERT INTO chats(account,id,ts) VALUES('wa-1','39111@s.whatsapp.net',5);
             INSERT INTO messages VALUES('wa-1','39111@s.whatsapp.net','A',5,0,'x','ciao');",
        )
        .unwrap();
        let s = Store::init(conn).unwrap();
        assert_eq!(s.messages("wa-1", CHAT, 10).unwrap()[0].text, "ciao");
    }

    #[test]
    fn telegram_conferme_ed_eliminazioni() {
        let store = Store::in_memory().unwrap();
        let msg = |id: &str| Msg { id: id.into(), ts: 1, from_me: true, status: delivery::SENT, text: "ciao".into(), ..Default::default() };
        for chat in ["7", "-1009"] {
            for id in ["0000000001", "0000000002"] {
                store.put_message("t", chat, &msg(id), false).unwrap();
            }
        }
        store.read_up_to("t", "7", "0000000001").unwrap();
        let status = |chat: &str, id: &str| store.message("t", chat, id).map(|m| m.status);
        assert_eq!(status("7", "0000000001"), Some(delivery::READ));
        assert_eq!(status("7", "0000000002"), Some(delivery::SENT));
        // Lo stesso numero in un canale è un altro messaggio.
        store.forget_ids("t", None, &["0000000002".into()]).unwrap();
        assert_eq!(status("7", "0000000002"), None);
        assert!(status("-1009", "0000000002").is_some());
        store.forget_ids("t", Some("-1009"), &["0000000002".into()]).unwrap();
        assert_eq!(status("-1009", "0000000002"), None);
    }

    #[test]
    fn dal_numero_si_risale_al_codice_anonimo() {
        let s = Store::in_memory().unwrap();
        s.link_people("wa-1", &[("77@lid".into(), "39333@s.whatsapp.net".into())]).unwrap();
        assert_eq!(s.anonymous("wa-1", "39333@s.whatsapp.net").as_deref(), Some("77@lid"));
        assert_eq!(s.anonymous("wa-2", "39333@s.whatsapp.net"), None);
    }
}
