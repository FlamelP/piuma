//! La chiamata in corso, in una finestra piccola che resta sopra a tutto. Si trascina dove serve; con il video si può anche rimpicciolire.

use std::time::Duration;

use eframe::egui::{self, Align, Align2, Color32, CornerRadius, Frame, Layout, Rect, RichText, Sense, Ui, pos2, vec2};
use egui_phosphor::regular as icon;

use super::App;
use super::chat::round_button;
use super::theme::{Theme, bold, bold_font};
use crate::actions::Action;
use crate::calls::{Call, ME, OTHER, Stage};

const ANSWER: Color32 = Color32::from_rgb(0x1B, 0x7A, 0x3D);
const HANG_UP: Color32 = Color32::from_rgb(0xB3, 0x26, 0x1E);
const GAP: f32 = 6.0;
const MARGIN: i8 = 14;

impl App {
    pub fn call_card(&mut self, ui: &mut Ui) {
        let Some(call) = self.hub.calls.current() else {
            self.live.clear();
            // La prossima chiamata ricompare al suo posto, con la misura da rifare.
            (self.call_place, self.call_height, self.call_devices) = (None, 0.0, false);
            return;
        };
        // Mentre si parla non si ascolta altro.
        if call.stage != Stage::Incoming {
            if let Some(player) = self.player.as_ref().filter(|p| !p.paused()) {
                player.toggle();
            }
            if let Some(film) = self.film.as_mut().filter(|f| f.playing) {
                film.toggle();
            }
        }
        for (who, image) in self.hub.calls.take_pictures() {
            match (image, self.live.get_mut(&who)) {
                (Some(image), Some(texture)) => texture.set(image, egui::TextureOptions::LINEAR),
                (Some(image), None) => drop(self.live.insert(who.clone(), ui.ctx().load_texture(who, image, egui::TextureOptions::LINEAR))),
                (None, _) => drop(self.live.remove(&who)),
            }
        }
        let t = Theme::of(ui);
        let state = self.call_state(ui, &call);
        let group = self.hub.store.chat(&call.account, &call.chat).is_some_and(|c| c.is_group());
        let film = call.video && call.stage != Stage::Incoming;
        let ctx = ui.ctx().clone();
        let mut asked = (None, false);
        if ctx.embed_viewports() {
            // Nelle prove c'è una finestra sola: la chiamata ci sta dentro.
            let room = ctx.content_rect().size();
            let width = self.call_width(film, room);
            egui::Area::new(egui::Id::unique("chiamata"))
                .order(egui::Order::Foreground)
                .pivot(Align2::CENTER_TOP)
                .default_pos(pos2(room.x / 2.0, 14.0))
                .movable(true)
                .constrain(true)
                .show(&ctx, |ui| {
                    Frame::popup(ui.style()).fill(t.page).corner_radius(16).inner_margin(MARGIN).show(ui, |ui| asked = self.call_body(ui, &call, &state, film, group, width));
                });
        } else {
            asked = self.call_window(&ctx, &call, &state, film, group);
        }
        self.call_small ^= asked.1;
        if let Some(action) = asked.0 {
            self.act(&call.account, action);
        }
    }

    fn call_width(&self, film: bool, room: egui::Vec2) -> f32 {
        if film && !self.call_small { (room.x - 80.0).min((room.y - 190.0) * 4.0 / 3.0).clamp(420.0, 860.0) } else { 420.0 }
    }

    /// Una finestra sua, sopra alle altre app: si sposta su tutto lo schermo, anche su un altro monitor.
    fn call_window(&mut self, ctx: &egui::Context, call: &Call, state: &str, film: bool, group: bool) -> (Option<Action>, bool) {
        let id = egui::ViewportId::from_hash_of("chiamata");
        let monitor = ctx.input(|i| i.viewport().monitor_size).unwrap_or(vec2(1280.0, 800.0));
        let width = self.call_width(film, monitor);
        let edge = f32::from(MARGIN) * 2.0;
        let guess = 44.0 + if film { width * 0.75 + 4.0 + 2.0 * ctx.global_style().spacing.item_spacing.y } else { 0.0 };
        let size = vec2(width + edge, if self.call_height > 0.0 { self.call_height } else { guess } + edge);
        let place = *self.call_place.get_or_insert(pos2((monitor.x - size.x) / 2.0, 60.0));
        let builder = egui::ViewportBuilder::default()
            .with_title(t!("Chiamata", "Call"))
            .with_position(place)
            .with_inner_size(size)
            .with_resizable(false)
            .with_active(false)
            .with_always_on_top()
            .with_fullsize_content_view(true)
            .with_title_shown(false)
            .with_titlebar_shown(false)
            .with_titlebar_buttons_shown(false);
        let mut asked = (None, false);
        let mut height = 0.0;
        ctx.show_viewport_immediate(id, builder, |ui, _| {
            let t = Theme::of(ui);
            let whole = ui.ctx().content_rect();
            ui.painter().rect_filled(whole, 0.0, t.page);
            // Prima dei pulsanti, così loro stanno sopra e tutto il resto trascina.
            let grip = ui.interact(whole, egui::Id::unique("sposta-chiamata"), Sense::drag());
            if grip.drag_started() {
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
            } else if grip.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
            }
            let mut inside = ui.new_child(egui::UiBuilder::new().max_rect(whole.shrink(f32::from(MARGIN))));
            asked = self.call_body(&mut inside, call, state, film, group, width);
            height = inside.min_rect().height();
        });
        #[cfg(target_os = "macos")]
        crate::notify::everywhere(t!("Chiamata", "Call"));
        // Al prossimo disegno la finestra prende l'altezza giusta, anche dopo aver cambiato misura.
        if asked.1 {
            self.call_height = 0.0;
            ctx.request_repaint();
        } else if (height - self.call_height).abs() > 0.5 {
            self.call_height = height;
            ctx.request_repaint();
        }
        asked
    }

    /// Video, nome e pulsanti. Restituisce che cosa si è chiesto e se cambiare misura.
    fn call_body(&mut self, ui: &mut Ui, call: &Call, state: &str, film: bool, group: bool, width: f32) -> (Option<Action>, bool) {
        let t = Theme::of(ui);
        let mut asked = (None, false);
        ui.set_width(width);
        if film {
            self.faces(ui, call, group, width);
            ui.add_space(4.0);
        }
        ui.allocate_ui_with_layout(vec2(width, 44.0), Layout::left_to_right(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 10.0;
            let (face, _) = ui.allocate_exact_size(vec2(44.0, 44.0), Sense::hover());
            self.portrait(ui, face, &call.account, &call.chat, &call.name);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                asked.0 = buttons(ui, &t, call, group);
                if call.stage != Stage::Incoming && !call.agent {
                    let (fill, ink) = if self.call_devices { (t.ink, t.page) } else { (t.incoming, t.ink) };
                    self.call_devices ^= round_button(ui, icon::SLIDERS_HORIZONTAL, t!("Scegli i dispositivi", "Choose devices"), fill, ink).clicked();
                }
                if film {
                    let (glyph, name) = if self.call_small { (icon::ARROWS_OUT_SIMPLE, t!("Ingrandisci", "Enlarge")) } else { (icon::ARROWS_IN_SIMPLE, t!("Rimpicciolisci", "Shrink")) };
                    asked.1 = round_button(ui, glyph, name, t.incoming, t.ink).clicked();
                }
                ui.with_layout(Layout::top_down(Align::Min), |ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.add(egui::Label::new(bold(&call.name, 15.0).color(t.ink)).truncate().selectable(false));
                    ui.add(egui::Label::new(RichText::new(state).size(13.0).color(t.soft)).truncate().selectable(false));
                });
            });
        });
        if self.call_devices && !call.agent {
            if call.stage == Stage::Talking && crate::queue::tacitus(&call.account) {
                self.volumes(ui, call, group);
            }
            self.device_lists(ui, call.video);
        }
        asked
    }

    /// Quanto forte si sente ogni persona.
    fn volumes(&self, ui: &mut Ui, call: &Call, group: bool) {
        let t = Theme::of(ui);
        let me = self.hub.store.setting(&format!("me {}", call.account)).unwrap_or_default();
        let people = if group { self.hub.live(&call.account, &call.chat).in_call } else { vec![call.chat.clone()] };
        ui.label(RichText::new(t!("Volume", "Volume")).size(13.0).color(t.soft));
        for person in people.iter().filter(|who| **who != me) {
            let name = self.hub.store.name(&call.account, person);
            let mut volume = self.hub.calls.volume(person) * 100.0;
            ui.horizontal(|ui| {
                let (space, _) = ui.allocate_exact_size(vec2(150.0, 24.0), Sense::hover());
                super::theme::line(ui, &name, space.left_center() - vec2(0.0, 8.0), space.right(), egui::FontId::proportional(13.0), t.ink);
                let slider = ui.add(egui::Slider::new(&mut volume, 0.0..=200.0).suffix("%").fixed_decimals(0));
                let label = tf!("Volume di {name}", "{name}'s volume");
                slider.widget_info(|| egui::WidgetInfo::slider(true, f64::from(volume), &label));
                if slider.changed() {
                    self.hub.calls.set_volume(person, volume / 100.0);
                }
            });
        }
    }

    fn call_state(&self, ui: &Ui, call: &Call) -> String {
        let label = self.label(&call.account);
        match (call.stage, call.since) {
            (Stage::Incoming, _) if call.video => tf!("Videochiamata su {label}", "Video call on {label}"),
            (Stage::Incoming, _) => tf!("Chiamata su {label}", "Call on {label}"),
            (Stage::Calling | Stage::Connecting, _) if call.link => t!("Link inviato: gli altri entrano da lì", "Link sent: the others join from there").into(),
            (Stage::Calling, _) => tf!("Chiamo da {label}", "Calling from {label}"),
            (Stage::Ringing, _) => t!("Sta squillando", "Ringing").into(),
            (Stage::Talking, _) if call.asked => t!("Chiede di passare al video", "Asks to switch to video").into(),
            (Stage::Talking, Some(since)) => {
                ui.ctx().request_repaint_after(Duration::from_millis(500));
                let seconds = since.elapsed().as_secs();
                let mut time = format!("{}:{:02}", seconds / 60, seconds % 60);
                if call.sharing {
                    time += t!(", mostri lo schermo", ", sharing your screen");
                }
                if call.agent {
                    return tf!("{time}, parla un'AI", "{time}, an AI is speaking");
                }
                match call.people {
                    0 => time,
                    1 => t!("Aspetti che entri qualcuno", "Waiting for someone to join").into(),
                    people => tf!("{time}, {people} persone", "{time}, {people} people"),
                }
            }
            _ => t!("Mi collego", "Connecting").into(),
        }
    }

    /// Un riquadro per persona; il proprio sta piccolo nell'angolo.
    fn faces(&mut self, ui: &mut Ui, call: &Call, group: bool, width: f32) {
        let t = Theme::of(ui);
        let (rect, _) = ui.allocate_exact_size(vec2(width, width * 0.75), Sense::hover());
        let mut others: Vec<String> = self.live.keys().filter(|who| *who != ME).cloned().collect();
        others.sort();
        if others.is_empty() {
            ui.painter().rect_filled(rect, 12.0, t.incoming);
            let face = Rect::from_center_size(rect.center(), vec2(96.0, 96.0));
            self.portrait(ui, face, &call.account, &call.chat, &call.name);
        }
        let columns = (others.len() as f32).sqrt().ceil().max(1.0) as usize;
        let rows = others.len().div_ceil(columns).max(1);
        let tile = vec2((rect.width() - GAP * (columns - 1) as f32) / columns as f32, (rect.height() - GAP * (rows - 1) as f32) / rows as f32);
        for (index, who) in others.iter().enumerate() {
            let at = vec2((index % columns) as f32 * (tile.x + GAP), (index / columns) as f32 * (tile.y + GAP));
            let place = Rect::from_min_size(rect.min + at, tile);
            // Lo spazio che avanza resta scuro: tagliare il video nasconderebbe qualcuno.
            ui.painter().rect_filled(place, 12.0, Color32::BLACK);
            let Some(texture) = self.live.get(who) else { continue };
            let size = texture.resolution_vec2();
            let (fit, fill) = ((tile.x / size.x).min(tile.y / size.y), (tile.x / size.x).max(tile.y / size.y));
            if fill < fit * 1.1 {
                // Per pochi punti di differenza si riempie il riquadro, senza strisce.
                super::chat::paint_cropped(ui, texture, place, 12);
            } else {
                egui::Image::new(texture).paint_at(ui, Rect::from_center_size(place.center(), size * fit));
            }
            // Su Tacitus una persona può mostrare anche lo schermo, e ha un riquadro per dispositivo.
            let (person, screen) = (who.split('/').next().unwrap_or(who), who.ends_with("/schermo"));
            if group && person != OTHER || screen {
                let name = if person == OTHER { call.name.clone() } else { self.hub.store.name(&call.account, person) };
                let name = if screen { tf!("Schermo di {name}", "{name}'s screen") } else { name };
                let name = ui.painter().layout_no_wrap(name, bold_font(13.0), Color32::WHITE);
                let tag = Rect::from_min_size(pos2(place.left() + 8.0, place.bottom() - name.size().y - 16.0), name.size() + vec2(16.0, 8.0));
                ui.painter().rect_filled(tag, 8.0, Color32::from_black_alpha(170));
                ui.painter().galley(tag.min + vec2(8.0, 4.0), name, Color32::WHITE);
            }
        }
        if let Some(texture) = self.live.get(ME) {
            let size = texture.resolution_vec2();
            let small = vec2(1.0, size.y / size.x.max(1.0)) * (rect.width() * 0.2).max(96.0);
            let place = Rect::from_min_size(rect.right_bottom() - small - vec2(10.0, 10.0), small);
            ui.painter().rect_filled(place.expand(2.0), CornerRadius::same(11), t.page);
            // Allo specchio, come ci si aspetta di vedersi.
            let mirror = Rect::from_min_max(pos2(1.0, 0.0), pos2(0.0, 1.0));
            egui::Image::new(texture).uv(mirror).corner_radius(9).paint_at(ui, place);
        }
    }
}

/// Da destra a sinistra: chiudere sta sempre nello stesso posto.
fn buttons(ui: &mut Ui, t: &Theme, call: &Call, group: bool) -> Option<Action> {
    let mut action = None;
    let incoming = call.stage == Stage::Incoming;
    if round_button(ui, icon::PHONE_DISCONNECT, if incoming { t!("Rifiuta", "Decline") } else { t!("Riaggancia", "Hang up") }, HANG_UP, Color32::WHITE).clicked() {
        action = Some(Action::HangUp);
    }
    if incoming {
        if call.video && round_button(ui, icon::VIDEO_CAMERA, t!("Rispondi con il video", "Answer with video"), ANSWER, Color32::WHITE).clicked() {
            action = Some(Action::Answer { camera: true, agent: false });
        }
        let (name, fill, ink) = if call.video { (t!("Rispondi senza fotocamera", "Answer without camera"), t.incoming, t.ink) } else { (t!("Rispondi", "Answer"), ANSWER, Color32::WHITE) };
        if round_button(ui, icon::PHONE, name, fill, ink).clicked() {
            action = Some(Action::Answer { camera: false, agent: false });
        }
        return action;
    }
    let (glyph, name) = if call.muted { (icon::MICROPHONE_SLASH, t!("Riaccendi il microfono", "Turn the microphone on")) } else { (icon::MICROPHONE, t!("Spegni il microfono", "Turn the microphone off")) };
    if round_button(ui, glyph, name, t.incoming, t.ink).clicked() {
        action = Some(Action::Microphone { on: call.muted });
    }
    if call.agent {
        if round_button(ui, icon::USER_SWITCH, t!("Parla tu", "Take over"), ANSWER, Color32::WHITE).clicked() {
            action = Some(Action::Agent { on: false });
        }
        return action;
    }
    // Una chiamata di gruppo nata a voce resta a voce: WhatsApp non la fa cambiare da qui. Su Tacitus invece si può.
    if call.stage == Stage::Talking && (call.video || !group || !call.chat.ends_with("@g.us")) {
        let (glyph, name) = match (call.camera, call.asked) {
            (true, _) => (icon::VIDEO_CAMERA, t!("Spegni la fotocamera", "Turn the camera off")),
            (false, true) => (icon::VIDEO_CAMERA_SLASH, t!("Accetta il video", "Accept video")),
            (false, false) => (icon::VIDEO_CAMERA_SLASH, t!("Accendi la fotocamera", "Turn the camera on")),
        };
        let (fill, ink) = if call.asked && !call.camera { (ANSWER, Color32::WHITE) } else { (t.incoming, t.ink) };
        if round_button(ui, glyph, name, fill, ink).clicked() {
            action = Some(Action::Camera { on: !call.camera });
        }
    }
    if call.stage == Stage::Talking && crate::queue::tacitus(&call.account) {
        let (name, fill, ink) = if call.sharing { (t!("Smetti di condividere lo schermo", "Stop sharing your screen"), t.ink, t.page) } else { (t!("Condividi lo schermo", "Share your screen"), t.incoming, t.ink) };
        if round_button(ui, icon::MONITOR_ARROW_UP, name, fill, ink).clicked() {
            action = Some(Action::Share { on: !call.sharing });
        }
    }
    action
}
