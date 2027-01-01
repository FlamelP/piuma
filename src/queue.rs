//! I messaggi da inviare. Stanno sul disco finché non risultano partiti: senza rete aspettano, e partono da soli
//! quando torna. Ogni tentativo usa lo stesso numero, così chi riceve non ne vede mai due.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use rusqlite::{Connection, params};

use crate::actions::{Action, kind_of};
use crate::hub::{Hub, Notice, Status};
use crate::store::{self, Kind, ME, Msg, Store, delivery, once};

/// Oltre un giorno un messaggio può non avere più senso: si ferma, e decide la persona.
const LIFE: i64 = 24 * 3600;
/// Su Tacitus un messaggio può dover aspettare che l'altra persona si colleghi.
const PATIENT_LIFE: i64 = 7 * 24 * 3600;
const AGAIN: i64 = 30;
/// Tentativi falliti con la rete che funziona.
const TRIES: i64 = 3;
/// Invii senza conferma prima di arrendersi, e secondi di attesa per ciascuno.
const UNHEARD: i64 = 6;
const HEARING: i64 = 30;

/// Consegnato alla rete, ma il server non l'ha ancora confermato.
const HANDED: i64 = 1;
/// Riparte solo se lo chiede la persona.
const STOPPED: i64 = 2;

/// Un errore che si ripeterebbe uguale: inutile riprovare da soli.
#[derive(Debug)]
pub struct Refused(pub String);

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Refused {}

pub struct Letter {
    pub chat: String,
    pub id: String,
    pub action: Action,
    born: i64,
    due: i64,
    tries: i64,
    state: i64,
}

pub enum Carried {
    /// Il server ha risposto: è partito.
    Sent,
    /// Consegnato alla rete: la conferma arriva a parte.
    Handed,
    /// Chi lo riceve ora non si raggiunge: aspetta, senza fermare le altre chat.
    Later,
}

/// Chi sa inviare su una rete.
pub trait Carrier: Send + Sync + 'static {
    fn carry(&self, letter: &Letter) -> impl Future<Output = Result<Carried>> + Send;
}

fn now() -> i64 {
    jiff::Timestamp::now().as_second()
}

fn telegram(account: &str) -> bool {
    account.starts_with("tg")
}

pub fn tacitus(account: &str) -> bool {
    account.starts_with("tc")
}

/// I messaggi finiscono in coda e compaiono subito nella chat. Restituisce le azioni che non la riguardano.
pub fn accept(hub: &Hub, account: &str, action: Action) -> Option<Action> {
    match put(&hub.store, account, &action) {
        Ok(Some(_)) => {
            hub.changed();
            hub.ring();
            None
        }
        Ok(None) => Some(action),
        Err(e) => {
            hub.notify(Notice::Failed(tf!("Messaggio non inviato: {e:#}", "Message not sent: {e:#}")));
            None
        }
    }
}

/// Come `accept`, per chi vuole sapere il numero del messaggio.
pub fn send(hub: &Hub, account: &str, action: &Action) -> Result<String> {
    let id = put(&hub.store, account, action)?.context(t!("non è un messaggio", "not a message"))?;
    hub.changed();
    hub.ring();
    Ok(id)
}

/// Il numero del messaggio, oppure niente se l'azione non riguarda la coda.
fn put(store: &Store, account: &str, action: &Action) -> Result<Option<String>> {
    Ok(Some(match action {
        Action::Retry { chat, id } => {
            retry(store, account, chat, id)?;
            id.clone()
        }
        // Un messaggio mai partito esiste solo qui.
        Action::DeleteForMe { chat, id } if store.message(account, chat, id).is_some_and(|m| m.from_me && m.status <= delivery::PENDING) => {
            store.forget_message(account, chat, id)?;
            id.clone()
        }
        _ => {
            let Some((chat, mut msg, quote)) = sketch(store, account, action) else { return Ok(None) };
            msg.id = if telegram(account) {
                format!("{PLACE}{}", jiff::Timestamp::now().as_nanosecond())
            } else if tacitus(account) {
                crate::tacitus::number_for(action)
            } else {
                let me = store.setting(&format!("me {account}")).and_then(|me| me.parse().ok());
                whatsapp_rust::wacore::request::RequestUtils::message_id_at(me.as_ref(), now() as u64)
            };
            (msg.ts, msg.from_me, msg.sender, msg.status) = (now(), true, ME.into(), delivery::PENDING);
            if let Some(original) = quote.and_then(|id| store.message(account, &chat, &id)) {
                msg.quote_text = original.summary();
                msg.quote_sender = if original.from_me { ME.into() } else { original.sender };
                msg.quote_id = original.id;
            }
            let packed = serde_json::to_string(action)?;
            store.batch(|c| {
                store::put_message(c, account, &chat, &msg, false)?;
                enqueue(c, account, &chat, &msg.id, &packed)
            })?;
            msg.id
        }
    }))
}

/// Il posto provvisorio di un messaggio di Telegram, finché il server non gli dà il suo numero.
const PLACE: &str = "in-attesa-";

/// Il numero con cui Telegram riconosce lo stesso messaggio inviato due volte.
pub fn seal(id: &str) -> Option<i64> {
    id.strip_prefix(PLACE)?.parse::<i128>().ok().map(|n| n as i64)
}

fn enqueue(c: &Connection, account: &str, chat: &str, id: &str, action: &str) -> rusqlite::Result<()> {
    c.execute(
        "INSERT OR REPLACE INTO queue(account, chat, msg, action, born) VALUES(?1,?2,?3,?4,?5)",
        params![account, chat, id, action, now()],
    )
    .map(drop)
}

/// Come si vede il messaggio mentre aspetta. `None` se l'azione non è un messaggio.
fn sketch(store: &Store, account: &str, action: &Action) -> Option<(String, Msg, Option<String>)> {
    let file = |path: &std::path::Path| path.to_string_lossy().into_owned();
    let whatsapp = !telegram(account);
    Some(match action {
        Action::Text { chat, text, quote, .. } => (chat.clone(), Msg { text: text.clone(), ..Default::default() }, quote.clone()),
        Action::File { once: true, chat, path, quote, .. } => {
            // Come sul telefono: chi lo invia non può riaprirlo.
            (chat.clone(), Msg { kind: kind_at(path), once: once::SPENT, ..Default::default() }, quote.clone())
        }
        Action::File { chat, path, caption, as_document, quote, .. } => {
            let moving = whatsapp && path.extension().is_some_and(|e| e.eq_ignore_ascii_case("gif"));
            let kind = if *as_document { Kind::Document } else if moving { Kind::Gif } else { kind_at(path) };
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let text = if caption.is_empty() && kind == Kind::Document { name } else { caption.clone() };
            (chat.clone(), Msg { text, kind, file: file(path), ..Default::default() }, quote.clone())
        }
        Action::Voice { chat, path, seconds, .. } => {
            let text = format!("{}:{:02}", seconds / 60, seconds % 60);
            (chat.clone(), Msg { text, kind: Kind::Voice, file: file(path), ..Default::default() }, None)
        }
        Action::Sticker { chat, file, quote, .. } if whatsapp => (chat.clone(), Msg { kind: Kind::Sticker, file: file.clone(), ..Default::default() }, quote.clone()),
        Action::NewSticker { chat, path, quote, .. } if whatsapp => (chat.clone(), Msg { kind: Kind::Sticker, file: file(path), ..Default::default() }, quote.clone()),
        Action::Contact { chat, id } if whatsapp => (chat.clone(), Msg { text: store.name(account, id), kind: Kind::Contact, ..Default::default() }, None),
        _ => return None,
    })
}

fn kind_at(path: &std::path::Path) -> Kind {
    kind_of(&path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default())
}

/// Rimette in coda un messaggio fermo, come se fosse stato scritto adesso.
fn retry(store: &Store, account: &str, chat: &str, id: &str) -> Result<()> {
    let msg = store.message(account, chat, id).context(t!("messaggio non trovato", "message not found"))?;
    if msg.status != delivery::FAILED {
        return Ok(());
    }
    let queued = letters(store, account)?.into_iter().find(|l| l.chat == chat && l.id == id);
    let action = match &queued {
        Some(letter) => serde_json::to_string(&letter.action)?,
        None => serde_json::to_string(&rebuild(store, account, chat, &msg)?)?,
    };
    store.batch(|c| {
        // Un file caricato tempo fa può non esserci più sui server: si carica di nuovo.
        let again = queued.is_some() && msg.kind.has_file();
        c.execute(
            "UPDATE messages SET status=0, ts=?4, raw=CASE WHEN ?5 THEN x'' ELSE raw END WHERE account=?1 AND chat=?2 AND id=?3",
            params![account, chat, id, now(), again],
        )?;
        enqueue(c, account, chat, id, &action)
    })
}

/// Per i messaggi fermi da prima che ci fosse la coda, e per quelli inoltrati.
fn rebuild(store: &Store, account: &str, chat: &str, msg: &Msg) -> Result<Action> {
    let (chat, quote) = (chat.to_string(), (!msg.quote_id.is_empty()).then(|| msg.quote_id.clone()));
    let path = std::path::PathBuf::from(&msg.file);
    // WhatsApp conserva il messaggio già pronto, di qualunque tipo sia.
    if msg.kind == Kind::Text || !telegram(account) && store.raw(account, &chat, &msg.id).is_some() {
        return Ok(Action::Text { chat, text: msg.text.clone(), quote, mentions: Vec::new(), card: None });
    }
    if !path.is_file() || matches!(msg.kind, Kind::Voice | Kind::Sticker) {
        anyhow::bail!(t!("il contenuto non c'è più: scrivilo di nuovo", "its content is gone: write it again"));
    }
    let as_document = msg.kind == Kind::Document;
    let caption = if as_document { String::new() } else { msg.text.clone() };
    Ok(Action::File { chat, path, caption, as_document, once: false, quote, mentions: Vec::new() })
}

fn letters(store: &Store, account: &str) -> Result<Vec<Letter>> {
    let mut found = Vec::new();
    store.batch(|c| {
        // Partiti, oppure eliminati mentre aspettavano.
        c.prepare_cached(
            "DELETE FROM queue WHERE account=?1 AND NOT EXISTS
             (SELECT 1 FROM messages m WHERE m.account=queue.account AND m.chat=queue.chat AND m.id=queue.msg AND m.status<=0)",
        )?
        .execute([account])?;
        let mut stmt = c.prepare_cached("SELECT chat, msg, action, born, due, tries, state FROM queue WHERE account=?1 ORDER BY seq")?;
        let rows = stmt.query_map([account], |r| {
            let row: (String, String, String, i64, i64, i64, i64) = (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?);
            Ok(row)
        })?;
        for row in rows {
            let (chat, id, action, born, due, tries, state) = row?;
            match serde_json::from_str(&action) {
                Ok(action) => found.push(Letter { chat, id, action, born, due, tries, state }),
                Err(e) => eprintln!("coda: messaggio illeggibile: {e}"),
            }
        }
        Ok(())
    })?;
    Ok(found)
}

/// Un file grande non deve far aspettare i testi: viaggiano su due file separate.
fn heavy(action: &Action) -> bool {
    matches!(action, Action::File { .. } | Action::Voice { .. } | Action::NewSticker { .. })
}

/// Se nel frattempo è stato eliminato, non parte.
pub fn wanted(store: &Store, account: &str, letter: &Letter) -> bool {
    store.message(account, &letter.chat, &letter.id).is_some_and(|m| m.status == delivery::PENDING)
}

fn note(store: &Store, account: &str, letter: &Letter, due: i64, tries: i64, state: i64) -> Result<()> {
    store.run(
        "UPDATE queue SET due=?4, tries=?5, state=?6 WHERE account=?1 AND chat=?2 AND msg=?3 AND state<2",
        params![account, letter.chat, letter.id, due, tries, state],
    )
}

fn stop(hub: &Hub, account: &str, letter: &Letter, why: &str) {
    let stopped = note(&hub.store, account, letter, 0, 0, STOPPED).and_then(|()| hub.store.fail(account, &letter.chat, &letter.id));
    hub.save(account, stopped);
    hub.notify(Notice::Failed(tf!("Messaggio non inviato: {why}", "Message not sent: {why}")));
}

/// Il collegamento è tornato: si riparte senza finire le attese.
pub fn renew(hub: &Hub, account: &str) {
    hub.save(account, hub.store.run("UPDATE queue SET due=0 WHERE account=?1", [account]));
    hub.ring();
}

/// WhatsApp ha ricevuto il messaggio, oppure l'ha rifiutato.
pub fn heard(hub: &Hub, account: &str, id: &str, error: Option<&str>) {
    let letter = letters(&hub.store, account).unwrap_or_default().into_iter().find(|l| l.id == id);
    let Some(letter) = letter else { return };
    match error {
        None => hub.save(account, hub.store.advance_status(account, &letter.chat, id, delivery::SENT)),
        Some(code) => stop(hub, account, &letter, &tf!("WhatsApp l'ha rifiutato (errore {code})", "WhatsApp rejected it (error {code})")),
    }
}

/// Svuota la coda di un account finché resta acceso, nell'ordine in cui i messaggi sono stati scritti.
pub async fn run<C: Carrier>(hub: Arc<Hub>, account: String, carrier: Arc<C>, bulky: bool) {
    let mut bell = hub.bell();
    loop {
        bell.mark_unchanged();
        let pause = round(&hub, &account, carrier.as_ref(), bulky).await;
        tokio::select! {
            rung = bell.changed() => if rung.is_err() { return },
            _ = tokio::time::sleep(pause) => {}
        }
    }
}

/// Un giro della coda. Dice fra quanto conviene riguardarla.
async fn round<C: Carrier>(hub: &Hub, account: &str, carrier: &C, bulky: bool) -> Duration {
    let mut pause = 60;
    let mut held = std::collections::HashSet::new();
    let life = if tacitus(account) { PATIENT_LIFE } else { LIFE };
    let online = || matches!(hub.status(account), Some(Status::Online));
    let found = letters(&hub.store, account).unwrap_or_else(|e| {
        eprintln!("coda: {e:#}");
        Vec::new()
    });
    for letter in found.iter().filter(|l| l.state != STOPPED && heavy(&l.action) == bulky) {
        if now() - letter.born > life {
            stop(hub, account, letter, t!("è rimasto in attesa troppo a lungo", "it waited too long"));
            continue;
        }
        if held.contains(&letter.chat) {
            continue;
        }
        if !online() {
            break;
        }
        if letter.due > now() {
            pause = pause.min(letter.due - now());
            // Uno già consegnato non trattiene quelli dopo; uno che deve ancora partire sì, per non cambiare l'ordine.
            if letter.state == HANDED { continue } else { break }
        }
        if letter.state == HANDED && letter.tries >= UNHEARD {
            stop(hub, account, letter, t!("il server non ha risposto", "the server didn't answer"));
            continue;
        }
        if !wanted(&hub.store, account, letter) {
            continue;
        }
        match carrier.carry(letter).await {
            Ok(Carried::Sent) => hub.changed(),
            Ok(Carried::Handed) => {
                pause = pause.min(HEARING);
                hub.save(account, note(&hub.store, account, letter, now() + HEARING, letter.tries + 1, HANDED));
            }
            Ok(Carried::Later) => {
                pause = pause.min(AGAIN);
                held.insert(&letter.chat);
            }
            // La rete è caduta durante l'invio: il tentativo non conta.
            Err(e) if !online() => {
                eprintln!("coda: {e:#}");
                break;
            }
            Err(e) => {
                let tries = letter.tries + 1;
                if e.is::<Refused>() || tries >= TRIES {
                    stop(hub, account, letter, &format!("{e:#}"));
                    continue;
                }
                eprintln!("coda, tentativo {tries}: {e:#}");
                let wait = 5 * 3i64.pow(tries as u32 - 1);
                hub.save(account, note(&hub.store, account, letter, now() + wait, tries, letter.state));
                pause = pause.min(wait);
                break;
            }
        }
    }
    Duration::from_secs(pause.max(1) as u64)
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    const CHAT: &str = "391@s.whatsapp.net";

    fn hub(account: &str) -> Arc<Hub> {
        let hub = Hub::new(Store::in_memory().unwrap(), std::env::temp_dir(), Default::default());
        hub.set_status(account, Status::Online);
        hub
    }

    fn write(hub: &Hub, account: &str, text: &str) {
        let action = Action::Text { chat: CHAT.into(), text: text.into(), quote: None, mentions: Vec::new(), card: None };
        assert!(accept(hub, account, action).is_none());
    }

    fn states(hub: &Hub, account: &str) -> Vec<(String, i64)> {
        hub.store.messages(account, CHAT, 20).unwrap().into_iter().map(|m| (m.text, m.status)).collect()
    }

    /// Una rete finta: registra che cosa parte e risponde come le si dice.
    struct Line {
        sent: Mutex<Vec<String>>,
        answer: fn() -> Result<Carried>,
    }

    impl Line {
        fn new(answer: fn() -> Result<Carried>) -> Self {
            Self { sent: Mutex::default(), answer }
        }

        fn ids(&self) -> Vec<String> {
            self.sent.lock().unwrap().clone()
        }
    }

    impl Carrier for Line {
        async fn carry(&self, letter: &Letter) -> Result<Carried> {
            self.sent.lock().unwrap().push(letter.id.clone());
            (self.answer)()
        }
    }

    fn hurry(hub: &Hub) {
        hub.store.run("UPDATE queue SET due=0", []).unwrap();
    }

    #[tokio::test]
    async fn senza_rete_aspetta_e_poi_parte_una_volta_sola() {
        let hub = hub("wa-1");
        hub.set_status("wa-1", Status::Connecting);
        write(&hub, "wa-1", "uno");
        write(&hub, "wa-1", "due");
        let line = Line::new(|| Ok(Carried::Handed));
        round(&hub, "wa-1", &line, false).await;
        assert!(line.ids().is_empty());
        assert!(states(&hub, "wa-1").iter().all(|(_, s)| *s == delivery::PENDING));

        hub.set_status("wa-1", Status::Online);
        round(&hub, "wa-1", &line, false).await;
        round(&hub, "wa-1", &line, false).await;
        let ids = line.ids();
        assert_eq!(ids.len(), 2, "in attesa della conferma non si rimanda");
        // Senza conferma si riprova, con lo stesso numero.
        hurry(&hub);
        round(&hub, "wa-1", &line, false).await;
        assert_eq!(line.ids()[2..], ids[..]);
        for id in &ids {
            heard(&hub, "wa-1", id, None);
        }
        hurry(&hub);
        round(&hub, "wa-1", &line, false).await;
        assert_eq!(line.ids().len(), 4);
        assert!(states(&hub, "wa-1").iter().all(|(_, s)| *s == delivery::SENT));
        assert!(letters(&hub.store, "wa-1").unwrap().is_empty());
    }

    #[tokio::test]
    async fn dopo_tre_errori_si_ferma_e_riparte_a_richiesta() {
        let hub = hub("wa-1");
        write(&hub, "wa-1", "uno");
        let broken = Line::new(|| anyhow::bail!("guasto"));
        for _ in 0..5 {
            round(&hub, "wa-1", &broken, false).await;
            hurry(&hub);
        }
        assert_eq!(broken.ids().len(), 3);
        assert_eq!(states(&hub, "wa-1")[0].1, delivery::FAILED);
        let id = broken.ids()[0].clone();
        accept(&hub, "wa-1", Action::Retry { chat: CHAT.into(), id: id.clone() });
        assert_eq!(states(&hub, "wa-1")[0].1, delivery::PENDING);
        let line = Line::new(|| Ok(Carried::Handed));
        round(&hub, "wa-1", &line, false).await;
        assert_eq!(line.ids(), [id]);
    }

    #[tokio::test]
    async fn un_rifiuto_non_si_ripete_e_non_ferma_gli_altri() {
        let hub = hub("tg-1");
        write(&hub, "tg-1", "uno");
        write(&hub, "tg-1", "due");
        let line = Line::new(|| Err(Refused("vietato".into()).into()));
        round(&hub, "tg-1", &line, false).await;
        hurry(&hub);
        round(&hub, "tg-1", &line, false).await;
        assert_eq!(line.ids().len(), 2);
        let numbers: Vec<_> = line.ids().iter().map(|id| seal(id).unwrap()).collect();
        assert_ne!(numbers[0], numbers[1]);
    }

    #[tokio::test]
    async fn chi_lo_elimina_mentre_aspetta_non_lo_invia() {
        let hub = hub("wa-1");
        write(&hub, "wa-1", "ci ho ripensato");
        let id = letters(&hub.store, "wa-1").unwrap()[0].id.clone();
        assert!(accept(&hub, "wa-1", Action::DeleteForMe { chat: CHAT.into(), id }).is_none());
        let line = Line::new(|| Ok(Carried::Handed));
        round(&hub, "wa-1", &line, false).await;
        assert!(line.ids().is_empty() && states(&hub, "wa-1").is_empty());
    }

    #[tokio::test]
    async fn un_messaggio_di_ieri_non_parte_da_solo() {
        let hub = hub("wa-1");
        write(&hub, "wa-1", "vecchio");
        hub.store.run("UPDATE queue SET born=born-100000", []).unwrap();
        let line = Line::new(|| Ok(Carried::Handed));
        round(&hub, "wa-1", &line, false).await;
        assert!(line.ids().is_empty());
        assert_eq!(states(&hub, "wa-1")[0].1, delivery::FAILED);
    }

    #[test]
    fn la_coda_resta_dopo_un_riavvio() {
        let path = std::env::temp_dir().join(format!("piuma-coda-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        {
            let hub = Hub::new(Store::open(&path).unwrap(), std::env::temp_dir(), Default::default());
            write(&hub, "wa-1", "in coda");
            // Uno in attesa fuori dalla coda, come quelli inoltrati, risulta non inviato.
            let lost = Msg { id: "x".into(), ts: 1, from_me: true, text: "perso".into(), status: delivery::PENDING, ..Default::default() };
            hub.store.put_message("wa-1", CHAT, &lost, false).unwrap();
        }
        let hub = Hub::new(Store::open(&path).unwrap(), std::env::temp_dir(), Default::default());
        assert_eq!(states(&hub, "wa-1"), [("perso".into(), delivery::FAILED), ("in coda".into(), delivery::PENDING)]);
        assert_eq!(letters(&hub.store, "wa-1").unwrap().len(), 1);
        // Un messaggio fermo da prima della coda si può riprovare lo stesso.
        accept(&hub, "wa-1", Action::Retry { chat: CHAT.into(), id: "x".into() });
        assert_eq!(letters(&hub.store, "wa-1").unwrap().len(), 2);
        let _ = std::fs::remove_file(&path);
    }
}
