//! Grassetto, corsivo, elenchi e simili mentre si scrive: si aggiungono i segni che usa WhatsApp.
//! Le posizioni sono in caratteri, come quelle del cursore.

use std::ops::Range;

use eframe::egui::{self, Key, KeyboardShortcut, Modifiers, Ui, pos2, vec2};
use egui_phosphor::regular as icon;

use super::App;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Format {
    Bold,
    Italic,
    Strike,
    Code,
    Bullets,
    Numbers,
    Quote,
}

impl Format {
    pub const ALL: [Format; 7] =
        [Format::Bold, Format::Italic, Format::Strike, Format::Code, Format::Bullets, Format::Numbers, Format::Quote];

    pub fn name(self) -> &'static str {
        match self {
            Format::Bold => t!("Grassetto", "Bold"),
            Format::Italic => t!("Corsivo", "Italic"),
            Format::Strike => t!("Sbarrato", "Strikethrough"),
            Format::Code => t!("Codice", "Code"),
            Format::Bullets => t!("Elenco puntato", "Bulleted list"),
            Format::Numbers => t!("Elenco numerato", "Numbered list"),
            Format::Quote => t!("Citazione", "Quote"),
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            Format::Bold => icon::TEXT_B,
            Format::Italic => icon::TEXT_ITALIC,
            Format::Strike => icon::TEXT_STRIKETHROUGH,
            Format::Code => icon::CODE,
            Format::Bullets => icon::LIST_BULLETS,
            Format::Numbers => icon::LIST_NUMBERS,
            Format::Quote => icon::QUOTES,
        }
    }

    pub fn shortcut(self) -> KeyboardShortcut {
        let shift = Modifiers::COMMAND | Modifiers::SHIFT;
        match self {
            Format::Bold => KeyboardShortcut::new(Modifiers::COMMAND, Key::B),
            Format::Italic => KeyboardShortcut::new(Modifiers::COMMAND, Key::I),
            Format::Strike => KeyboardShortcut::new(shift, Key::X),
            Format::Code => KeyboardShortcut::new(shift, Key::M),
            Format::Numbers => KeyboardShortcut::new(shift, Key::Num7),
            Format::Bullets => KeyboardShortcut::new(shift, Key::Num8),
            Format::Quote => KeyboardShortcut::new(shift, Key::Num9),
        }
    }

    /// Il testo con il formato messo, o tolto se c'era già, e che cosa resta selezionato.
    pub fn apply(self, text: &str, selected: Range<usize>) -> (String, Range<usize>) {
        match self {
            Format::Bold => wrap(text, selected, '*'),
            Format::Italic => wrap(text, selected, '_'),
            Format::Strike => wrap(text, selected, '~'),
            Format::Code => wrap(text, selected, '`'),
            Format::Bullets | Format::Numbers | Format::Quote => self.lines(text, selected),
        }
    }

    fn lines(self, text: &str, selected: Range<usize>) -> (String, Range<usize>) {
        let chars: Vec<char> = text.chars().collect();
        let (from, to) = (selected.start.min(chars.len()), selected.end.min(chars.len()));
        let start = chars[..from].iter().rposition(|c| *c == '\n').map_or(0, |at| at + 1);
        let end = chars[to..].iter().position(|c| *c == '\n').map_or(chars.len(), |at| to + at);
        let block: String = chars[start..end].iter().collect();
        let own = |line: &str| match self {
            Format::Bullets => bullet(line),
            Format::Numbers => number(line).map(|(_, len)| len),
            _ => line.starts_with("> ").then_some(2),
        };
        let all = block.split('\n').all(|line| own(line).is_some());
        let mut count = 0;
        let lines: Vec<String> = block
            .split('\n')
            .map(|line| {
                if all {
                    return line.chars().skip(own(line).unwrap_or(0)).collect();
                }
                // Un elenco prende il posto dell'altro.
                let old = if self == Format::Quote { own(line) } else { bullet(line).or(number(line).map(|(_, len)| len)) };
                let bare: String = line.chars().skip(old.unwrap_or(0)).collect();
                count += 1;
                match self {
                    Format::Bullets => format!("- {bare}"),
                    Format::Numbers => format!("{count}. {bare}"),
                    _ => format!("> {bare}"),
                }
            })
            .collect();
        let new = lines.join("\n");
        let stop = start + new.chars().count();
        let whole: String = chars[..start].iter().copied().chain(new.chars()).chain(chars[end..].iter().copied()).collect();
        // Su una riga sola si continua a scrivere; su più righe restano scelte tutte.
        (whole, if from == to || lines.len() == 1 { stop..stop } else { start..stop })
    }
}

/// Quanti caratteri occupa il segno dell'elenco puntato a inizio riga.
fn bullet(line: &str) -> Option<usize> {
    ["- ", "* ", "• "].iter().any(|mark| line.starts_with(mark)).then_some(2)
}

/// Il numero della voce e quanto occupa: "12. " sono 4 caratteri.
fn number(line: &str) -> Option<(u32, usize)> {
    let (digits, _) = line.split_once(". ")?;
    let valid = !digits.is_empty() && digits.len() < 4 && digits.bytes().all(|b| b.is_ascii_digit());
    valid.then(|| Some((digits.parse().ok()?, digits.len() + 2)))?
}

fn wrap(text: &str, selected: Range<usize>, mark: char) -> (String, Range<usize>) {
    let mut chars: Vec<char> = text.chars().collect();
    let (mut from, mut to) = (selected.start.min(chars.len()), selected.end.min(chars.len()));
    // Gli spazi ai bordi restano fuori: con uno spazio dentro il segno non varrebbe.
    while from < to && chars[from].is_whitespace() {
        from += 1;
    }
    while to > from && chars[to - 1].is_whitespace() {
        to -= 1;
    }
    if from == to {
        // Cursore tra due segni vuoti: si tolgono.
        if from > 0 && chars.get(from) == Some(&mark) && chars[from - 1] == mark {
            chars.drain(from - 1..=from);
            return (chars.into_iter().collect(), from - 1..from - 1);
        }
        chars.splice(from..from, [mark, mark]);
        return (chars.into_iter().collect(), from + 1..from + 1);
    }
    if from > 0 && chars[from - 1] == mark && chars.get(to) == Some(&mark) {
        chars.remove(to);
        chars.remove(from - 1);
        return (chars.into_iter().collect(), from - 1..to - 1);
    }
    if to - from > 2 && chars[from] == mark && chars[to - 1] == mark && !chars[from..to].contains(&'\n') {
        chars.remove(to - 1);
        chars.remove(from);
        return (chars.into_iter().collect(), from..to - 2);
    }
    // I segni valgono dentro una riga: su più righe ognuna ha i suoi.
    let block: String = chars[from..to].iter().collect();
    let lines: Vec<String> = block
        .split('\n')
        .map(|line| {
            let bare = line.trim();
            if bare.is_empty() { line.to_string() } else { line.replacen(bare, &format!("{mark}{bare}{mark}"), 1) }
        })
        .collect();
    let single = lines.len() == 1;
    let new: Vec<char> = lines.join("\n").chars().collect();
    let stop = from + new.len();
    chars.splice(from..to, new);
    (chars.into_iter().collect(), if single { from + 1..stop - 1 } else { from..stop })
}

/// Dopo un a capo in un elenco comincia la voce seguente; su una voce vuota l'elenco finisce.
pub fn next_item(text: &str, cursor: usize) -> Option<(String, usize)> {
    let chars: Vec<char> = text.chars().collect();
    if cursor == 0 || chars.get(cursor - 1) != Some(&'\n') {
        return None;
    }
    let start = chars[..cursor - 1].iter().rposition(|c| *c == '\n').map_or(0, |at| at + 1);
    let line: String = chars[start..cursor - 1].iter().collect();
    let (mark, len) = match number(&line) {
        Some((n, len)) => (format!("{}. ", n + 1), len),
        None => (line.chars().take(bullet(&line)?).collect(), 2),
    };
    let head = |to: usize| chars[..to].iter().collect::<String>();
    let tail: String = chars[cursor..].iter().collect();
    if line.chars().count() == len {
        return Some((head(start) + &tail, start));
    }
    Some((format!("{}{mark}{tail}", head(cursor)), cursor + mark.chars().count()))
}

/// Con ⇧ i tasti dei numeri scrivono altro, diverso da tastiera a tastiera (⇧7 in Italia è "/"): per quelli conta il tasto fisico.
fn pressed(input: &mut egui::InputState, shortcut: KeyboardShortcut) -> bool {
    if !matches!(shortcut.logical_key, Key::Num7 | Key::Num8 | Key::Num9) {
        return input.consume_shortcut(&shortcut);
    }
    let found = input.events.iter().position(|event| {
        matches!(event, egui::Event::Key { key, physical_key, pressed: true, modifiers, .. }
            if modifiers.command && modifiers.shift && !modifiers.alt && physical_key.unwrap_or(*key) == shortcut.logical_key)
    });
    found.map(|at| input.events.remove(at)).is_some()
}

impl App {
    pub(super) fn format(&mut self, ui: &Ui, field: egui::Id, format: Format) {
        let state = egui::text_edit::TextEditState::load(ui.ctx(), field);
        let end = self.input.chars().count();
        let range = state.as_ref().and_then(|s| s.cursor.char_range()).map_or(end..end, |r| {
            let [a, b] = [r.primary.index.0, r.secondary.index.0];
            a.min(b)..a.max(b)
        });
        let (text, chosen) = format.apply(&self.input, range);
        self.input = text;
        self.select(ui, field, chosen);
    }

    fn select(&self, ui: &Ui, field: egui::Id, chosen: Range<usize>) {
        use egui::text::{CCursor, CCursorRange};
        let mut state = egui::text_edit::TextEditState::load(ui.ctx(), field).unwrap_or_default();
        state.cursor.set_char_range(Some(CCursorRange::two(CCursor::new(chosen.start), CCursor::new(chosen.end))));
        state.store(ui.ctx(), field);
        ui.memory_mut(|m| m.request_focus(field));
        ui.ctx().request_repaint();
    }

    /// Prima del campo, che altrimenti si terrebbe i tasti.
    pub(super) fn format_keys(&mut self, ui: &Ui, field: egui::Id) {
        if !ui.memory(|m| m.has_focus(field)) {
            return;
        }
        for format in Format::ALL {
            if ui.input_mut(|i| pressed(i, format.shortcut())) {
                self.format(ui, field, format);
            }
        }
    }

    pub(super) fn continue_list(&mut self, ui: &Ui, field: egui::Id) {
        // Solo dopo un a capo: cancellando non si aggiunge niente.
        if !ui.input(|i| i.key_pressed(Key::Enter)) {
            return;
        }
        if let Some((text, at)) = next_item(&self.input, self.cursor(ui, field)) {
            self.input = text;
            self.select(ui, field, at..at);
        }
    }

    pub(super) fn format_menu(&mut self, ui: &mut Ui, field: egui::Id) {
        for format in Format::ALL {
            let keys = ui.ctx().format_shortcut(&format.shortcut());
            let button = egui::Button::new(format!("{}  {}", format.icon(), format.name())).shortcut_text(keys);
            if ui.add(button).clicked() {
                self.format(ui, field, format);
                ui.close();
            }
        }
    }

    /// Con del testo scelto, i formati stanno sopra il campo.
    pub(super) fn format_bar(&mut self, ui: &Ui, field: egui::Id, frame: egui::Rect) {
        let chosen = egui::text_edit::TextEditState::load(ui.ctx(), field).and_then(|s| s.cursor.char_range()).is_some_and(|r| !r.is_empty());
        if !chosen || self.input.is_empty() || !ui.memory(|m| m.has_focus(field)) {
            return;
        }
        egui::Area::new(egui::Id::unique("formati"))
            .order(egui::Order::Foreground)
            .fixed_pos(pos2(frame.left(), frame.top() - 8.0))
            .pivot(egui::Align2::LEFT_BOTTOM)
            .show(ui.ctx(), |ui| {
                egui::Frame::popup(ui.style()).inner_margin(4.0).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing = vec2(2.0, 0.0);
                        for format in Format::ALL {
                            let hint = format!("{} ({})", format.name(), ui.ctx().format_shortcut(&format.shortcut()));
                            if super::theme::icon_button(ui, format.icon(), &hint).clicked() {
                                self.format(ui, field, format);
                            }
                        }
                    });
                });
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn i_segni_si_mettono_e_si_tolgono() {
        let (text, at) = Format::Bold.apply("ciao Anna ", 5..10);
        assert_eq!((text.as_str(), at.clone()), ("ciao *Anna* ", 6..10));
        assert_eq!(Format::Bold.apply(&text, at), ("ciao Anna ".into(), 5..9));
        assert_eq!(Format::Bold.apply("ciao *Anna*", 5..11), ("ciao Anna".into(), 5..9));
        // Senza niente di scelto si scrive tra i due segni.
        let (text, at) = Format::Italic.apply("è ", 2..2);
        assert_eq!((text.as_str(), at.clone()), ("è __", 3..3));
        assert_eq!(Format::Italic.apply(&text, at), ("è ".into(), 2..2));
        assert_eq!(Format::Strike.apply("uno\ndue", 0..7).0, "~uno~\n~due~");
    }

    #[test]
    fn gli_elenchi_si_mettono_si_cambiano_e_si_tolgono() {
        let (text, at) = Format::Bullets.apply("spesa\npane\nlatte", 6..16);
        assert_eq!((text.as_str(), at.clone()), ("spesa\n- pane\n- latte", 6..20));
        let (text, at) = Format::Numbers.apply(&text, at);
        assert_eq!(text, "spesa\n1. pane\n2. latte");
        assert_eq!(Format::Numbers.apply(&text, at).0, "spesa\npane\nlatte");
        assert_eq!(Format::Quote.apply("ciao", 2..2), ("> ciao".into(), 6..6));
    }

    #[test]
    fn l_elenco_continua_da_solo() {
        assert_eq!(next_item("- pane\n", 7), Some(("- pane\n- ".into(), 9)));
        assert_eq!(next_item("9. è\n", 5), Some(("9. è\n10. ".into(), 9)));
        assert_eq!(next_item("- pane\n- \n", 10), Some(("- pane\n".into(), 7)));
        assert_eq!(next_item("ciao\n", 5), None);
        assert_eq!(next_item("- pane", 6), None);
    }
}
