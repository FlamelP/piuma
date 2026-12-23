//! Testo dei messaggi: *grassetto*, _corsivo_, ~barrato~, `codice` e collegamenti, come su WhatsApp.

use std::ops::Range;

use eframe::egui::{Color32, FontId, Stroke, TextFormat, text::LayoutJob};

use super::theme::bold_font;

#[derive(Clone, Copy, Default, PartialEq, Debug)]
struct Style {
    bold: bool,
    italic: bool,
    strike: bool,
    code: bool,
}

/// Restituisce il testo impaginato e i collegamenti, con le loro posizioni in caratteri.
pub fn message(text: &str, size: f32, ink: Color32, link: Color32, width: f32) -> (LayoutJob, Vec<(Range<usize>, String)>) {
    let mut job = LayoutJob::default();
    let mut links = Vec::new();
    let mut chars = 0;
    for (piece, style) in pieces(text) {
        for (word, url) in words(&piece) {
            let format = TextFormat {
                font_id: if style.code {
                    FontId::monospace(size - 1.0)
                } else if style.bold {
                    bold_font(size)
                } else {
                    FontId::proportional(size)
                },
                color: if url { link } else { ink },
                italics: style.italic,
                strikethrough: if style.strike { Stroke::new(1.0, ink) } else { Stroke::NONE },
                underline: if url { Stroke::new(1.0, link) } else { Stroke::NONE },
                line_height: Some(size * 1.38),
                ..Default::default()
            };
            let len = word.chars().count();
            if url {
                links.push((chars..chars + len, word.to_string()));
            }
            chars += len;
            job.append(word, 0.0, format);
        }
    }
    job.wrap.max_width = width;
    (job, links)
}

/// Primo indirizzo web del testo, o niente.
pub fn first_link(text: &str) -> &str {
    words(text).into_iter().find(|(_, link)| *link).map_or("", |(word, _)| word)
}

/// Il testo senza i segni di grassetto, corsivo e simili: per le anteprime.
pub fn plain(text: &str) -> String {
    pieces(text).into_iter().map(|(text, _)| text).collect()
}

fn pieces(text: &str) -> Vec<(String, Style)> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = vec![(String::new(), Style::default())];
    let mut style = Style::default();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if matches!(c, '*' | '_' | '~' | '`') && (!style.code || c == '`') {
            let active = match c {
                '*' => style.bold,
                '_' => style.italic,
                '~' => style.strike,
                _ => style.code,
            };
            let before = i.checked_sub(1).map(|p| chars[p]);
            let after = chars.get(i + 1).copied();
            let word = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
            // Si apre solo a inizio parola e se più avanti, sulla stessa riga, c'è la chiusura.
            let opens = !active && !word(before) && after.is_some_and(|a| !a.is_whitespace() && a != c) && closes(&chars, i, c);
            let ends = active && !word(after) && before.is_some_and(|b| !b.is_whitespace());
            if opens || ends {
                match c {
                    '*' => style.bold = opens,
                    '_' => style.italic = opens,
                    '~' => style.strike = opens,
                    _ => style.code = opens,
                }
                out.push((String::new(), style));
                i += 1;
                continue;
            }
        }
        if let Some(last) = out.last_mut() {
            last.0.push(c);
        }
        i += 1;
    }
    out.retain(|(text, _)| !text.is_empty());
    out
}

fn closes(chars: &[char], open: usize, mark: char) -> bool {
    (open + 2..chars.len()).take_while(|&i| chars[i] != '\n').any(|i| {
        chars[i] == mark && !chars[i - 1].is_whitespace() && !chars.get(i + 1).is_some_and(|c| c.is_alphanumeric())
    })
}

/// Divide in tratti, segnalando quelli che sono indirizzi web.
fn words(text: &str) -> Vec<(&str, bool)> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut at = 0;
    for token in text.split_inclusive(char::is_whitespace) {
        let bare = token.trim_end().trim_end_matches(['.', ',', ';', ':', '!', '?', ')', '"', '»']);
        let begins = |with: &str| bare.get(..with.len()).is_some_and(|b| b.eq_ignore_ascii_case(with));
        if (begins("https://") || begins("http://") || begins("www.")) && bare.len() > 10 {
            if start < at {
                out.push((&text[start..at], false));
            }
            out.push((&text[at..at + bare.len()], true));
            start = at + bare.len();
        }
        at += token.len();
    }
    if start < text.len() {
        out.push((&text[start..], false));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parts(text: &str) -> Vec<(String, bool)> {
        pieces(text).into_iter().map(|(t, s)| (t, s.bold)).collect()
    }

    #[test]
    fn l_anteprima_perde_i_segni_ma_non_gli_asterischi_soli() {
        assert_eq!(plain("Tu: Perfetto, *grazie*"), "Tu: Perfetto, grazie");
        assert_eq!(plain("3 * 4"), "3 * 4");
    }

    #[test]
    fn il_grassetto_si_applica_solo_se_chiuso() {
        assert_eq!(parts("un *vero* test"), [("un ".into(), false), ("vero".into(), true), (" test".into(), false)]);
        assert_eq!(parts("3 * 4 * 5"), [("3 * 4 * 5".into(), false)]);
        assert_eq!(parts("*aperto"), [("*aperto".into(), false)]);
        assert_eq!(parts("nome_file_lungo"), [("nome_file_lungo".into(), false)]);
    }

    #[test]
    fn i_collegamenti_non_prendono_la_punteggiatura() {
        assert_eq!(words("vedi https://a.it/b."), [("vedi ", false), ("https://a.it/b", true), (".", false)]);
        assert_eq!(words("niente link"), [("niente link", false)]);
    }

    #[test]
    fn le_posizioni_dei_collegamenti_contano_i_caratteri() {
        let (_, links) = message("è https://a.it/b", 14.0, Color32::BLACK, Color32::BLUE, 300.0);
        assert_eq!(links, [(2..16, "https://a.it/b".to_string())]);
    }
}
