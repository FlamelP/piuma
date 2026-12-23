//! Lingua dell'interfaccia: italiano o inglese. I due testi stanno vicini nel codice, così nessuno resta senza traduzione.

use std::sync::atomic::{AtomicBool, Ordering};

static ENGLISH: AtomicBool = AtomicBool::new(false);

/// Impostazione con la scelta: "it", "en" oppure vuota per seguire il Mac.
pub const SETTING: &str = "language";

pub fn english() -> bool {
    ENGLISH.load(Ordering::Relaxed)
}

/// Senza una scelta si segue il Mac: italiano se è la sua lingua, altrimenti inglese.
pub fn apply(choice: Option<&str>) {
    let english = match choice {
        Some("it") => false,
        Some("en") => true,
        _ => !is_italian(&preferred()),
    };
    ENGLISH.store(english, Ordering::Relaxed);
}

#[cfg(target_os = "macos")]
fn preferred() -> String {
    objc2_foundation::NSLocale::preferredLanguages().firstObject().map(|l| l.to_string()).unwrap_or_default()
}

#[cfg(not(target_os = "macos"))]
fn preferred() -> String {
    sys_locale::get_locale().unwrap_or_default()
}

/// I testi parlano del Mac e del tasto Cmd: altrove diventano il computer e Ctrl.
#[cfg(target_os = "macos")]
pub fn here(text: &'static str) -> &'static str {
    text
}

#[cfg(not(target_os = "macos"))]
pub fn here(text: &'static str) -> &'static str {
    use std::collections::HashMap;
    use std::sync::Mutex;
    static KNOWN: Mutex<Option<HashMap<&'static str, &'static str>>> = Mutex::new(None);
    if !text.contains("Mac") && !text.contains("Cmd") {
        return text;
    }
    // I testi sono in numero fisso: ognuno si adatta una volta e resta.
    KNOWN.lock().unwrap_or_else(|p| p.into_inner()).get_or_insert_default().entry(text).or_insert_with(|| Box::leak(adapted(text).into_boxed_str()))
}

#[cfg(any(test, not(target_os = "macos")))]
fn adapted(text: &str) -> String {
    text.replace("Mac", "computer").replace("Cmd", "Ctrl")
}

fn is_italian(code: &str) -> bool {
    code.split(['-', '_']).next() == Some("it")
}

/// Testo fisso, nella lingua scelta.
macro_rules! t {
    ($it:expr, $en:expr) => {
        $crate::lang::here(if $crate::lang::english() { $en } else { $it })
    };
}

/// Testo con valori, nella lingua scelta.
macro_rules! tf {
    ($it:literal, $en:literal $($rest:tt)*) => {
        if $crate::lang::english() { format!($en $($rest)*) } else { format!($it $($rest)*) }
    };
}

#[cfg(test)]
mod tests {
    #[test]
    fn altrove_i_testi_non_parlano_del_mac() {
        assert_eq!(super::adapted("Cerca (Cmd F) sul Mac"), "Cerca (Ctrl F) sul computer");
    }

    #[test]
    fn riconosce_l_italiano_del_mac() {
        assert!(super::is_italian("it-IT") && super::is_italian("it") && super::is_italian("it_CH"));
        assert!(!super::is_italian("en-IT") && !super::is_italian("ita"));
    }
}
