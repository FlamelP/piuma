//! Avvisi su Windows e Linux.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::hub::Hub;

static ACTIVE: AtomicBool = AtomicBool::new(false);

pub fn open_settings() {}

/// Qui la finestra non si nasconde: si chiude o si riduce.
pub fn unhide() {}

pub fn denied() -> bool {
    false
}

/// Piuma è il programma in uso in questo momento: lo dice la finestra.
pub fn active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

pub fn set_active(on: bool) {
    ACTIVE.store(on, Ordering::Relaxed);
}

pub fn relabel() {}

pub struct Alert<'a> {
    pub account: &'a str,
    pub chat: &'a str,
    pub id: &'a str,
    pub title: &'a str,
    pub sender: &'a str,
    pub text: &'a str,
    /// Una reazione a un proprio messaggio, non un messaggio.
    pub reaction: bool,
}

/// Si accorge di ciò che scrive un'AI collegata: una bozza o una trascrizione.
pub fn start(hub: &Arc<Hub>) {
    let hub = hub.clone();
    std::thread::spawn(move || {
        let mut version = hub.store.data_version();
        loop {
            std::thread::sleep(Duration::from_secs(1));
            let now = hub.store.data_version();
            if std::mem::replace(&mut version, now) != now {
                hub.changed();
            }
        }
    });
}

pub fn opened(_account: &str, _chat: &str) {}

pub fn message(hub: &Hub, alert: Alert) {
    let hidden = hub.store.setting("notify_text").as_deref() == Some("0");
    let text = match (hidden, alert.sender) {
        (true, _) if alert.reaction => t!("Nuova reazione", "New reaction").to_string(),
        (true, _) => t!("Nuovo messaggio", "New message").to_string(),
        (false, "") => alert.text.to_string(),
        (false, sender) => format!("{sender}: {}", alert.text),
    };
    post(hub, alert.title, &text);
}

/// `here`: si può rispondere da Piuma. Se è già in un'altra chiamata, solo dal telefono.
pub fn call(hub: &Hub, from: &str, here: bool) {
    if hub.store.setting("notifications").as_deref() == Some("0") {
        return;
    }
    let text = if here { from.to_string() } else { tf!("{from}. Rispondi dal telefono.", "{from}. Answer on your phone.") };
    post(hub, t!("Chiamata in arrivo", "Incoming call"), &text);
}

pub fn call_over() {}

fn post(hub: &Hub, title: &str, text: &str) {
    let mut note = notify_rust::Notification::new();
    let short: String = text.chars().take(400).collect();
    // Sui sistemi che leggono l'HTML negli avvisi, un messaggio non deve poterne contenere.
    let short = if cfg!(windows) { short } else { short.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;") };
    note.appname("Piuma").summary(title).body(&short);
    if cfg!(target_os = "linux") {
        note.icon("piuma");
    }
    if hub.store.setting("notify_sound").as_deref() != Some("0") {
        note.sound_name(if cfg!(windows) { "Default" } else { "message-new-instant" });
    }
    // Il servizio degli avvisi può essere lento: non deve fermare i messaggi.
    std::thread::spawn(move || {
        if let Err(e) = note.show() {
            eprintln!("avviso non mostrato: {e}");
        }
    });
}
