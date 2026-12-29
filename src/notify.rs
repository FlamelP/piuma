//! Notifiche di macOS a nome di Piuma: un clic apre la chat, e si può rispondere da lì.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use block2::{DynBlock, RcBlock};
use objc2::rc::Retained;
use objc2::runtime::{Bool, NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{AnyThread, DefinedClass, MainThreadMarker, define_class, msg_send};
use objc2_app_kit::{NSApplication, NSRunningApplication, NSWindowCollectionBehavior};
use objc2_foundation::{NSArray, NSBundle, NSError, NSSet, NSString, NSURL};
use objc2_user_notifications::*;

use crate::actions::{self, Action};
use crate::hub::{Hub, Notice};

const MESSAGE: &str = "messaggio";
const REPLY: &str = "rispondi";
const READ: &str = "letto";

/// Il Mac ha detto di no: lo si scrive nelle impostazioni.
static DENIED: AtomicBool = AtomicBool::new(false);
static READY: AtomicBool = AtomicBool::new(false);
/// Notifiche ancora a schermo, per account e chat: si tolgono quando la chat è letta.
static SHOWN: Mutex<Option<HashMap<(String, String), Vec<String>>>> = Mutex::new(None);
/// Le reazioni non lasciano niente da leggere: i loro avvisi si tolgono quando si apre la chat.
static REACTED: Mutex<Option<HashMap<(String, String), Vec<String>>>> = Mutex::new(None);

/// Apre la pagina giusta delle Impostazioni di Sistema.
pub fn open_settings() {
    let page = "x-apple.systempreferences:com.apple.Notifications-Settings.extension?id=app.piuma.desktop";
    if let Ok(mut child) = std::process::Command::new("/usr/bin/open").arg(page).spawn() {
        std::thread::spawn(move || child.wait());
    }
}

/// Chiede di nuovo com'è il permesso: può essere cambiato nelle Impostazioni.
fn check_permission() {
    let answer = RcBlock::new(|settings: std::ptr::NonNull<UNNotificationSettings>| {
        // SAFETY: il sistema passa sempre un oggetto valido.
        let status = unsafe { settings.as_ref() }.authorizationStatus();
        DENIED.store(status == UNAuthorizationStatus::Denied, Ordering::Relaxed);
        READY.store(status == UNAuthorizationStatus::Authorized || status == UNAuthorizationStatus::Provisional, Ordering::Relaxed);
    });
    UNUserNotificationCenter::currentNotificationCenter().getNotificationSettingsWithCompletionHandler(&answer);
}

pub fn denied() -> bool {
    DENIED.load(Ordering::Relaxed)
}

/// Piuma è il programma in uso in questo momento.
pub fn active() -> bool {
    NSRunningApplication::currentApplication().isActive()
}

/// Nasconde la finestra senza chiudere il programma: i messaggi continuano ad arrivare.
pub fn hide() {
    if let Some(main) = MainThreadMarker::new() {
        NSApplication::sharedApplication(main).hide(None);
    }
}

/// Riporta a schermo le finestre nascoste, senza togliere il posto all'app in uso.
pub fn unhide() {
    dispatch2::DispatchQueue::main().exec_async(|| {
        if let Some(main) = MainThreadMarker::new() {
            let app = NSApplication::sharedApplication(main);
            if app.isHidden() {
                app.unhideWithoutActivation();
            }
        }
    });
}

/// La finestra con questo titolo si vede da ogni Scrivania. Sopra un'altra app a schermo intero il Mac non la fa
/// passare: lì la chiamata si vede dalla notifica.
pub fn everywhere(title: &str) {
    let Some(main) = MainThreadMarker::new() else { return };
    let wanted = NSWindowCollectionBehavior::CanJoinAllSpaces | NSWindowCollectionBehavior::FullScreenAuxiliary;
    for window in NSApplication::sharedApplication(main).windows() {
        if window.collectionBehavior() != wanted && window.title().to_string() == title {
            window.setCollectionBehavior(wanted);
            // La scelta vale da quando la finestra viene messa a schermo.
            window.orderFrontRegardless();
        }
    }
}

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

define_class!(
    // SAFETY: NSObject non pone vincoli a chi lo estende, e la classe non implementa Drop.
    #[unsafe(super(NSObject))]
    #[ivars = Arc<Hub>]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl UNUserNotificationCenterDelegate for Delegate {
        #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
        fn answered(&self, _center: &UNUserNotificationCenter, response: &UNNotificationResponse, done: &DynBlock<dyn Fn()>) {
            let hub = self.ivars();
            let id = response.notification().request().identifier().to_string();
            if let Some((account, chat)) = origin(&id) {
                match response.actionIdentifier().to_string().as_str() {
                    REPLY => {
                        let typed = response.downcast_ref::<UNTextInputNotificationResponse>().map(|r| r.userText().to_string());
                        let text = typed.unwrap_or_default().trim().to_string();
                        if !text.is_empty() {
                            hub.act(&account, Action::Text { chat: chat.clone(), text, quote: None, mentions: Vec::new(), card: None });
                            read(hub, &account, chat);
                        }
                    }
                    READ => read(hub, &account, chat),
                    _ => hub.notify(Notice::Open { account, chat }),
                }
            }
            done.call(());
        }

        // Senza questo, con Piuma davanti il Mac non mostra niente. Le chiamate hanno già il loro riquadro.
        #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
        fn arrived(&self, _center: &UNUserNotificationCenter, notification: &UNNotification, done: &DynBlock<dyn Fn(UNNotificationPresentationOptions)>) {
            type Show = UNNotificationPresentationOptions;
            let message = origin(&notification.request().identifier().to_string()).is_some();
            done.call((if message { Show::Banner | Show::List | Show::Sound } else { Show::empty() },));
        }
    }
);

fn read(hub: &Hub, account: &str, chat: String) {
    if hub.store.chat(account, &chat).is_none_or(|c| hub.store.sends_receipts(c.network)) {
        hub.act(account, Action::Read { chat });
    } else {
        hub.save(account, hub.store.set_unread(account, &chat, 0));
    }
}

/// L'identificativo porta con sé account e chat.
fn identifier(account: &str, chat: &str, id: &str) -> String {
    format!("{account}\n{chat}\n{id}")
}

fn origin(id: &str) -> Option<(String, String)> {
    let mut parts = id.split('\n');
    let found = (parts.next()?.to_string(), parts.next()?.to_string());
    (!found.0.is_empty() && !found.1.is_empty()).then_some(found)
}

/// I pulsanti degli avvisi, nella lingua scelta.
fn buttons(center: &UNUserNotificationCenter) {
    let s = NSString::from_str;
    let reply = UNTextInputNotificationAction::actionWithIdentifier_title_options_textInputButtonTitle_textInputPlaceholder(
        &s(REPLY), &s(t!("Rispondi", "Reply")), UNNotificationActionOptions::empty(), &s(t!("Invia", "Send")), &s(t!("Messaggio", "Message")),
    );
    let seen = UNNotificationAction::actionWithIdentifier_title_options(&s(READ), &s(t!("Segna come letta", "Mark as read")), UNNotificationActionOptions::empty());
    let actions = NSArray::from_retained_slice(&[Retained::into_super(reply), seen]);
    let category = UNNotificationCategory::categoryWithIdentifier_actions_intentIdentifiers_options(
        &s(MESSAGE), &actions, &NSArray::new(), UNNotificationCategoryOptions::empty(),
    );
    center.setNotificationCategories(&NSSet::from_retained_slice(&[category]));
}

/// Dopo un cambio di lingua.
pub fn relabel() {
    if active() {
        buttons(&UNUserNotificationCenter::currentNotificationCenter());
    }
}

/// Da chiamare una volta, dal thread principale.
pub fn start(hub: &Arc<Hub>) {
    // Fuori da Piuma.app il centro notifiche fa cadere il programma.
    if NSBundle::mainBundle().bundleIdentifier().is_none() {
        return;
    }
    let center = UNUserNotificationCenter::currentNotificationCenter();
    let delegate = Delegate::alloc().set_ivars(hub.clone());
    // SAFETY: la firma di `init` di NSObject è questa.
    let delegate: Retained<Delegate> = unsafe { msg_send![super(delegate), init] };
    center.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    // Il centro notifiche non lo trattiene: deve vivere quanto il programma.
    std::mem::forget(delegate);

    buttons(&center);
    center.removeAllDeliveredNotifications();

    let answer = RcBlock::new(|granted: Bool, error: *mut NSError| {
        READY.store(granted.as_bool(), Ordering::Relaxed);
        DENIED.store(!granted.as_bool(), Ordering::Relaxed);
        // SAFETY: il sistema passa un errore valido oppure niente.
        if let Some(error) = unsafe { error.as_ref() } {
            eprintln!("notifiche: {}", error.localizedDescription());
        }
    });
    let options = UNAuthorizationOptions::Alert | UNAuthorizationOptions::Sound | UNAuthorizationOptions::Badge;
    center.requestAuthorizationWithOptions_completionHandler(options, &answer);
    watch(hub.clone());
}

/// Tiene il numero sull'icona e toglie le notifiche delle chat lette, anche con la finestra nascosta.
fn watch(hub: Arc<Hub>) {
    std::thread::spawn(move || {
        let (mut seen, mut badge, mut turn) = (0, -1, 0u32);
        let mut version = hub.store.data_version();
        loop {
            std::thread::sleep(Duration::from_secs(1));
            turn += 1;
            if turn.is_multiple_of(5) && !READY.load(Ordering::Relaxed) {
                check_permission();
            }
            // Un'AI collegata ha scritto una bozza o una trascrizione.
            let now = hub.store.data_version();
            if std::mem::replace(&mut version, now) != now {
                hub.changed();
            }
            let revision = hub.revision();
            if revision == seen {
                continue;
            }
            seen = revision;
            let wanted = hub.store.setting("dock_badge").as_deref() != Some("0");
            let count = if wanted { hub.store.unread_counts().unwrap_or_default().values().sum() } else { 0 };
            if count != badge {
                badge = count;
                dispatch2::DispatchQueue::main().exec_async(move || {
                    if let Some(main) = MainThreadMarker::new() {
                        let text = (count > 0).then(|| NSString::from_str(&count.to_string()));
                        NSApplication::sharedApplication(main).dockTile().setBadgeLabel(text.as_deref());
                    }
                });
            }
            let mut shown = SHOWN.lock().unwrap_or_else(|p| p.into_inner());
            let gone: Vec<String> = shown
                .get_or_insert_default()
                .extract_if(|(account, chat), _| hub.store.chat(account, chat).is_none_or(|c| c.unread == 0))
                .flat_map(|(_, ids)| ids)
                .collect();
            drop(shown);
            if !gone.is_empty() {
                let ids: Vec<_> = gone.iter().map(|id| NSString::from_str(id)).collect();
                UNUserNotificationCenter::currentNotificationCenter().removeDeliveredNotificationsWithIdentifiers(&NSArray::from_retained_slice(&ids));
            }
        }
    });
}

/// La chat è davanti all'utente: i suoi avvisi di reazione non servono più.
pub fn opened(account: &str, chat: &str) {
    let gone = REACTED.lock().unwrap_or_else(|p| p.into_inner()).get_or_insert_default().remove(&(account.into(), chat.into()));
    if let Some(ids) = gone {
        let ids: Vec<_> = ids.iter().map(|id| NSString::from_str(id)).collect();
        UNUserNotificationCenter::currentNotificationCenter().removeDeliveredNotificationsWithIdentifiers(&NSArray::from_retained_slice(&ids));
    }
}

pub fn message(hub: &Hub, alert: Alert) {
    let hidden = hub.store.setting("notify_text").as_deref() == Some("0");
    let what = if alert.reaction { t!("Nuova reazione", "New reaction") } else { t!("Nuovo messaggio", "New message") };
    let content = content(hub, alert.title, if hidden { what } else { alert.text });
    let s = NSString::from_str;
    if !alert.sender.is_empty() && !hidden {
        content.setSubtitle(&s(alert.sender));
    }
    content.setThreadIdentifier(&s(&format!("{} {}", alert.account, alert.chat)));
    if !alert.reaction && hub.can_act(alert.account) {
        content.setCategoryIdentifier(&s(MESSAGE));
    }
    let copy = photo(hub, alert.account, alert.chat).map(|(photo, copy)| {
        content.setAttachments(&NSArray::from_retained_slice(&[photo]));
        copy
    });
    let id = identifier(alert.account, alert.chat, alert.id);
    let mut shown = if alert.reaction { &REACTED } else { &SHOWN }.lock().unwrap_or_else(|p| p.into_inner());
    shown.get_or_insert_default().entry((alert.account.into(), alert.chat.into())).or_default().push(id.clone());
    drop(shown);
    post(&id, &content, copy);
}

/// `here`: si può rispondere da Piuma. Se è già in un'altra chiamata, solo dal telefono.
pub fn call(hub: &Hub, from: &str, here: bool) {
    if hub.store.setting("notifications").as_deref() == Some("0") {
        return;
    }
    let text = if here { from.to_string() } else { tf!("{from}. Rispondi dal telefono.", "{from}. Answer on your phone.") };
    post("chiamata", &content(hub, t!("Chiamata in arrivo", "Incoming call"), &text), None);
}

pub fn call_over() {
    if READY.load(Ordering::Relaxed) {
        let id = NSArray::from_retained_slice(&[NSString::from_str("chiamata")]);
        UNUserNotificationCenter::currentNotificationCenter().removeDeliveredNotificationsWithIdentifiers(&id);
    }
}

fn content(hub: &Hub, title: &str, text: &str) -> Retained<UNMutableNotificationContent> {
    let content = UNMutableNotificationContent::new();
    let short: String = text.chars().take(400).collect();
    content.setTitle(&NSString::from_str(title));
    content.setBody(&NSString::from_str(&short));
    if hub.store.setting("notify_sound").as_deref() != Some("0") {
        content.setSound(Some(&UNNotificationSound::defaultSound()));
    }
    content
}

/// Il sistema si prende il file che riceve: gli si dà una copia, da togliere solo a notifica consegnata.
fn photo(hub: &Hub, account: &str, chat: &str) -> Option<(Retained<UNNotificationAttachment>, PathBuf)> {
    let source = actions::picture_path(hub, account, chat).ok().filter(|p| p.exists())?;
    static TURN: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let copy = std::env::temp_dir().join(format!("piuma-foto-{}-{}.jpg", std::process::id(), TURN.fetch_add(1, Ordering::Relaxed)));
    std::fs::copy(source, &copy).ok()?;
    let url = NSURL::fileURLWithPath(&NSString::from_str(&copy.to_string_lossy()));
    // SAFETY: nessuna opzione, quindi nessun tipo da rispettare nel dizionario.
    let made = unsafe { UNNotificationAttachment::attachmentWithIdentifier_URL_options_error(&NSString::from_str("foto"), &url, None) };
    match made {
        Ok(photo) => Some((photo, copy)),
        Err(_) => {
            let _ = std::fs::remove_file(&copy);
            None
        }
    }
}

fn post(id: &str, content: &UNMutableNotificationContent, copy: Option<PathBuf>) {
    if !READY.load(Ordering::Relaxed) {
        return;
    }
    let request = UNNotificationRequest::requestWithIdentifier_content_trigger(&NSString::from_str(id), content, None);
    // Se la foto dà problemi, l'avviso conta di più: si riprova senza.
    let (again, bare) = (id.to_string(), objc2::Message::retain(content));
    let done = RcBlock::new(move |error: *mut NSError| {
        if let Some(copy) = &copy {
            let _ = std::fs::remove_file(copy);
        }
        // SAFETY: come sopra.
        let Some(error) = (unsafe { error.as_ref() }) else { return };
        eprintln!("notifica non mostrata: {}", error.localizedDescription());
        if copy.is_some() {
            bare.setAttachments(&NSArray::new());
            post(&again, &bare, None);
        }
    });
    UNUserNotificationCenter::currentNotificationCenter().addNotificationRequest_withCompletionHandler(&request, Some(&done));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dalla_notifica_si_torna_alla_sua_chat() {
        let id = identifier("wa-1", "1234@g.us", "ABC");
        assert_eq!(origin(&id), Some(("wa-1".into(), "1234@g.us".into())));
        assert_eq!(origin("chiamata"), None);
    }
}
