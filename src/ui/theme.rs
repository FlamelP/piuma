//! Colori, caratteri e pezzi comuni. L'impianto ricorda Beeper; ogni account ha un suo colore.

use std::fs::File;

use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, FontTweak, Painter, Rect,
    Response, RichText, Sense, Stroke, TextStyle, Ui, Vec2, epaint::text::VariationCoords, vec2,
};
use egui_phosphor::regular as icon;

use crate::store::Network;

pub const COVERS: [((&str, &str), Color32); 6] = [
    (("Blu", "Blue"), Color32::from_rgb(0x2B, 0x5C, 0xE6)),
    (("Verde", "Green"), Color32::from_rgb(0x14, 0x7A, 0x4B)),
    (("Carminio", "Crimson"), Color32::from_rgb(0xA3, 0x26, 0x3B)),
    (("Ocra", "Ochre"), Color32::from_rgb(0x8A, 0x5A, 0x00)),
    (("Prugna", "Plum"), Color32::from_rgb(0x6B, 0x35, 0x73)),
    (("Petrolio", "Teal"), Color32::from_rgb(0x0F, 0x62, 0x73)),
];

#[derive(Clone, Copy)]
pub struct Theme {
    pub dark: bool,
    pub page: Color32,
    pub side: Color32,
    pub ink: Color32,
    pub soft: Color32,
    pub line: Color32,
    pub incoming: Color32,
    pub danger: Color32,
}

impl Theme {
    pub fn of(ui: &Ui) -> Self {
        Self::new(ui.visuals().dark_mode)
    }

    fn new(dark: bool) -> Self {
        let c = Color32::from_rgb;
        if dark {
            Self {
                dark,
                page: c(0x00, 0x00, 0x00),
                side: c(0x23, 0x23, 0x25),
                ink: c(0xF2, 0xF2, 0xF4),
                soft: c(0xA6, 0xA6, 0xAD),
                line: c(0x3A, 0x3A, 0x3E),
                incoming: c(0x26, 0x26, 0x2A),
                danger: c(0xFF, 0x8F, 0x8F),
            }
        } else {
            Self {
                dark,
                page: c(0xFF, 0xFF, 0xFF),
                side: c(0xF0, 0xF0, 0xF2),
                ink: c(0x1A, 0x1A, 0x1D),
                soft: c(0x5C, 0x5C, 0x64),
                line: c(0xDA, 0xDA, 0xDE),
                incoming: c(0xEB, 0xEB, 0xEE),
                danger: c(0xB4, 0x23, 0x18),
            }
        }
    }

    /// Il pallino di chi è in linea.
    pub fn online(&self) -> Color32 {
        if self.dark { Color32::from_rgb(0x3D, 0xD2, 0x7A) } else { Color32::from_rgb(0x15, 0x80, 0x3D) }
    }

    /// Riga scelta o sotto il puntatore.
    pub fn wash(&self, strong: bool) -> Color32 {
        self.side.lerp_to_gamma(self.ink, if strong { 0.13 } else { 0.06 })
    }

    /// Nei gruppi ogni persona ha sempre lo stesso colore per il nome.
    pub fn person(&self, id: &str) -> Color32 {
        Self::pick(id, self.dark)
    }

    /// Lo stesso colore, scuro quanto basta per scriverci sopra in bianco.
    pub fn face(id: &str) -> Color32 {
        Self::pick(id, false)
    }

    fn pick(id: &str, bright: bool) -> Color32 {
        const DARK: [u32; 8] = [0xF2D04B, 0xF08A5D, 0x7CC6F2, 0x8FD694, 0xE79AD0, 0xB9A7F5, 0x6FD6CB, 0xFF9C9C];
        const LIGHT: [u32; 8] = [0x7A5B00, 0xA8431A, 0x1B5E91, 0x22692B, 0x97317A, 0x5B3FB5, 0x0B6660, 0xB03045];
        // FNV-1a, con i bit alti riportati in basso: nomi simili prendono colori diversi.
        let hash = id.bytes().fold(0x811C_9DC5u32, |h, b| (h ^ b as u32).wrapping_mul(0x0100_0193));
        let hash = hash ^ (hash >> 15);
        let color = if bright { DARK } else { LIGHT }[hash as usize % 8];
        Color32::from_rgb((color >> 16) as u8, (color >> 8) as u8, color as u8)
    }

    /// Azioni scritte come testo.
    pub fn accent(&self) -> Color32 {
        self.cover_text(COVERS[0].1)
    }

    /// L'azzurro delle spunte di lettura: si stacca dal bianco delle altre e da ogni colore di nuvoletta.
    pub fn read(&self, dyed: bool) -> Color32 {
        if dyed || self.dark { Color32::from_rgb(0x62, 0xD2, 0xFF) } else { Color32::from_rgb(0x0B, 0x74, 0xD1) }
    }

    /// Colore della copertina leggibile come testo.
    pub fn cover_text(&self, cover: Color32) -> Color32 {
        if self.dark { cover.lerp_to_gamma(Color32::WHITE, 0.55) } else { cover }
    }
}

/// I file di sistema si mappano invece di leggerli: le parti non usate non occupano memoria.
pub fn system_font(path: &str) -> Option<&'static [u8]> {
    let file = File::open(path).ok()?;
    // SAFETY: file di sistema in sola lettura, che non cambia mentre Piuma è aperta.
    let map = unsafe { memmap2::Mmap::map(&file) }.ok()?;
    Some(Box::leak(Box::new(map)))
}

pub fn install(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    // Fuori dal Mac: Segoe su Windows, il carattere più comune su Linux.
    if !crate::system::MAC {
        const SETS: [(&str, &str); 4] = [
            ("C:\\Windows\\Fonts\\segoeui.ttf", "C:\\Windows\\Fonts\\seguisb.ttf"),
            ("/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf", "/usr/share/fonts/truetype/noto/NotoSans-Bold.ttf"),
            ("/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf", "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf"),
            ("/usr/share/fonts/TTF/DejaVuSans.ttf", "/usr/share/fonts/TTF/DejaVuSans-Bold.ttf"),
        ];
        if let Some((plain, bold)) = SETS.iter().find_map(|(plain, bold)| Some((system_font(plain)?, system_font(bold)?))) {
            fonts.font_data.insert("sf".into(), FontData::from_static(plain).into());
            fonts.font_data.insert("sf-bold".into(), FontData::from_static(bold).into());
            fonts.families.entry(FontFamily::Proportional).or_default().insert(0, "sf".into());
        }
        for (name, path) in [("world", "C:\\Windows\\Fonts\\msyh.ttc"), ("world", "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc")] {
            if let Some(bytes) = system_font(path) {
                fonts.font_data.insert(name.into(), FontData::from_static(bytes).into());
                fonts.families.entry(FontFamily::Proportional).or_default().push(name.into());
            }
        }
    }
    if let Some(bytes) = system_font("/System/Library/Fonts/SFNS.ttf") {
        for (name, weight) in [("sf", 400.0), ("sf-bold", 640.0)] {
            let tweak = FontTweak { coords: VariationCoords::new([(b"wght", weight)]), ..Default::default() };
            fonts.font_data.insert(name.into(), FontData::from_static(bytes).tweak(tweak).into());
        }
        fonts.families.entry(FontFamily::Proportional).or_default().insert(0, "sf".into());
    }
    // Alfabeti che il carattere principale non copre (arabo, cinese, giapponese…).
    if let Some(bytes) = system_font("/System/Library/Fonts/Supplemental/Arial Unicode.ttf") {
        fonts.font_data.insert("world".into(), FontData::from_static(bytes).into());
        fonts.families.entry(FontFamily::Proportional).or_default().push("world".into());
    }
    egui_phosphor::add_to_fonts(&mut fonts, egui_phosphor::Variant::Regular);
    let mut bold = fonts.families[&FontFamily::Proportional].clone();
    if fonts.font_data.contains_key("sf-bold") {
        bold.insert(0, "sf-bold".into());
    }
    fonts.families.insert(FontFamily::Name("bold".into()), bold);
    ctx.set_fonts(fonts);

    for (kind, dark) in [(egui::Theme::Light, false), (egui::Theme::Dark, true)] {
        let t = Theme::new(dark);
        ctx.style_mut_of(kind, |style| {
            style.text_styles = [
                (TextStyle::Heading, bold_font(17.0)),
                (TextStyle::Body, FontId::proportional(14.0)),
                (TextStyle::Button, FontId::proportional(13.5)),
                (TextStyle::Small, FontId::proportional(12.0)),
                (TextStyle::Monospace, FontId::monospace(13.0)),
            ]
            .into();
            style.spacing.item_spacing = vec2(8.0, 6.0);
            style.spacing.button_padding = vec2(10.0, 5.0);
            style.spacing.interact_size.y = 28.0;
            style.spacing.scroll = egui::style::ScrollStyle::floating();
            style.spacing.scroll.fade.strength = 0.0;
            style.animation_time = 0.12;
            let v = &mut style.visuals;
            v.panel_fill = t.page;
            v.window_fill = if dark { t.incoming } else { t.page };
            v.extreme_bg_color = if dark { t.wash(true) } else { t.page };
            v.faint_bg_color = t.side;
            v.override_text_color = Some(t.ink);
            v.weak_text_color = Some(t.soft);
            v.hyperlink_color = t.cover_text(COVERS[0].1);
            v.error_fg_color = t.danger;
            v.selection.bg_fill = if dark { Color32::from_rgb(0x3C, 0x5F, 0xB5) } else { Color32::from_rgb(0xBF, 0xD0, 0xF5) };
            v.selection.stroke = Stroke::new(1.0, t.ink);
            v.window_stroke = Stroke::new(1.0, t.line);
            v.window_corner_radius = CornerRadius::same(12);
            v.menu_corner_radius = CornerRadius::same(12);
            v.popup_shadow = egui::Shadow { offset: [0, 4], blur: 14, spread: 0, color: Color32::from_black_alpha(if dark { 110 } else { 38 }) };
            v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, t.line);
            v.text_cursor.stroke = Stroke::new(2.0, t.cover_text(COVERS[0].1));
            let hover = t.side.lerp_to_gamma(t.ink, if dark { 0.17 } else { 0.10 });
            let press = t.side.lerp_to_gamma(t.ink, if dark { 0.24 } else { 0.18 });
            for (w, fill) in [
                (&mut v.widgets.inactive, t.side.lerp_to_gamma(t.ink, 0.07)),
                (&mut v.widgets.hovered, hover),
                (&mut v.widgets.active, press),
                (&mut v.widgets.open, hover),
            ] {
                w.bg_fill = fill;
                w.weak_bg_fill = fill;
                w.bg_stroke = Stroke::NONE;
                w.corner_radius = CornerRadius::same(8);
                w.expansion = 0.0;
            }
        });
    }
}

pub fn bold_font(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("bold".into()))
}

pub fn bold(text: impl Into<String>, size: f32) -> RichText {
    RichText::new(text).font(bold_font(size))
}

/// Pulsante con sola icona; `name` è il nome letto al passaggio e dalle tecnologie assistive.
pub fn icon_button(ui: &mut Ui, glyph: &str, name: &str) -> Response {
    icon_button_on(ui, glyph, name, Theme::of(ui).soft, None)
}

pub fn icon_button_on(ui: &mut Ui, glyph: &str, name: &str, color: Color32, hover: Option<Color32>) -> Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(32.0), Sense::click());
    let fill = hover.unwrap_or(ui.visuals().widgets.hovered.weak_bg_fill);
    if response.hovered() || response.has_focus() {
        ui.painter().rect_filled(rect, 16.0, fill);
    }
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, glyph, FontId::proportional(18.0), color);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, name));
    response.on_hover_text(name)
}

/// Pulsante con sola icona che resta acceso.
pub fn toggle_button(ui: &mut Ui, glyph: &str, name: &str, on: bool) -> Response {
    let t = Theme::of(ui);
    if on {
        let rect = egui::Rect::from_min_size(ui.cursor().min, Vec2::splat(32.0));
        ui.painter().rect_filled(rect, 16.0, t.wash(true));
    }
    let response = icon_button_on(ui, glyph, name, if on { t.ink } else { t.soft }, None);
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, on, name));
    response
}

/// Casella di spunta: piena quando è attiva, con il bordo ben visibile quando non lo è.
pub fn check(ui: &mut Ui, on: &mut bool, text: &str) -> bool {
    const SIDE: f32 = 18.0;
    let t = Theme::of(ui);
    let width = ui.available_width() - CHECK_INDENT;
    let galley = ui.painter().layout(text.into(), FontId::proportional(14.0), t.ink, width);
    let size = vec2(CHECK_INDENT + galley.size().x, galley.size().y.max(SIDE) + 8.0);
    let (rect, mut response) = ui.allocate_exact_size(size, Sense::click());
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
    }
    // La casella sta sulla prima riga, anche se il testo va a capo.
    let row = galley.rows.first().map_or(SIDE, |row| row.height());
    let top = rect.top() + 4.0 + (galley.size().y.max(SIDE) - galley.size().y) / 2.0;
    let square = Rect::from_center_size(egui::pos2(rect.left() + SIDE / 2.0, top + row / 2.0), Vec2::splat(SIDE));
    if *on {
        ui.painter().rect_filled(square, 5.0, COVERS[0].1);
        ui.painter().text(square.center() - vec2(0.0, 1.0), Align2::CENTER_CENTER, icon::CHECK, bold_font(13.0), Color32::WHITE);
    } else {
        ui.painter().rect_stroke(square, 5.0, Stroke::new(1.5, t.soft), egui::StrokeKind::Inside);
    }
    if response.has_focus() {
        ui.painter().rect_stroke(square.expand(3.0), 7.0, Stroke::new(2.0, t.ink), egui::StrokeKind::Inside);
    }
    ui.painter().galley(egui::pos2(rect.left() + CHECK_INDENT, top), galley, t.ink);
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, true, *on, text));
    response.changed()
}

/// Dove comincia il testo accanto a una casella.
pub const CHECK_INDENT: f32 = 27.0;

/// Pulsante principale, del colore della copertina.
pub fn primary(ui: &mut Ui, text: &str, cover: Color32, enabled: bool) -> bool {
    let button = egui::Button::new(bold(text, 13.5).color(Color32::WHITE)).fill(cover);
    ui.add_enabled(enabled, button).clicked()
}

/// Cerchio del colore dell'account con le iniziali della chat, quando non c'è la foto.
pub fn initials(painter: &Painter, rect: Rect, cover: Color32, title: &str) {
    painter.circle_filled(rect.center(), rect.height() / 2.0, cover);
    let letters: String = title.split_whitespace().filter_map(|w| w.chars().find(|c| c.is_alphanumeric())).take(2).collect();
    let text = if letters.is_empty() || title.starts_with('+') { icon::USER.to_string() } else { letters.to_uppercase() };
    painter.text(rect.center(), Align2::CENTER_CENTER, text, bold_font(rect.height() * 0.36), Color32::WHITE);
}

/// Tessera di un account: il suo colore e il simbolo della rete.
pub fn tile(painter: &Painter, rect: Rect, cover: Color32, network: Network) {
    painter.rect_filled(rect, rect.height() * 0.27, cover);
    let glyph = match network {
        Network::WhatsApp => icon::WHATSAPP_LOGO,
        Network::Telegram => icon::TELEGRAM_LOGO,
        Network::Tacitus => return column(painter, rect),
    };
    painter.text(rect.center(), Align2::CENTER_CENTER, glyph, FontId::proportional(rect.height() * 0.68), Color32::WHITE);
}

/// La colonna di Tacitus, a tratto come gli altri simboli. In piccolo resta l'essenziale: il resto si impasterebbe.
fn column(painter: &Painter, tile: Rect) {
    let side = tile.height() * 0.58;
    let corner = tile.center() - vec2(side, side) / 2.0;
    let width = (side * 0.08).max(1.0);
    let bar = |x: [f32; 2], y: [f32; 2]| {
        let at = |x: f32, y: f32| corner + vec2(x, y) * side;
        painter.rect_filled(Rect::from_min_max(at(x[0], y[0]), at(x[1], y[1])).expand(width / 2.0), width / 2.0, Color32::WHITE);
    };
    let (radius, large) = (0.115, side > 14.0);
    bar([0.04, 0.96], [0.03; 2]);
    for x in [0.04 + radius, 0.96 - radius] {
        let center = corner + vec2(x, 0.05 + radius) * side;
        if large {
            painter.circle_stroke(center, side * radius, egui::Stroke::new(width, Color32::WHITE));
        } else {
            painter.circle_filled(center, side * radius + width / 2.0, Color32::WHITE);
        }
    }
    if large {
        bar([0.3, 0.7], [0.05 + radius; 2]);
    }
    let flutes: &[f32] = if large { &[0.3, 0.5, 0.7] } else { &[0.38, 0.62] };
    for &x in flutes {
        bar([x; 2], [if large { 0.4 } else { 0.28 }, 0.77]);
    }
    bar([0.18, 0.82], [0.97; 2]);
}

pub fn count(unread: i64) -> String {
    match unread {
        n if n > 999 => "999+".into(),
        n if n > 0 => n.to_string(),
        _ => String::new(),
    }
}

/// Numero dei non letti, allineato a destra su `right`. Restituisce lo spazio occupato.
pub fn badge(painter: &Painter, right: egui::Pos2, text: &str, fill: Color32, ink: Color32) -> Rect {
    let width = if text.len() > 1 { 12.0 + 7.0 * text.len() as f32 } else { 18.0 };
    let rect = Rect::from_min_size(egui::pos2(right.x - width, right.y - 9.0), vec2(width, 18.0));
    painter.rect_filled(rect, 9.0, fill);
    painter.text(rect.center(), Align2::CENTER_CENTER, text, bold_font(11.0), ink);
    rect
}

/// Numero nella barra: sta sull'angolo, staccato dall'icona con un bordo del colore di fondo.
pub fn corner_badge(painter: &Painter, t: &Theme, corner: egui::Pos2, unread: i64) {
    let (fill, ink) = if t.dark { (Color32::WHITE, Color32::BLACK) } else { (t.ink, Color32::WHITE) };
    let text = count(unread);
    let width = if text.len() > 1 { 9.0 + 6.0 * text.len() as f32 } else { 15.0 };
    let rect = Rect::from_min_size(egui::pos2(corner.x - width, corner.y), vec2(width, 15.0));
    painter.rect_filled(rect.expand(2.0), 9.5, t.side);
    painter.rect_filled(rect, 7.5, fill);
    painter.text(rect.center(), Align2::CENTER_CENTER, text, bold_font(10.0), ink);
}

/// Una riga di testo, troncata con i puntini se non ci sta.
pub fn line(ui: &Ui, text: &str, at: egui::Pos2, right: f32, font: FontId, color: Color32) -> Rect {
    lines(ui, text, at, right, font, color, 1)
}

/// Come `line`, ma su più righe.
pub fn lines(ui: &Ui, text: &str, at: egui::Pos2, right: f32, font: FontId, color: Color32, rows: usize) -> Rect {
    let mut job = egui::text::LayoutJob::simple_singleline(text.replace('\n', " "), font, color);
    job.wrap = egui::text::TextWrapping::truncate_at_width((right - at.x).max(10.0));
    job.wrap.max_rows = rows;
    // Su più righe si va a capo tra le parole: un link non si spezza a metà.
    job.wrap.break_anywhere = rows == 1;
    job.break_on_newline = false;
    let galley = ui.painter().layout_job(job);
    let rect = Rect::from_min_size(at, galley.size());
    ui.painter().galley(at, galley, color);
    rect
}

/// Il riquadro degli avvisi che chiedono una scelta: più aria attorno che nei menu.
pub fn sheet(ui: &egui::Ui) -> egui::Frame {
    egui::Frame::popup(ui.style()).inner_margin(18.0)
}
