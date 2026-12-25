//! Emoji a colori e il pannello per sceglierle.

use std::collections::HashMap;
use std::sync::OnceLock;

use eframe::egui::{self, RichText, ScrollArea, Sense, TextEdit, Ui, epaint::text::{FontPriority, GlyphRasterizer}, vec2};
use egui_phosphor::regular as icon;
use emojis::{Emoji, Group};

use super::App;
use super::theme::bold;

pub fn install(ctx: &egui::Context) {
    let rasterizer = GlyphRasterizer::new("piuma::emoji", |request| {
        // Il cuore semplice è testo per Unicode, ma nelle chat tutti lo intendono a colori.
        let heart = request.cluster == "❤";
        if !heart && !egui::epaint::text::has_emoji_presentation(request.cluster) {
            return None;
        }
        let cluster = if heart { "❤\u{FE0F}" } else { request.cluster };
        super::emoji_draw::draw(cluster, request.font_size_px)
    });
    ctx.add_glyph_rasterizer(rasterizer.with_priority(FontPriority::Highest));
}

/// I nomi delle emoji nella lingua scelta: servono per la ricerca.
fn names() -> &'static HashMap<String, String> {
    static NAMES: [OnceLock<HashMap<String, String>>; 2] = [OnceLock::new(), OnceLock::new()];
    let english = crate::lang::english();
    NAMES[usize::from(english)].get_or_init(|| super::emoji_draw::names(english))
}

/// Tutte quelle che questo Mac sa disegnare, per categoria.
fn groups() -> &'static [(Group, Vec<&'static Emoji>)] {
    static GROUPS: OnceLock<Vec<(Group, Vec<&'static Emoji>)>> = OnceLock::new();
    GROUPS.get_or_init(|| {
        let known = names();
        let drawable = |e: &&Emoji| known.is_empty() || known.contains_key(e.as_str()) || e.group() == Group::Flags;
        Group::iter().map(|g| (g, g.emojis().filter(drawable).collect())).collect()
    })
}

fn label(group: Group) -> (&'static str, &'static str) {
    match group {
        Group::SmileysAndEmotion => (icon::SMILEY, t!("Faccine ed emozioni", "Smileys and emotion")),
        Group::PeopleAndBody => (icon::HAND_WAVING, t!("Persone e gesti", "People and gestures")),
        Group::AnimalsAndNature => (icon::PAW_PRINT, t!("Animali e natura", "Animals and nature")),
        Group::FoodAndDrink => (icon::PIZZA, t!("Cibo e bevande", "Food and drink")),
        Group::TravelAndPlaces => (icon::CAR, t!("Viaggi e luoghi", "Travel and places")),
        Group::Activities => (icon::SOCCER_BALL, t!("Attività", "Activities")),
        Group::Objects => (icon::LIGHTBULB, t!("Oggetti", "Objects")),
        Group::Symbols => (icon::HEART, t!("Simboli", "Symbols")),
        Group::Flags => (icon::FLAG, t!("Bandiere", "Flags")),
    }
}

/// Le parole cercate, in italiano o in inglese, tutte presenti nel nome.
fn search(text: &str) -> Vec<&'static Emoji> {
    let words: Vec<String> = text.to_lowercase().split_whitespace().map(String::from).collect();
    let fits = |e: &&Emoji| {
        let name = names().get(e.as_str()).map_or("", String::as_str);
        words.iter().all(|w| name.contains(w) || e.name().contains(w) || e.shortcodes().any(|c| c.contains(w)))
    };
    groups().iter().flat_map(|(_, all)| all.iter().copied()).filter(fits).collect()
}

/// Come le si chiama di solito, quando il nome ufficiale è un altro.
const NICKNAMES: &str = "sad triste tristezza:😢 😞 😔 🙁 😭|cry piangere piango:😢 😭|happy felice contento:😊 😄 😁 🥳|love amore amo:❤️ 😍 🥰 😘|\
lol haha ridere rido risata:😂 🤣 😆 😅|angry arrabbiato rabbia mad:😠 😡 🤬|ok okay si yes bene:👍 👌 ✅|no male:👎 ❌ 🙅|\
thanks grazie please prego scusa sorry:🙏 😅|party festa auguri:🎉 🥳 🎂|think boh mah pensare:🤔 🤷 😐|wow sorpreso:😮 😲 🤯|\
sleep sonno dormire notte:😴 🥱 🌙|kiss bacio baci:😘 😗 💋|hi hello ciao bye:👋|scared paura:😱 😨|sick malato febbre:🤒 🤢 🤧|\
cool figo:😎 🔥|top grande bravo:👏 💪 🔝|shy vergogna imbarazzo:😳 🙈 😅|hug abbraccio:🤗 🫂|ops oops:😬 🙊|occhiolino wink:😉 😜";

/// Le emoji per ciò che si scrive dopo i due punti, la più probabile per prima.
fn guess(typed: &str, recent: &str, most: usize) -> Vec<&'static Emoji> {
    let typed = typed.to_lowercase();
    let plain = typed.replace('_', " ");
    let mut nicknamed: Vec<&str> = Vec::new();
    // Prima la parola intera, poi quelle che cominciano così.
    for whole in [true, false] {
        for (words, found) in NICKNAMES.split('|').filter_map(|line| line.split_once(':')) {
            if words.split(' ').any(|w| if whole { w == plain } else { w.starts_with(&plain) }) {
                nicknamed.extend(found.split(' '));
            }
        }
    }
    let rank = |e: &Emoji| {
        if let Some(at) = nicknamed.iter().position(|n| *n == e.as_str()) {
            return Some((0, at));
        }
        let name = names().get(e.as_str()).map_or("", String::as_str);
        let level = if e.shortcodes().any(|c| c == typed) || name == plain {
            1
        } else if e.shortcodes().any(|c| c.starts_with(&typed)) || name.starts_with(&plain) {
            2
        } else if [name, e.name()].iter().any(|n| n.split([' ', '-', ',', ':']).any(|w| w.starts_with(&plain))) || e.shortcodes().any(|c| c.split('_').any(|w| w.starts_with(&typed))) {
            3
        } else {
            return None;
        };
        // A parità, quelle che si usano di più.
        Some((level, recent.split(' ').position(|r| r == e.as_str()).unwrap_or(usize::MAX)))
    };
    let mut found: Vec<_> = groups().iter().flat_map(|(_, all)| all.iter().copied()).filter_map(|e| rank(e).map(|r| (r, e))).collect();
    found.sort_by_key(|(rank, _)| *rank);
    found.into_iter().map(|(_, e)| e).take(most).collect()
}

/// I due punti prima del cursore: dove cominciano e che cosa li segue. Non scatta per orari, indirizzi e faccine come ":D".
fn colon_at(text: &str, cursor: usize) -> Option<(usize, String)> {
    let before: Vec<char> = text.chars().take(cursor).collect();
    let closed = before.last() == Some(&':');
    let end = before.len() - usize::from(closed);
    let start = before[..end].iter().rposition(|c| *c == ':')?;
    let word: String = before[start + 1..].iter().collect();
    let free = start == 0 || !before[start - 1].is_alphanumeric() && before[start - 1] != ':';
    let name = word.trim_end_matches(':');
    let fits = name.chars().count() >= 2 && name.chars().all(|c| c.is_alphanumeric() || matches!(c, '_' | '+' | '-')) && !name.starts_with(|c: char| c.is_ascii_digit());
    (free && fits).then_some((start, word))
}

const RECENT: &str = "emoji_recenti";
/// Al primo uso si propongono quelle più comuni.
const COMMON: &str = "👍 ❤️ 😂 😮 😢 🙏 😊 😍 😘 🤔 😅 😭 👏 💪 🎉 🔥";
const CELL: f32 = 36.0;

enum Row<'a> {
    Title(&'a str),
    Line(Vec<&'a str>),
}

impl App {
    /// Tutte le emoji: ricerca, categorie, usate di recente. I toni di pelle si aprono con il tasto destro.
    pub(super) fn emoji_picker(&mut self, ui: &mut Ui) -> Option<String> {
        let recent = self.hub.store.setting(RECENT).unwrap_or_else(|| COMMON.into());
        let columns = ((ui.available_width() / CELL) as usize).clamp(5, 12);
        let field = TextEdit::singleline(&mut self.emoji_search).hint_text(t!("Cerca un'emoji", "Search emoji")).desired_width(f32::INFINITY);
        ui.add(field);

        let mut rows = Vec::new();
        let mut starts = Vec::new();
        let fill = |rows: &mut Vec<Row<'_>>, all: Vec<&'static str>| rows.extend(all.chunks(columns).map(|c| Row::Line(c.to_vec())));
        let query = self.emoji_search.trim().to_string();
        let mut jump = None;
        if query.is_empty() {
            rows.push(Row::Title(t!("Usate di recente", "Recently used")));
            rows.extend(recent.split(' ').collect::<Vec<_>>().chunks(columns).take(2).map(|c| Row::Line(c.to_vec())));
            for (group, all) in groups() {
                starts.push(rows.len());
                rows.push(Row::Title(label(*group).1));
                fill(&mut rows, all.iter().map(|e| e.as_str()).collect());
            }
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                let side = (ui.available_width() / groups().len() as f32).min(32.0);
                for ((group, _), start) in groups().iter().zip(&starts) {
                    let (glyph, name) = label(*group);
                    let button = egui::Button::new(RichText::new(glyph).size(18.0)).frame_when_inactive(false).min_size(vec2(side, 30.0));
                    let button = ui.add(button.wrap_mode(egui::TextWrapMode::Extend)).on_hover_text(name);
                    button.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, name));
                    if button.clicked() {
                        jump = Some(*start as f32 * CELL);
                    }
                }
            });
        } else {
            fill(&mut rows, search(&query).iter().map(|e| e.as_str()).collect());
            if rows.is_empty() {
                ui.add_space(8.0);
                ui.weak(t!("Nessuna emoji con questo nome", "No emoji with this name"));
            }
        }

        let mut chosen: Option<String> = None;
        ui.spacing_mut().item_spacing.y = 0.0;
        let mut area = ScrollArea::vertical().auto_shrink(false).id_salt(("emoji", query.is_empty()));
        if let Some(offset) = jump {
            area = area.vertical_scroll_offset(offset);
        }
        // Si disegnano solo le righe in vista.
        area.show_rows(ui, CELL, rows.len(), |ui, visible| {
            for row in &rows[visible] {
                ui.allocate_ui_with_layout(vec2(ui.available_width(), CELL), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.set_height(CELL);
                    ui.spacing_mut().item_spacing.x = 0.0;
                    let line = match row {
                        Row::Title(title) => {
                            ui.label(bold(*title, 13.5));
                            return;
                        }
                        Row::Line(line) => line,
                    };
                    for emoji in line {
                        let (rect, response) = ui.allocate_exact_size(vec2(CELL, CELL), Sense::click());
                        if response.hovered() || response.has_focus() {
                            ui.painter().rect_filled(rect.shrink(1.0), 8.0, ui.visuals().widgets.hovered.weak_bg_fill);
                        }
                        ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, emoji, egui::FontId::proportional(22.0), ui.visuals().text_color());
                        let name = names().get(*emoji).map_or(*emoji, String::as_str);
                        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, name));
                        let tones: Vec<&str> = emojis::get(emoji).and_then(|e| e.skin_tones()).map(|t| t.take(6).map(|e| e.as_str()).collect()).unwrap_or_default();
                        if !tones.is_empty() {
                            response.context_menu(|ui| {
                                ui.horizontal(|ui| {
                                    for tone in tones {
                                        if ui.add(egui::Button::new(RichText::new(tone).size(22.0)).frame_when_inactive(false)).clicked() {
                                            chosen = Some(tone.into());
                                            ui.close();
                                        }
                                    }
                                });
                            });
                        }
                        if response.on_hover_text(name).clicked() {
                            chosen = Some((*emoji).into());
                        }
                    }
                });
            }
        });
        if let Some(emoji) = &chosen {
            self.used_emoji(emoji);
        }
        chosen
    }

    fn used_emoji(&self, emoji: &str) {
        let recent = self.hub.store.setting(RECENT).unwrap_or_else(|| COMMON.into());
        let others = recent.split(' ').filter(|e| *e != emoji);
        let list: Vec<&str> = std::iter::once(emoji).chain(others).take(24).collect();
        let _ = self.hub.store.set_setting(RECENT, &list.join(" "));
    }

    /// Dopo ":sad" propone le emoji: frecce e Invio per scegliere, o un clic. Con ":pizza:" la mette da sola.
    pub(super) fn suggest_emoji(&mut self, ui: &mut Ui, field: egui::Id) -> bool {
        self.emoji_list = None;
        if !ui.memory(|m| m.has_focus(field)) {
            return false;
        }
        let cursor = self.cursor(ui, field);
        let Some((start, typed)) = colon_at(&self.input, cursor) else {
            (self.emoji_index, self.emoji_closed) = (0, None);
            return false;
        };
        if let Some(name) = typed.strip_suffix(':') {
            if let Some(emoji) = emojis::get_by_shortcode(&name.to_lowercase()) {
                self.used_emoji(emoji.as_str());
                self.replace_typed(ui, field, start..cursor, emoji.as_str());
            }
            return false;
        }
        if self.emoji_closed == Some(start) {
            return false;
        }
        if self.emoji_guess.0 != typed {
            let recent = self.hub.store.setting(RECENT).unwrap_or_else(|| COMMON.into());
            self.emoji_guess = (typed.clone(), guess(&typed, &recent, 6));
            self.emoji_index = 0;
        }
        let found = self.emoji_guess.1.clone();
        if found.is_empty() {
            return false;
        }
        self.emoji_list = Some(start);
        let (index, pick) = super::chat::choose(ui, self.emoji_index, found.len());
        self.emoji_index = index;
        let mut chosen = pick.then_some(index);
        let t = super::theme::Theme::of(ui);
        egui::Frame::new().fill(t.incoming).corner_radius(14).inner_margin(6).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for (at, emoji) in found.iter().enumerate() {
                let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width().min(320.0), 34.0), Sense::click());
                if at == index || response.hovered() {
                    ui.painter().rect_filled(rect, 9.0, t.wash(at == index));
                }
                ui.painter().text(rect.left_center() + vec2(20.0, 0.0), egui::Align2::CENTER_CENTER, emoji.as_str(), egui::FontId::proportional(20.0), t.ink);
                let name = names().get(emoji.as_str()).map_or(emoji.name(), String::as_str);
                super::theme::line(ui, name, rect.min + vec2(42.0, 8.0), rect.right() - 6.0, egui::FontId::proportional(14.0), t.ink);
                response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, name));
                if response.clicked() {
                    chosen = Some(at);
                }
            }
        });
        if let Some(emoji) = chosen.and_then(|at| found.get(at)) {
            self.used_emoji(emoji.as_str());
            self.replace_typed(ui, field, start..cursor, emoji.as_str());
            self.emoji_index = 0;
        }
        true
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use crate::ui::emoji_draw::draw;

    #[test]
    fn le_emoji_sono_a_colori_anche_quando_unite() {
        let one = draw("👍", 32.0).unwrap();
        let colored = one.bitmap.image.pixels().iter().filter(|p| p.a() > 200 && p.r() > p.b().saturating_add(60)).count();
        assert!(colored > 100, "{colored}");
        // Famiglia, bandiera e tono di pelle occupano lo spazio di una sola emoji.
        for joined in ["👨‍👩‍👧", "🇮🇹", "👍🏽"] {
            assert!((draw(joined, 32.0).unwrap().advance_px - one.advance_px).abs() < 2.0, "{joined}");
        }
    }

    #[test]
    fn i_due_punti_propongono_la_piu_probabile() {
        let first = |typed: &str| guess(typed, "", 6).iter().map(|e| e.as_str()).collect::<Vec<_>>();
        assert_eq!(first("sad")[0], "😢");
        assert_eq!(first("triste")[0], "😢");
        assert!(first("pizz").contains(&"🍕"));
        assert_eq!(first("fire")[0], "🔥");
        assert!(first("thumbsup").contains(&"👍"));
        assert!(first("qwertyzxcv").is_empty());
        // Ogni soprannome porta a emoji che esistono davvero.
        for (words, found) in NICKNAMES.split('|').filter_map(|l| l.split_once(':')) {
            for emoji in found.split(' ') {
                assert!(guess(words.split(' ').next().unwrap(), "", 40).iter().any(|e| e.as_str() == emoji), "{words}: {emoji}");
            }
        }
    }

    #[test]
    fn i_due_punti_non_scattano_per_caso() {
        assert_eq!(colon_at("che bello :sa", 13), Some((10, "sa".into())));
        assert_eq!(colon_at(":pizza:", 7), Some((0, "pizza:".into())));
        for text in ["alle 12:30", "ore :30", "https://sito.it", "ciao :D", "ciao :)", "nota: domani", "a:bcd", "Lista:", "::ab"] {
            assert_eq!(colon_at(text, text.chars().count()), None, "{text}");
        }
    }

    #[test]
    fn ci_sono_tutte_e_si_cercano_in_italiano() {
        let all: Vec<&Emoji> = groups().iter().flat_map(|(_, all)| all.iter().copied()).collect();
        assert!(all.len() > 1700, "{}", all.len());
        let found = |text: &str| search(text).iter().map(|e| e.as_str()).collect::<Vec<_>>();
        assert!(found("pizza").contains(&"🍕"));
        assert!(found("cuore rosso").contains(&"❤️"), "{:?}", found("cuore rosso"));
        assert!(found("ITALIA").contains(&"🇮🇹"), "{:?}", found("ITALIA"));
        assert!(found("qwertyzxcv").is_empty());
        // Nessuna deve uscire vuota o larga il doppio, segno che il Mac non la conosce.
        let one = draw("👍", 32.0).unwrap().advance_px;
        let odd: Vec<_> = all.iter().map(|e| e.as_str()).filter(|e| draw(e, 32.0).is_none_or(|g| (g.advance_px - one).abs() > 2.0)).collect();
        assert!(odd.is_empty(), "{odd:?}");
        let plain: Vec<_> = all.iter().map(|e| e.as_str()).filter(|e| !egui::epaint::text::has_emoji_presentation(e)).collect();
        assert!(plain.is_empty(), "disegnate come testo: {plain:?}");
    }
}
