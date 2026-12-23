//! Lingua dell'interfaccia: italiano o inglese. I due testi stanno vicini nel codice, così nessuno resta senza traduzione.

use std::sync::atomic::{AtomicBool, Ordering};

use objc2_foundation::NSLocale;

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
        _ => !NSLocale::preferredLanguages().firstObject().is_some_and(|l| is_italian(&l.to_string())),
    };
    ENGLISH.store(english, Ordering::Relaxed);
}

fn is_italian(code: &str) -> bool {
    code.split(['-', '_']).next() == Some("it")
}

/// Testo fisso, nella lingua scelta.
macro_rules! t {
    ($it:expr, $en:expr) => {
        if $crate::lang::english() { $en } else { $it }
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
    fn riconosce_l_italiano_del_mac() {
        assert!(super::is_italian("it-IT") && super::is_italian("it") && super::is_italian("it_CH"));
        assert!(!super::is_italian("en-IT") && !super::is_italian("ita"));
    }
}
