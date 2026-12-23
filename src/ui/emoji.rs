//! Emoji a colori, disegnate da macOS con il suo carattere (anche unite, bandiere e toni di pelle).

use std::ffi::{c_char, c_void};
use std::ptr;

use std::collections::HashMap;
use std::sync::OnceLock;

use eframe::egui::{self, Color32, RichText, ScrollArea, Sense, TextEdit, Ui, ColorImage, epaint::text::{FontPriority, GlyphBitmap, GlyphRasterizer, RasterizedGlyph}, vec2};
use egui_phosphor::regular as icon;
use emojis::{Emoji, Group};
use objc2_foundation::{NSDictionary, NSString, NSURL};

use super::App;
use super::theme::bold;

type Ref = *const c_void;

const UTF8: u32 = 0x0800_0100;
/// Alfa per ultima, colori già moltiplicati: lo stesso formato di egui.
const PREMULTIPLIED_LAST: u32 = 1;

#[repr(C)]
struct CallBacks {
    _opaque: [usize; 0],
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFTypeDictionaryKeyCallBacks: CallBacks;
    static kCFTypeDictionaryValueCallBacks: CallBacks;
    fn CFRelease(object: Ref);
    fn CFStringCreateWithBytes(alloc: Ref, bytes: *const u8, len: isize, encoding: u32, external: u8) -> Ref;
    fn CFStringCreateWithCString(alloc: Ref, text: *const c_char, encoding: u32) -> Ref;
    fn CFDictionaryCreate(alloc: Ref, keys: *const Ref, values: *const Ref, count: isize, key: *const CallBacks, value: *const CallBacks) -> Ref;
    fn CFAttributedStringCreate(alloc: Ref, text: Ref, attributes: Ref) -> Ref;
}

#[link(name = "CoreText", kind = "framework")]
unsafe extern "C" {
    static kCTFontAttributeName: Ref;
    fn CTFontCreateWithName(name: Ref, size: f64, matrix: Ref) -> Ref;
    fn CTLineCreateWithAttributedString(text: Ref) -> Ref;
    fn CTLineGetTypographicBounds(line: Ref, ascent: *mut f64, descent: *mut f64, leading: *mut f64) -> f64;
    fn CTLineDraw(line: Ref, context: Ref);
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGColorSpaceCreateDeviceRGB() -> Ref;
    fn CGBitmapContextCreate(data: *mut c_void, width: usize, height: usize, bits: usize, stride: usize, space: Ref, info: u32) -> Ref;
    fn CGContextSetTextPosition(context: Ref, x: f64, y: f64);
}

/// Oggetto di sistema rilasciato all'uscita.
struct Owned(Ref);

impl Owned {
    fn new(object: Ref) -> Option<Self> {
        (!object.is_null()).then_some(Self(object))
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: riferimento non nullo ottenuto da una funzione "Create", rilasciato una sola volta.
        unsafe { CFRelease(self.0) }
    }
}

pub fn install(ctx: &egui::Context) {
    let rasterizer = GlyphRasterizer::new("piuma::emoji", |request| {
        // Il cuore semplice è testo per Unicode, ma nelle chat tutti lo intendono a colori.
        let heart = request.cluster == "❤";
        if !heart && !egui::epaint::text::has_emoji_presentation(request.cluster) {
            return None;
        }
        let cluster = if heart { "❤\u{FE0F}" } else { request.cluster };
        draw(cluster, request.font_size_px)
    });
    ctx.add_glyph_rasterizer(rasterizer.with_priority(FontPriority::Highest));
}

fn draw(cluster: &str, size: f32) -> Option<RasterizedGlyph> {
    // SAFETY: ogni puntatore passato è valido per la durata della chiamata; gli oggetti creati
    // vengono controllati e rilasciati da `Owned`; il contesto scrive solo in `pixels`,
    // che ha esattamente `width * height * 4` byte e vive più a lungo di lui.
    unsafe {
        let name = Owned::new(CFStringCreateWithCString(ptr::null(), c"AppleColorEmoji".as_ptr(), UTF8))?;
        let font = Owned::new(CTFontCreateWithName(name.0, size as f64, ptr::null()))?;
        let text = Owned::new(CFStringCreateWithBytes(ptr::null(), cluster.as_ptr(), cluster.len() as isize, UTF8, 0))?;
        let (key, value) = (kCTFontAttributeName, font.0);
        let attributes = Owned::new(CFDictionaryCreate(
            ptr::null(), &key, &value, 1, &kCFTypeDictionaryKeyCallBacks, &kCFTypeDictionaryValueCallBacks,
        ))?;
        let attributed = Owned::new(CFAttributedStringCreate(ptr::null(), text.0, attributes.0))?;
        let line = Owned::new(CTLineCreateWithAttributedString(attributed.0))?;
        let (mut ascent, mut descent, mut leading) = (0.0, 0.0, 0.0);
        let advance = CTLineGetTypographicBounds(line.0, &mut ascent, &mut descent, &mut leading);
        if !(1.0..2000.0).contains(&advance) {
            return None;
        }
        // Qualche faccina sporge dal suo spazio, come quella che fa il saluto.
        let side = (size * 0.15).ceil();
        let (width, height) = (advance.ceil() as usize + 2 * side as usize, (ascent + descent).ceil() as usize + 2);
        let mut pixels = vec![0u8; width * height * 4];
        let space = Owned::new(CGColorSpaceCreateDeviceRGB())?;
        let context = Owned::new(CGBitmapContextCreate(
            pixels.as_mut_ptr().cast(), width, height, 8, width * 4, space.0, PREMULTIPLIED_LAST,
        ))?;
        let baseline = descent.ceil() + 1.0;
        CGContextSetTextPosition(context.0, f64::from(side), baseline);
        CTLineDraw(line.0, context.0);
        drop(context);

        let colors = pixels.chunks_exact(4).map(|p| Color32::from_rgba_premultiplied(p[0], p[1], p[2], p[3])).collect();
        Some(RasterizedGlyph {
            bitmap: GlyphBitmap {
                image: ColorImage::new([width, height], colors),
                offset_px: vec2(-side, baseline as f32 - height as f32),
                is_color: true,
            },
            advance_px: advance as f32,
        })
    }
}

/// I nomi che macOS dà alle emoji nella lingua scelta: servono per la ricerca.
fn names() -> &'static HashMap<String, String> {
    static NAMES: [OnceLock<HashMap<String, String>>; 2] = [OnceLock::new(), OnceLock::new()];
    let english = crate::lang::english();
    NAMES[usize::from(english)].get_or_init(|| {
        let folder = if english { "en" } else { "it" };
        let path = format!("/System/Library/PrivateFrameworks/CoreEmoji.framework/Versions/A/Resources/{folder}.lproj/AppleName.strings");
        let url = NSURL::fileURLWithPath(&NSString::from_str(&path));
        // SAFETY: il file di sistema contiene solo coppie di testi; se manca, la ricerca usa i nomi inglesi.
        let found = unsafe { NSDictionary::<NSString, NSString>::dictionaryWithContentsOfURL_error(&url) };
        let Ok(found) = found else { return HashMap::new() };
        let (keys, values) = found.to_vecs();
        keys.iter().zip(&values).map(|(k, v)| (k.to_string(), v.to_string().to_lowercase())).collect()
    })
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
            let others = recent.split(' ').filter(|e| e != emoji);
            let list: Vec<&str> = std::iter::once(emoji.as_str()).chain(others).take(24).collect();
            let _ = self.hub.store.set_setting(RECENT, &list.join(" "));
        }
        chosen
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
