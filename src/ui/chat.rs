//! La conversazione aperta: intestazione, messaggi e fascia di scrittura.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use eframe::egui::text_selection::LabelSelectionState;
use eframe::egui::{
    self, Align, Color32, FontId, Frame, Id, Key, KeyboardShortcut, Layout, Margin, Modifiers, Rect, Response, RichText,
    ScrollArea, Sense, Stroke, TextEdit, Ui, UiBuilder, pos2, vec2,
};
use egui_phosphor::regular as icon;

use super::theme::{Theme, bold, bold_font, icon_button, line, primary};
use super::{App, Noise, PAGE, Panel, View, day, local, open_file, text};
use crate::actions::Action;
use crate::giphy;
use crate::scribe::Work;
use crate::audio::{Player, Recorder};
use crate::hub::{Consent, EVERYONE, Live, Member};
use crate::clip::Clip;
use crate::whatsapp::LinkCard;
use crate::store::{ChatRow, Kind, Msg, Network, Reaction, Reader, delivery, once, role};

/// "sta scrivendo…", finché l'avviso è recente.
pub fn typing(live: &Live, group: bool) -> Option<String> {
    let (name, recording, since) = live.typing.as_ref()?;
    if jiff::Timestamp::now().as_second() - since > 25 {
        return None;
    }
    let what = if *recording { t!("registra un vocale", "is recording a voice message") } else { t!("sta scrivendo", "is typing") };
    Some(if group && !name.is_empty() { format!("{name} {what}") } else { what.to_string() })
}

fn clock(seconds: u32) -> String {
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

fn is_picture(path: &Path) -> bool {
    let extension = path.extension().and_then(|e| e.to_str()).unwrap_or_default().to_lowercase();
    matches!(extension.as_str(), "jpg" | "jpeg" | "png" | "webp" | "gif")
}

/// Ciò che l'utente ha chiesto disegnando i messaggi; si esegue alla fine.
enum Wish {
    Act(Action),
    Reply(Msg),
    Edit(Msg),
    Forward(String),
    Copy(String),
    /// Fa suonare un adesivo, o lo ferma.
    Sound(Msg),
    /// Ascolta, mette in pausa oppure salta al punto indicato.
    Play(Msg, Option<f32>),
    Speed,
    Save(Msg),
    CopyImage(String),
    Zoom(String),
    OpenFile(String),
    Jump(String),
    Link(String),
    ConfirmRevoke(String),
    Transcribe(Msg),
}

/// "1:05": la durata, che WhatsApp mette al posto del testo.
fn is_clock(text: &str) -> bool {
    text.split_once(':').is_some_and(|(m, s)| !m.is_empty() && s.len() == 2 && m.chars().chain(s.chars()).all(|c| c.is_ascii_digit()))
}

/// Riempie il riquadro ritagliando al centro, senza deformare.
pub(super) fn paint_cropped(ui: &Ui, texture: &egui::TextureHandle, rect: Rect, corner: u8) {
    let size = texture.resolution_vec2();
    let (ratio, shown) = (size.y / size.x.max(1.0), rect.height() / rect.width());
    let part = if ratio > shown { vec2(1.0, shown / ratio) } else { vec2(ratio / shown, 1.0) };
    egui::Image::new(texture).uv(Rect::from_center_size(pos2(0.5, 0.5), part)).corner_radius(corner).paint_at(ui, rect);
}

/// Il tondo al centro di un'anteprima, con quello che succede facendo clic.
pub(super) fn badge(ui: &Ui, rect: Rect, response: &Response, glyph: &str) {
    let shade = if response.hovered() || response.has_focus() { 190 } else { 140 };
    ui.painter().circle_filled(rect.center(), 24.0, Color32::from_black_alpha(shade));
    ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, glyph, FontId::proportional(22.0), Color32::WHITE);
}

/// L'altoparlante nell'angolo di un adesivo che suona.
fn sound_mark(ui: &Ui, rect: Rect, response: &Response, glyph: &str, radius: f32) {
    let shade = if response.hovered() || response.has_focus() { 210 } else { 165 };
    let center = rect.right_bottom() - vec2(radius + 4.0, radius + 4.0);
    ui.painter().circle_filled(center, radius, Color32::from_black_alpha(shade));
    ui.painter().text(center, egui::Align2::CENTER_CENTER, glyph, FontId::proportional(radius * 1.15), Color32::WHITE);
}

/// Pulsante sopra la conversazione: riporta all'ultimo messaggio e dice quanti ne sono arrivati intanto.
fn to_bottom(ui: &mut Ui, area: Rect, news: usize) -> bool {
    let t = Theme::of(ui);
    let rect = Rect::from_center_size(area.right_bottom() - vec2(40.0, 34.0), vec2(38.0, 38.0));
    let name = match news {
        0 => t!("Vai all'ultimo messaggio", "Go to the latest message").to_string(),
        1 => t!("Vai all'ultimo messaggio, 1 nuovo", "Go to the latest message, 1 new").to_string(),
        _ => tf!("Vai all'ultimo messaggio, {news} nuovi", "Go to the latest message, {news} new"),
    };
    let response = ui.interact(rect, ui.scope_id().with("in fondo"), egui::Sense::click());
    let ring = if response.hovered() || response.has_focus() { t.ink } else { t.line };
    ui.painter().circle(rect.center(), 19.0, t.incoming, egui::Stroke::new(1.0, ring));
    ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, icon::ARROW_DOWN, FontId::proportional(18.0), t.ink);
    if news > 0 {
        super::theme::corner_badge(ui.painter(), &t, pos2(rect.right() + 4.0, rect.top() - 6.0), news as i64);
    }
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &name));
    response.on_hover_text(&name).clicked()
}

impl App {
    pub(super) fn conversation(&mut self, ui: &mut Ui) {
        let Some(chat) = self.open.clone() else {
            self.nothing_open(ui);
            return;
        };
        egui::Panel::top("testata")
            .show_separator_line(false)
            .frame(Frame::new().inner_margin(Margin { left: 12, right: 12, top: 8, bottom: 4 }))
            .show(ui, |ui| self.header(ui, &chat));
        let cover = self.cover(&chat.account);
        egui::Panel::bottom("scrivi")
            .show_separator_line(false)
            .frame(Frame::new().inner_margin(Margin { left: 12, right: 12, top: 6, bottom: 12 }))
            .show(ui, |ui| self.composer(ui, &chat, cover));
        self.elsewhere(ui, &chat);
        self.join_bar(ui, &chat);
        self.pin_bar(ui, &chat);
        if chat.role == crate::store::role::TELEGRAM_BOT
            && let Some(ad) = self.hub.live(&chat.account, &chat.id).ads.first()
        {
            self.bot_ad(ui, &chat, ad);
        }
        self.timeline(ui, &chat, cover);
        self.dropped(ui, &chat);
    }

    fn nothing_open(&mut self, ui: &mut Ui) {
        ui.vertical_centered(|ui| {
            ui.add_space(ui.available_height() * 0.36);
            if self.accounts.is_empty() {
                ui.heading(t!("Collega il primo account", "Connect your first account"));
                ui.weak(t!("Ogni account ha un colore: lo ritrovi accanto alle sue chat e nella fascia dove scrivi.", "Each account has a colour: you'll see it next to its chats and where you write."));
                ui.add_space(8.0);
                if primary(ui, t!("Collega WhatsApp", "Connect WhatsApp"), super::COVERS[0].1, true) {
                    self.add(Network::WhatsApp);
                }
            } else {
                ui.heading(t!("Scegli una chat", "Pick a chat"));
                ui.weak(t!("Cmd F cerca, Cmd freccia su e giù passa da una chat all'altra, Cmd N ne apre una nuova.", "Cmd F searches, Cmd up and down moves between chats, Cmd N starts a new one."));
            }
        });
    }

    fn header(&mut self, ui: &mut Ui, chat: &ChatRow) {
        let t = Theme::of(ui);
        let live = self.hub.live(&chat.account, &chat.id);
        let whatsapp = chat.network == Network::WhatsApp;
        let (area, _) = ui.allocate_exact_size(vec2(ui.available_width(), 73.0), Sense::hover());
        let status = if let Some(typing) = typing(&live, chat.is_group()) {
            typing
        } else if live.blocked {
            t!("Contatto bloccato", "Blocked contact").into()
        } else if let Some(group) = &live.group {
            let people = match group.total.max(group.members.len()) {
                0 => String::new(),
                1 => t!("1 persona", "1 person").into(),
                n => tf!("{n} persone", "{n} people"),
            };
            match group.members.iter().filter(|m| self.hub.here(&chat.account, m)).count() {
                0 => people,
                here => tf!("{people}, {here} in linea", "{people}, {here} online"),
            }
        } else {
            let known = super::presence(&live, true);
            // Finché non si sceglie, si dice perché manca; un clic sul nome porta al pulsante per accenderlo.
            let off = known.is_empty() && chat.id.ends_with("@s.whatsapp.net") && self.hub.store.setting("show_online").is_none();
            if off { t!("Ultimo accesso spento", "Last seen is off").into() } else { known }
        };
        // Foto e nome al centro, uno sotto l'altro; il nome apre le informazioni.
        let circle = Rect::from_center_size(pos2(area.center().x, area.top() + 20.0), vec2(40.0, 40.0));
        self.portrait(ui, circle, &chat.account, &chat.id, &chat.title);
        self.online_dot(ui, circle, &chat.account, &chat.id, t.page);
        self.enlargeable(ui, circle, Id::unique("foto-testata"), &chat.account, &chat.id, &chat.title);
        let one_line = |text: &str, font: FontId, color: Color32, width: f32| {
            let mut job = egui::text::LayoutJob::simple_singleline(text.into(), font, color);
            job.wrap = egui::text::TextWrapping::truncate_at_width(width);
            ui.painter().layout_job(job)
        };
        let room = area.width() - 210.0;
        let name = one_line(&chat.title, bold_font(14.0), t.ink, room.max(90.0));
        let note = one_line(&status, FontId::proportional(12.5), t.soft, (room - name.size().x).max(0.0));
        // Meglio niente che una scritta tagliata a metà.
        let whole = ui.painter().layout_no_wrap(status.clone(), FontId::proportional(12.5), t.soft).size().x;
        let note = if whole > room - name.size().x { one_line("", FontId::proportional(12.5), t.soft, 1.0) } else { note };
        let gap = if note.size().x < 1.0 { 0.0 } else { 8.0 };
        let caret = 16.0;
        let width = name.size().x + gap + note.size().x + caret + 24.0;
        let pill = Rect::from_center_size(pos2(area.center().x, area.top() + 58.0), vec2(width, 28.0));
        let response = ui.interact(pill, Id::unique("testata-nome"), Sense::click());
        let fill = if response.hovered() || response.has_focus() { t.wash(true) } else { t.side };
        ui.painter().rect_filled(pill, 14.0, fill);
        let start = pos2(pill.left() + 12.0, pill.center().y - name.size().y / 2.0);
        ui.painter().galley(start, name.clone(), t.ink);
        ui.painter().galley(pos2(start.x + name.size().x + gap, pill.center().y - note.size().y / 2.0), note, t.soft);
        let at = pos2(pill.right() - 9.0, pill.center().y);
        ui.painter().text(at, egui::Align2::RIGHT_CENTER, icon::CARET_RIGHT, FontId::proportional(12.0), t.soft);
        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, t!("Informazioni sulla chat", "Chat info")));
        if response.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            self.toggle_panel(Panel::Info);
        }
        let corner = Rect::from_min_size(pos2(area.right() - 108.0, area.top()), vec2(108.0, 32.0));
        let mut tools = ui.new_child(UiBuilder::new().max_rect(corner).layout(Layout::right_to_left(Align::Center)));
        if whatsapp && icon_button(&mut tools, icon::STAR, t!("Messaggi importanti", "Starred messages")).clicked() {
            self.toggle_panel(Panel::Starred);
        }
        if icon_button(&mut tools, icon::MAGNIFYING_GLASS, t!("Cerca nella chat", "Search in chat")).clicked() {
            self.toggle_panel(Panel::Search);
        }
        let tacitus = chat.network == Network::Tacitus && matches!(chat.role, role::PLAIN | role::TACITUS_GROUP);
        if (whatsapp || tacitus) && !chat.is_channel() && !live.blocked {
            // Un clic in più: far squillare qualcuno per sbaglio non si annulla.
            let phone = icon_button(&mut tools, icon::PHONE, t!("Chiama", "Call"));
            egui::Popup::menu(&phone).show(|ui| {
                // Su Tacitus la chiamata arriva solo a chi è collegato, e nei gruppi non squilla: si entra.
                let note = match (tacitus, chat.is_group()) {
                    (true, true) if live.in_call.is_empty() => t!("Non squilla: chi è in linea riceve un avviso", "It doesn't ring: people online get a notification"),
                    (true, false) if !live.online => t!("Si può chiamare solo chi è in linea", "You can only call people who are online"),
                    (false, true) => t!("Chiamando squilla a tutto il gruppo", "Calling rings the whole group"),
                    _ => "",
                };
                if !note.is_empty() {
                    ui.weak(note);
                }
                let mut choices = if live.in_call.is_empty() {
                    vec![(tf!("Chiama {}", "Call {}", chat.title), false, false), (tf!("Videochiama {}", "Video call {}", chat.title), true, false)]
                } else {
                    vec![(t!("Entra nella chiamata", "Join the call").into(), false, false), (t!("Entra con il video", "Join with video").into(), true, false)]
                };
                if whatsapp && chat.is_group() {
                    choices.push((t!("Chiama con un link", "Call with a link").into(), false, true));
                    choices.push((t!("Videochiama con un link", "Video call with a link").into(), true, true));
                }
                for (text, video, link) in choices {
                    let glyph = if link { icon::LINK } else if video { icon::VIDEO_CAMERA } else { icon::PHONE };
                    let reachable = whatsapp || chat.is_group() || live.online;
                    if ui.add_enabled(reachable, egui::Button::new(format!("{glyph}  {text}"))).clicked() {
                        self.act(&chat.account, Action::Call { chat: chat.id.clone(), video, link, agent: false });
                        ui.close();
                    }
                }
            });
        }
    }

    fn toggle_panel(&mut self, panel: Panel) {
        if self.panel.as_ref() == Some(&panel) {
            self.panel = None;
        } else {
            self.show_panel(panel);
        }
    }

    fn timeline(&mut self, ui: &mut Ui, chat: &ChatRow, cover: Color32) {
        let t = Theme::of(ui);
        if self.messages.is_empty() {
            ui.vertical_centered(|ui| {
                ui.add_space(ui.available_height() * 0.4);
                // Finché una richiesta è in sospeso non si può scrivere.
                if matches!(chat.role, role::TACITUS_REQUEST | role::TACITUS_INVITE | role::TACITUS_WAITING) {
                    return;
                }
                ui.weak(t!("Nessun messaggio. Scrivi il primo qui sotto.", "No messages. Write the first one below."));
            });
            return;
        }
        let mut wishes = Vec::new();
        let messages = std::mem::take(&mut self.messages);
        let ad = if chat.is_channel() { self.hub.live(&chat.account, &chat.id).ads.into_iter().next() } else { None };
        let pulled = ui.input(|i| i.smooth_scroll_delta().y) < 0.0;
        let mut ad_height = 0.0;
        let mut more = false;
        let jump = self.scroll_to.take();
        let area = ui.available_rect_before_wrap();
        self.walled = self.paint_wall(ui, area.shrink2(vec2(1.0, 0.0)), chat);
        let scroll = ScrollArea::vertical()
            .id_salt(("messaggi", &chat.account, &chat.id))
            .auto_shrink(false)
            .stick_to_bottom(true)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = 0.0;
                ui.add_space(12.0);
                if messages.len() >= self.shown {
                    ui.vertical_centered(|ui| more = ui.button(t!("Mostra i messaggi precedenti", "Show earlier messages")).clicked());
                }
                let mut last: Option<&Msg> = None;
                // Stessa persona entro cinque minuti: un solo gruppo, con un solo orario e una sola foto.
                let joined = |a: &Msg, b: &Msg| {
                    day(a.ts) == day(b.ts) && a.from_me == b.from_me && a.sender == b.sender && (b.ts - a.ts).abs() < 300
                };
                for (index, msg) in messages.iter().enumerate() {
                    let new_day = last.is_none_or(|l| day(l.ts) != day(msg.ts));
                    if new_day {
                        ui.add_space(18.0);
                        ui.vertical_centered(|ui| {
                            let fill = if self.walled { t.page } else { Color32::TRANSPARENT };
                            Frame::new().fill(fill).corner_radius(11).inner_margin(Margin::symmetric(10, 3)).show(ui, |ui| {
                                ui.label(RichText::new(day(msg.ts)).size(12.5).color(t.soft));
                            });
                        });
                        ui.add_space(6.0);
                    }
                    let run = last.is_some_and(|l| joined(l, msg));
                    let ends = messages.get(index + 1).is_none_or(|next| !joined(msg, next));
                    ui.add_space(if run { 2.0 } else { 12.0 });
                    let rect = self.bubble(ui, chat, msg, cover, (!run, ends), &mut wishes);
                    if let Some(readers) = self.readers.remove(&msg.id) {
                        self.reader_row(ui, chat, &readers);
                        self.readers.insert(msg.id.clone(), readers);
                    }
                    if jump.as_deref() == Some(&msg.id) {
                        // L'ultimo si raggiunge fino in fondo, con lo spazio che ha sotto.
                        let end = index + 1 == messages.len();
                        ui.scroll_to_rect(if end { rect.expand(80.0) } else { rect }, Some(if end { Align::Max } else { Align::Center }));
                    }
                    last = Some(msg);
                }
                ui.add_space(12.0);
                if let Some(ad) = ad.as_ref().filter(|_| self.ad_open) {
                    ad_height = ui.scope(|ui| self.channel_ad(ui, chat, ad)).response.rect.height();
                }
            });
        // L'annuncio compare scorrendo oltre l'ultimo messaggio, o da subito se non c'è niente da scorrere.
        let room = scroll.inner_rect.height();
        let at_end = scroll.content_size.y - room - scroll.state.clamped_offset().y < 2.0;
        let over = ui.rect_contains_pointer(area);
        if ad.is_some() && !self.ad_open && (scroll.content_size.y <= room || at_end && pulled && over) {
            self.ad_open = true;
            ui.ctx().request_repaint();
        }
        let below = scroll.content_size.y - ad_height - scroll.inner_rect.height() - scroll.state.clamped_offset().y;
        if below < 160.0 {
            self.read_to = messages.last().map_or(0, |m| m.ts);
        } else if jump.is_none() {
            let news = if self.read_to == 0 { 0 } else { messages.iter().filter(|m| !m.from_me && m.ts > self.read_to).count() };
            if to_bottom(ui, area, news) {
                self.scroll_to = messages.last().map(|m| m.id.clone());
                ui.ctx().request_repaint();
            }
        }
        // I messaggi sfumano sotto l'intestazione invece di finire tagliati di netto.
        let fade = Rect::from_min_max(area.min + vec2(1.0, 0.0), pos2(area.right() - if self.walled { 1.0 } else { 8.0 }, area.top() + 24.0));
        let mut mesh = egui::Mesh::default();
        for (corner, color) in [
            (fade.left_top(), t.page),
            (fade.right_top(), t.page),
            (fade.left_bottom(), t.page.gamma_multiply(0.0)),
            (fade.right_bottom(), t.page.gamma_multiply(0.0)),
        ] {
            mesh.colored_vertex(corner, color);
        }
        mesh.add_triangle(0, 1, 2);
        mesh.add_triangle(1, 2, 3);
        ui.painter().add(mesh);
        if self.messages.is_empty() {
            self.messages = messages;
        }
        if more {
            self.shown += PAGE;
            self.reload_messages();
        }
        for wish in wishes {
            self.grant(ui, chat, wish);
        }
    }

    fn grant(&mut self, ui: &Ui, chat: &ChatRow, wish: Wish) {
        match wish {
            Wish::Act(action) => self.act(&chat.account, action),
            Wish::Reply(msg) => {
                self.editing = None;
                self.reply = Some(msg);
                self.focus_input = true;
            }
            Wish::Edit(msg) => self.begin_edit(msg),
            Wish::Forward(id) => self.show_panel(Panel::Forward(id)),
            Wish::Copy(text) => ui.ctx().copy_text(text),
            Wish::Zoom(path) => self.photo = Some(path),
            Wish::OpenFile(path) => open_file(Path::new(&path)),
            Wish::Link(url) => self.browse(&url),
            Wish::ConfirmRevoke(id) => self.act(&chat.account, Action::Revoke { chat: chat.id.clone(), id }),
            Wish::Jump(id) => {
                if self.messages.iter().all(|m| m.id != id) {
                    self.shown = 1000;
                    self.reload_messages();
                }
                if self.messages.iter().any(|m| m.id == id) {
                    self.scroll_to = Some(id);
                    ui.ctx().request_repaint();
                } else {
                    self.fail(t!("Il messaggio citato non è sul Mac", "The quoted message isn't on this Mac").into());
                }
            }
            Wish::Play(msg, at) => match (self.player.as_ref().filter(|p| p.id == msg.id), at) {
                (Some(player), Some(at)) => player.seek(at),
                (Some(player), None) => player.toggle(),
                (None, at) => self.play(ui.ctx(), (chat.account.clone(), chat.id.clone()), chat.title.clone(), &msg, at.unwrap_or(0.0)),
            },
            Wish::Sound(msg) => {
                if self.player.as_ref().is_some_and(|p| p.id == msg.id) {
                    self.player = None;
                } else if !self.play_sticker(ui.ctx(), chat, &msg) {
                    // Appena arriva parte da solo.
                    self.awaited = Some(msg.id.clone());
                    self.act(&chat.account, Action::Download { chat: chat.id.clone(), id: msg.id, auto: false });
                }
            }
            Wish::Speed => self.next_speed(),
            Wish::Transcribe(msg) => {
                let work = Work::Message { account: chat.account.clone(), chat: chat.id.clone(), id: msg.id.clone(), file: PathBuf::from(&msg.file) };
                if self.can_transcribe(Some(&work)) {
                    crate::scribe::start(self.hub.clone(), work);
                }
            }
            Wish::Save(msg) => self.save(&chat.account, &chat.id, &chat.title, &msg),
            Wish::CopyImage(path) => self.copy_image(ui.ctx(), &path),
        }
    }

    pub(super) fn jump(&mut self, ctx: &egui::Context, id: String) {
        if self.messages.iter().all(|m| m.id != id) {
            self.shown = 5000;
            self.reload_messages();
        }
        self.view = View::Chat;
        self.scroll_to = Some(id);
        ctx.request_repaint();
    }

    fn next_speed(&mut self) {
        self.speed = if self.speed < 1.25 { 1.5 } else if self.speed < 1.75 { 2.0 } else { 1.0 };
        if let Some(player) = &self.player {
            player.set_speed(self.speed);
        }
        let _ = self.hub.store.set_setting("voice_speed", &self.speed.to_string());
    }

    /// Un audio partito in un'altra chat resta comandabile da qui.
    fn elsewhere(&mut self, ui: &mut Ui, chat: &ChatRow) {
        let Some(player) = self.player.as_ref().filter(|p| (&p.from.0, &p.from.1) != (&chat.account, &chat.id)) else { return };
        let t = Theme::of(ui);
        let (mut stop, mut back) = (false, false);
        Frame::new().fill(t.side).corner_radius(14).outer_margin(Margin::symmetric(12, 0)).inner_margin(Margin::symmetric(6, 3)).show(ui, |ui| {
            ui.horizontal(|ui| {
                let (glyph, name) = if player.paused() { (icon::PLAY, t!("Riprendi", "Resume")) } else { (icon::PAUSE, t!("Pausa", "Pause")) };
                if icon_button(ui, glyph, name).clicked() {
                    player.toggle();
                }
                let done = (player.seconds() as f32 * player.progress()) as u32;
                ui.label(RichText::new(clock(done)).size(12.5).color(t.soft));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    stop = icon_button(ui, icon::X, t!("Ferma", "Stop")).clicked();
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        let label = egui::Label::new(bold(&player.title, 13.0)).truncate().sense(Sense::click());
                        back = ui.add(label).on_hover_text(t!("Torna al messaggio", "Back to the message")).on_hover_cursor(egui::CursorIcon::PointingHand).clicked();
                    });
                });
            });
        });
        let (from, id) = (player.from.clone(), player.id.clone());
        if stop {
            self.player = None;
        } else if back && let Some(row) = self.hub.store.chat(&from.0, &from.1) {
            self.open_chat(row);
            self.jump(ui.ctx(), id);
        }
    }

    /// Nei gruppi Tacitus una chiamata non squilla: si vede che c'è, e si entra da qui.
    fn join_bar(&mut self, ui: &mut Ui, chat: &ChatRow) {
        let inside = self.hub.live(&chat.account, &chat.id).in_call;
        if inside.is_empty() || self.hub.calls.current().is_some_and(|c| c.account == chat.account && c.chat == chat.id) {
            return;
        }
        let t = Theme::of(ui);
        let mine = self.hub.store.setting(&format!("me {}", chat.account)).unwrap_or_default();
        let name = |id: &String| if *id == mine { t!("tu, da un altro dispositivo", "you, on another device").to_string() } else { self.hub.store.name(&chat.account, id) };
        let text = match inside.as_slice() {
            [one] => tf!("Chiamata in corso: {}", "Ongoing call: {}", name(one)),
            [one, two] => tf!("Chiamata in corso: {} e {}", "Ongoing call: {} and {}", name(one), name(two)),
            [one, rest @ ..] => tf!("Chiamata in corso: {} e altre {} persone", "Ongoing call: {} and {} others", name(one), rest.len()),
            [] => return,
        };
        let cover = self.cover(&chat.account);
        let mut join = false;
        Frame::new().fill(t.side).corner_radius(14).outer_margin(Margin::symmetric(12, 0)).inner_margin(Margin::symmetric(12, 6)).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(icon::PHONE).size(16.0).color(t.ink));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    join = super::theme::primary(ui, t!("Entra", "Join"), cover, true);
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| ui.add(egui::Label::new(RichText::new(text).color(t.ink)).truncate()));
                });
            });
        });
        if join {
            self.act(&chat.account, Action::Call { chat: chat.id.clone(), video: false, link: false, agent: false });
        }
    }

    /// I messaggi fissati: premendo si va a quello scritto qui, e la volta dopo a quello prima.
    fn pin_bar(&mut self, ui: &mut Ui, chat: &ChatRow) {
        let count = self.pins.len();
        let shown = if self.pin < count { self.pin } else { 0 };
        let Some(id) = self.pins.get(shown).cloned() else { return };
        let Some(msg) = self.hub.store.message(&chat.account, &chat.id, &id) else { return };
        let t = Theme::of(ui);
        let text = msg.summary();
        let bar = Frame::new().fill(t.side).corner_radius(14).outer_margin(Margin { left: 12, right: 12, top: 4, bottom: 0 }).inner_margin(Margin::symmetric(12, 8)).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(icon::PUSH_PIN).size(16.0).color(t.ink));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if count > 1 {
                        ui.label(RichText::new(tf!("{} di {count}", "{} of {count}", shown + 1)).size(12.5).color(t.soft));
                    }
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| ui.add(egui::Label::new(RichText::new(&text).color(t.ink)).selectable(false).truncate()));
                });
            });
        });
        let bar = bar.response.interact(Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(t!("Vai al messaggio fissato", "Go to the pinned message"));
        bar.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, tf!("Messaggio fissato: {text}", "Pinned message: {text}")));
        if bar.clicked() {
            self.pin = (shown + 1) % count;
            self.jump(ui.ctx(), id);
        }
    }

    /// Vocali e musica: pulsante, onda su cui saltare, tempo e velocità.
    fn sound(&mut self, ui: &mut Ui, chat: &ChatRow, msg: &Msg, width: f32, ink: Color32, soft: Color32, wishes: &mut Vec<Wish>) {
        let here = !msg.file.is_empty();
        let what = if msg.kind == Kind::Voice { t!("il vocale", "voice message") } else { "l'audio" };
        let (rect, _) = ui.allocate_exact_size(vec2(width, 46.0), Sense::hover());
        let player = self.player.as_ref().filter(|p| p.id == msg.id);
        let active = player.is_some();
        let running = player.is_some_and(|p| !p.paused());
        let progress = player.map_or(0.0, Player::progress);
        let player_seconds = player.map_or(0, Player::seconds);
        // Senza file non c'è niente da calcolare.
        let (levels, total) = match if here { self.waves.get(&msg.file) } else { None } {
            Some((levels, total)) => (levels.as_slice(), *total),
            None => (&[][..], 0),
        };

        let button = Rect::from_center_size(pos2(rect.left() + 19.0, rect.center().y), vec2(38.0, 38.0));
        let press = ui.interact(button, ui.scope_id().with("ascolta"), Sense::click());
        let shade = if press.hovered() || press.has_focus() { 0.24 } else { 0.13 };
        ui.painter().circle_filled(button.center(), 19.0, ink.gamma_multiply(shade));
        let (glyph, name) = match (here, running) {
            (false, _) => (icon::DOWNLOAD_SIMPLE, tf!("Scarica {what}", "Download {what}")),
            (_, true) => (icon::PAUSE, t!("Pausa", "Pause").into()),
            _ => (icon::PLAY, tf!("Ascolta {what}", "Play {what}")),
        };
        ui.painter().text(button.center(), egui::Align2::CENTER_CENTER, glyph, FontId::proportional(18.0), ink);
        press.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &name));
        // Il clic destro vale su tutto il vocale, non solo sul bordo.
        press.context_menu(|ui| message_menu(ui, chat, msg, wishes));
        if press.on_hover_text(name).clicked() {
            wishes.push(if here { Wish::Play(msg.clone(), None) } else { Wish::Act(Action::Download { chat: chat.id.clone(), id: msg.id.clone(), auto: false }) });
        }

        let mut right = rect.right();
        if here && msg.once == 0 {
            let place = Rect::from_center_size(pos2(right - 14.0, rect.center().y), vec2(28.0, 28.0));
            let keep = ui.interact(place, ui.scope_id().with("salva"), Sense::click());
            if keep.hovered() || keep.has_focus() {
                ui.painter().rect_filled(place, 8.0, ink.gamma_multiply(0.18));
            }
            ui.painter().text(place.center(), egui::Align2::CENTER_CENTER, icon::DOWNLOAD_SIMPLE, FontId::proportional(17.0), ink);
            keep.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, t!("Salva in Download", "Save to Downloads")));
            if keep.on_hover_text(t!("Salva in Download", "Save to Downloads")).clicked() {
                wishes.push(Wish::Save(msg.clone()));
            }
            right = place.left() - 6.0;
        }
        if active {
            let pill = Rect::from_center_size(pos2(right - 21.0, rect.center().y), vec2(42.0, 26.0));
            let speed = ui.interact(pill, ui.scope_id().with("velocita"), Sense::click());
            let shade = if speed.hovered() || speed.has_focus() { 0.24 } else { 0.13 };
            ui.painter().rect_filled(pill, 13.0, ink.gamma_multiply(shade));
            let text = format!("{}x", self.speed).replace('.', ",");
            ui.painter().text(pill.center(), egui::Align2::CENTER_CENTER, &text, bold_font(12.5), ink);
            speed.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, tf!("Velocità {text}", "Speed {text}")));
            if speed.on_hover_text(t!("Velocità di ascolto", "Playback speed")).clicked() {
                wishes.push(Wish::Speed);
            }
            right = pill.left() - 10.0;
        }

        let wave = Rect::from_min_max(pos2(rect.left() + 50.0, rect.top()), pos2(right, rect.top() + 30.0));
        let track = ui.interact(wave, ui.scope_id().with("onda"), if here { Sense::click_and_drag() } else { Sense::click() });
        let count = ((wave.width() / 4.0) as usize).max(1);
        for i in 0..count {
            // Prima che l'onda sia pronta si vede una fila di punti.
            let level = levels.get(i * levels.len() / count).map_or(0.0, |l| *l as f32 / 100.0);
            let height = (level * 26.0).max(3.0);
            let x = wave.left() + i as f32 * 4.0 + 1.5;
            let color = if active && (i as f32) < progress * count as f32 { ink } else { ink.gamma_multiply(0.42) };
            ui.painter().rect_filled(Rect::from_center_size(pos2(x, wave.center().y), vec2(2.5, height)), 1.25, color);
        }
        track.context_menu(|ui| message_menu(ui, chat, msg, wishes));
        track.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Slider, here, t!("Punto di ascolto", "Playback position")));
        if let Some(at) = track.interact_pointer_pos().filter(|_| here && (track.clicked() || track.dragged_by(egui::PointerButton::Primary))) {
            wishes.push(Wish::Play(msg.clone(), Some(((at.x - wave.left()) / wave.width()).clamp(0.0, 0.995))));
        }
        if here {
            track.on_hover_cursor(egui::CursorIcon::PointingHand);
        }
        let length = if is_clock(&msg.text) { msg.text.clone() } else if total > 0 { clock(total) } else { String::new() };
        let time = if active { tf!("{} di {length}", "{} of {length}", clock((player_seconds.max(total) as f32 * progress) as u32)) } else { length };
        let time = ui.painter().text(pos2(wave.left(), rect.bottom()), egui::Align2::LEFT_BOTTOM, time, FontId::proportional(12.0), soft);
        if let Some(words) = self.transcripts.get(&msg.id) {
            ui.add_space(4.0);
            ui.add(egui::Label::new(RichText::new(words).size(14.0).color(ink)).wrap());
        } else if here && msg.once == 0 {
            let working = self.hub.scribe.working(&msg.id);
            let place = Rect::from_min_max(pos2(time.right() + 8.0, rect.bottom() - 18.0), pos2(time.right() + 88.0, rect.bottom() + 2.0));
            let write = ui.interact(place, ui.scope_id().with("trascrivi"), if working { Sense::hover() } else { Sense::click() });
            let color = if write.hovered() || write.has_focus() { ink } else { soft };
            let text = match self.hub.scribe.downloading().filter(|_| working) {
                Some(done) => tf!("Preparo: {done}%", "Setting up: {done}%"),
                None if working => t!("Trascrivo…", "Transcribing…").into(),
                None => t!("Trascrivi", "Transcribe").to_string(),
            };
            let drawn = ui.painter().text(pos2(place.left(), rect.bottom()), egui::Align2::LEFT_BOTTOM, text, FontId::proportional(12.0), color);
            if !working {
                ui.painter().hline(drawn.x_range(), drawn.bottom() - 1.0, egui::Stroke::new(1.0, color.gamma_multiply(0.6)));
            }
            write.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, !working, t!("Trascrivi il vocale", "Transcribe the voice message")));
            if write.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                wishes.push(Wish::Transcribe(msg.clone()));
            }
        }
    }

    /// Mentre si modifica un messaggio servono solo le emoji; gli sticker per ora sono solo di WhatsApp.
    fn picker_choices(&self) -> Vec<(Panel, &'static str)> {
        let mut all = vec![(Panel::Emoji, "Emoji")];
        if self.editing.is_none() {
            if self.open.as_ref().is_some_and(|c| c.network == Network::WhatsApp) {
                all.push((Panel::Stickers, t!("Sticker", "Stickers")));
            }
            all.push((Panel::Gifs, t!("GIF", "GIFs")));
        }
        all
    }

    pub(super) fn picker_tabs(&mut self, ui: &mut Ui, now: &Panel) {
        let choices = self.picker_choices();
        // Cambiando chat la scheda aperta può non esserci più.
        if !choices.iter().any(|(panel, _)| panel == now) {
            self.show_panel(Panel::Emoji);
        }
        for (panel, name) in choices {
            if ui.selectable_label(panel == *now, RichText::new(name).size(14.0)).clicked() && panel != *now {
                self.show_panel(panel);
            }
        }
    }

    pub(super) fn emoji_panel(&mut self, ui: &mut Ui) {
        if let Some(emoji) = self.emoji_picker(ui) {
            self.input.push_str(&emoji);
            self.focus_input = true;
        }
    }

    /// Le GIF già passate dalle chat, da rimandare con un clic; più quelle sul Mac.
    pub(super) fn gifs(&mut self, ui: &mut Ui, chat: &ChatRow) {
        let t = Theme::of(ui);
        if ui.button(tf!("{}  Scegli dal computer", "{}  Choose from this computer", icon::FOLDER_OPEN)).clicked() {
            let files = rfd::FileDialog::new().add_filter("GIF", &["gif"]).pick_files().unwrap_or_default();
            self.attachments.extend(files.into_iter().map(|path| (path, false)));
            self.focus_input = true;
        }
        ui.add_space(6.0);
        if self.gif_search(ui, chat) {
            return;
        }
        let mut found = self.hub.store.gifs(&chat.account, 90).unwrap_or_default();
        found.retain(|m| !m.file.is_empty() || !self.hub.is_missing(&m.id));
        if found.is_empty() {
            ui.weak(t!("Qui trovi le GIF che ricevi e invii, pronte da rimandare.", "GIFs you receive and send show up here, ready to send again."));
            return;
        }
        ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            let side = ((ui.available_width() - 14.0) / 2.0).floor();
            for row in found.chunks(2) {
                let (area, _) = ui.allocate_exact_size(vec2(side * 2.0 + 4.0, side + 4.0), Sense::hover());
                for (column, msg) in row.iter().enumerate() {
                    let rect = Rect::from_min_size(area.min + vec2(column as f32 * (side + 4.0), 0.0), vec2(side, side));
                    if !ui.is_rect_visible(rect) {
                        continue;
                    }
                    let response = ui.interact(rect, Id::unique(("gif", &msg.id)), Sense::click());
                    ui.painter().rect_filled(rect, 8.0, t.wash(true));
                    if msg.file.is_empty() {
                        if self.requested.insert(format!("gif {}", msg.id))
                            && let Some(from) = self.hub.store.chat_of(&chat.account, &msg.id)
                        {
                            self.act(&chat.account, Action::Download { chat: from, id: msg.id.clone(), auto: true });
                        }
                        continue;
                    }
                    // Si muove solo quella sotto il puntatore: le altre mostrano il primo fotogramma.
                    let still = self.pictures.get(ui.ctx(), &msg.file, 540).ok().flatten();
                    let moving = if response.hovered() { self.clip(ui.ctx(), &msg.file) } else { None };
                    if let Some(texture) = moving.or(still) {
                        paint_cropped(ui, &texture, rect, 8);
                    }
                    if response.has_focus() || response.hovered() {
                        ui.painter().rect_stroke(rect, 8.0, egui::Stroke::new(2.0, t.ink), egui::StrokeKind::Inside);
                    }
                    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, t!("Allega questa GIF", "Attach this GIF")));
                    if response.on_hover_text(t!("Clic per allegarla", "Click to attach")).clicked() {
                        self.attachments.push((PathBuf::from(&msg.file), false));
                        self.focus_input = true;
                    }
                }
            }
        });
    }

    /// Cerca su GIPHY. Vero se il pannello mostra la ricerca al posto delle GIF passate in chat.
    fn gif_search(&mut self, ui: &mut Ui, chat: &ChatRow) -> bool {
        let t = Theme::of(ui);
        let key = self.hub.store.setting(giphy::KEY).filter(|k| !k.is_empty());
        let field = ui.add(TextEdit::singleline(&mut self.giphy.query).hint_text(t!("Cerca su GIPHY e premi Invio", "Search GIPHY and press Enter")).desired_width(f32::INFINITY));
        let go = field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
        ui.add_space(8.0);
        if self.giphy.query.trim().is_empty() {
            self.giphy.clear();
            return false;
        }
        let ctx = ui.ctx().clone();
        let again = move || ctx.request_repaint();
        let Some(key) = key else {
            ui.label(t!("Per cercare serve una chiave di GIPHY, gratuita. Si crea una volta sola: accedi, scegli \"Create an API Key\" e poi il tipo API.", "Searching needs a free GIPHY key. You create it once: sign in, choose \"Create an API Key\", then the API type."));
            if ui.button(t!("Apri il sito di GIPHY", "Open the GIPHY website")).clicked() {
                self.browse("https://developers.giphy.com/dashboard/");
            }
            ui.add_space(8.0);
            ui.add(TextEdit::singleline(&mut self.giphy.key).hint_text(t!("Incolla qui la chiave", "Paste the key here")).password(true).desired_width(f32::INFINITY));
            let typed = self.giphy.key.trim().to_string();
            if ui.add_enabled(!typed.is_empty(), egui::Button::new(t!("Salva e cerca", "Save and search"))).clicked() {
                let _ = self.hub.store.set_setting(giphy::KEY, &typed);
                self.giphy.key.clear();
                self.giphy.search(typed, again);
            }
            ui.add_space(8.0);
            ui.label(RichText::new(t!("A GIPHY arrivano solo le parole che cerchi, mai le tue chat.", "GIPHY only gets the words you search for, never your chats.")).size(12.5).color(t.soft));
            return true;
        };
        if go {
            self.giphy.search(key, again);
        }
        if self.giphy.searching() {
            ui.weak(t!("Cerco…", "Searching…"));
            return true;
        }
        let hits = match self.giphy.found.clone() {
            None => return true,
            Some(Err(e)) => {
                ui.label(e);
                if ui.button(t!("Cambia chiave", "Change key")).clicked() {
                    let _ = self.hub.store.set_setting(giphy::KEY, "");
                }
                return true;
            }
            Some(Ok(hits)) => hits,
        };
        if hits.is_empty() {
            ui.weak(tf!("Nessuna GIF per \"{}\".", "No GIFs for \"{}\".", self.giphy.searched));
            return true;
        }
        ui.label(RichText::new(if self.giphy.adding() { t!("Preparo la GIF…", "Preparing the GIF…") } else { "Powered by GIPHY" }).size(12.5).color(t.soft));
        ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            let side = ((ui.available_width() - 14.0) / 2.0).floor();
            for row in hits.chunks(2) {
                let (area, _) = ui.allocate_exact_size(vec2(side * 2.0 + 4.0, side + 4.0), Sense::hover());
                for (column, hit) in row.iter().enumerate() {
                    let rect = Rect::from_min_size(area.min + vec2(column as f32 * (side + 4.0), 0.0), vec2(side, side));
                    if !ui.is_rect_visible(rect) {
                        continue;
                    }
                    let response = ui.interact(rect, Id::unique(("giphy", &hit.file_name)), Sense::click());
                    ui.painter().rect_filled(rect, 8.0, t.wash(true));
                    let mut shown = None;
                    if response.hovered() {
                        if hit.moving.exists() {
                            shown = self.clip(ui.ctx(), &hit.moving.to_string_lossy());
                        } else if self.requested.insert(format!("giphy {}", hit.file_name)) {
                            let (hit, ctx) = (hit.clone(), ui.ctx().clone());
                            std::thread::spawn(move || giphy::get(&hit.moving_url, &hit.moving).map(|()| ctx.request_repaint()));
                        }
                    }
                    if shown.is_none() && hit.still.exists() {
                        shown = self.pictures.get(ui.ctx(), &hit.still.to_string_lossy(), 540).ok().flatten();
                    }
                    if let Some(texture) = shown {
                        paint_cropped(ui, &texture, rect, 8);
                    }
                    if response.has_focus() || response.hovered() {
                        ui.painter().rect_stroke(rect, 8.0, egui::Stroke::new(2.0, t.ink), egui::StrokeKind::Inside);
                    }
                    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, tf!("Allega {}", "Attach {}", hit.title)));
                    if response.on_hover_text(t!("Clic per allegarla", "Click to attach")).clicked()
                        && !self.giphy.adding()
                        && let Ok(dir) = self.hub.media_dir(&chat.account)
                    {
                        let ctx = ui.ctx().clone();
                        self.giphy.add(hit, dir, &chat.account, &chat.id, move || ctx.request_repaint());
                    }
                }
            }
        });
        true
    }

    /// Adesivi preferiti e recenti. Un clic invia, come sul telefono.
    pub(super) fn sticker_panel(&mut self, ui: &mut Ui, chat: &ChatRow) {
        const COLUMNS: usize = 3;
        let t = Theme::of(ui);
        if self.form.sticker.is_some() {
            return self.new_sticker(ui, chat);
        }
        if ui.button(tf!("{}  Crea uno sticker", "{}  Make a sticker", icon::PLUS)).on_hover_text(t!("Da un'immagine, una GIF o un video, anche con un suono", "From an image, a GIF or a video, with a sound if you like")).clicked()
            && let Some(path) = rfd::FileDialog::new().add_filter(t!("Immagini e video", "Images and videos"), &["png", "jpg", "jpeg", "webp", "gif", "mp4", "mov", "m4v"]).pick_file()
        {
            let noise = if crate::film::is_film(&path.to_string_lossy()) { Noise::Own } else { Noise::Silent };
            self.form.sticker = Some((path, noise));
        }
        ui.add_space(6.0);
        if self.stickers.0 != self.seen || self.stickers.1 != chat.account {
            self.stickers = (self.seen, chat.account.clone(), Rc::new(crate::whatsapp::stickers(&self.hub, &chat.account)));
        }
        let all = self.stickers.2.clone();
        if all.is_empty() {
            ui.weak(t!("Qui trovi gli sticker che ricevi e invii, pronti da rimandare.", "Stickers you receive and send show up here, ready to send again."));
            return;
        }
        let split = all.iter().take_while(|s| s.favorite).count();
        ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            let side = ((ui.available_width() - 16.0) / COLUMNS as f32).floor();
            for (title, part) in [(t!("Preferiti", "Favourites"), &all[..split]), (t!("Recenti", "Recent"), &all[split..])] {
                if part.is_empty() {
                    continue;
                }
                ui.label(bold(title, 13.5));
                for row in part.chunks(COLUMNS) {
                    let (area, _) = ui.allocate_exact_size(vec2(side * COLUMNS as f32 + 4.0, side), Sense::hover());
                    for (column, sticker) in row.iter().enumerate() {
                        let rect = Rect::from_min_size(area.min + vec2(column as f32 * (side + 2.0), 0.0), vec2(side, side));
                        if ui.is_rect_visible(rect) {
                            self.sticker_tile(ui, chat, sticker, rect, t);
                        }
                    }
                }
                ui.add_space(10.0);
            }
        });
    }

    /// L'adesivo da creare: com'è venuto e che suono porta.
    fn new_sticker(&mut self, ui: &mut Ui, chat: &ChatRow) {
        const SIDE: f32 = 190.0;
        let t = Theme::of(ui);
        let Some((path, mut noise)) = self.form.sticker.clone() else { return };
        let file = path.to_string_lossy().into_owned();
        let film = crate::film::is_film(&file);
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), SIDE), Sense::hover());
        // Le immagini ferme danno un fotogramma solo; le foto non sono filmati.
        let moving = film || [".gif", ".webp"].iter().any(|e| file.to_lowercase().ends_with(e));
        let texture = if moving { self.clip(ui.ctx(), &file) } else { self.pictures.get(ui.ctx(), &file, 512).ok().flatten() };
        if let Some(texture) = texture {
            let size = texture.resolution_vec2();
            let size = size * (rect.width() / size.x).min(SIDE / size.y);
            egui::Image::new(&texture).corner_radius(9).alt_text(t!("Anteprima dello sticker", "Sticker preview")).paint_at(ui, Rect::from_center_size(rect.center(), size));
        }
        ui.add_space(14.0);
        ui.label(bold(t!("Suono", "Sound"), 13.5));
        ui.add_space(2.0);
        ui.spacing_mut().icon_spacing = 8.0;
        // Senza contorno i cerchi vuoti si vedono appena.
        ui.visuals_mut().widgets.inactive.bg_stroke = egui::Stroke::new(1.5, t.soft);
        if ui.radio(noise == Noise::Silent, t!("Nessuno", "None")).clicked() {
            noise = Noise::Silent;
        }
        if film && ui.radio(noise == Noise::Own, t!("Quello del video", "The video's own")).clicked() {
            noise = Noise::Own;
        }
        let name = match &noise {
            Noise::File(path) => path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            _ => t!("Scegli un file audio…", "Choose an audio file…").into(),
        };
        let row = ui.scope(|ui| {
            ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
            ui.radio(matches!(noise, Noise::File(_)), name)
        });
        if row.inner.clicked()
            && let Some(sound) = rfd::FileDialog::new().add_filter("Audio", &["mp3", "m4a", "aac", "wav", "aiff", "ogg", "opus", "oga", "flac"]).pick_file()
        {
            noise = Noise::File(sound);
        }
        ui.add_space(4.0);
        let limits = match (moving, &noise) {
            (true, Noise::File(_)) => t!("Si prendono i primi 5 secondi del video e i primi 10 dell'audio.", "It uses the first 5 seconds of the video and the first 10 of the audio."),
            (true, _) => t!("Si prendono i primi 5 secondi.", "It uses the first 5 seconds."),
            (false, Noise::File(_)) => t!("Si prendono i primi 10 secondi dell'audio.", "It uses the first 10 seconds of the audio."),
            _ => "",
        };
        if !limits.is_empty() {
            ui.label(RichText::new(limits).size(12.5).color(t.soft));
        }
        ui.add_space(12.0);
        ui.visuals_mut().widgets.inactive.bg_stroke = egui::Stroke::NONE;
        let (mut send, mut cancel) = (false, false);
        ui.horizontal(|ui| {
            send = primary(ui, t!("Invia", "Send"), self.cover(&chat.account), true);
            cancel = ui.button(t!("Annulla", "Cancel")).clicked();
        });
        self.form.sticker = Some((path.clone(), noise.clone())).filter(|_| !send && !cancel);
        if send {
            let sound = match noise {
                Noise::Silent => None,
                Noise::Own => Some(path.clone()),
                Noise::File(sound) => Some(sound),
            };
            let quote = self.reply.take().map(|m| m.id);
            self.act(&chat.account, Action::NewSticker { chat: chat.id.clone(), path, quote, sound });
        }
    }

    fn sticker_tile(&mut self, ui: &mut Ui, chat: &ChatRow, sticker: &crate::whatsapp::Sticker, rect: Rect, t: Theme) {
        let response = ui.interact(rect, Id::unique(("adesivo", &sticker.hash, sticker.favorite)), Sense::click());
        if response.hovered() || response.has_focus() {
            ui.painter().rect_filled(rect, 8.0, t.wash(true));
        }
        if sticker.file.is_empty() {
            if self.requested.insert(format!("adesivo {}", sticker.hash)) {
                self.act(&chat.account, Action::StickerFile { hash: sticker.hash.clone(), raw: sticker.raw.clone() });
            }
            ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, icon::STICKER, FontId::proportional(22.0), t.soft);
        } else if let Ok(Some(texture)) = self.pictures.get(ui.ctx(), &sticker.file, 256) {
            let size = texture.resolution_vec2();
            let room = rect.shrink(6.0);
            let scale = (room.width() / size.x).min(room.height() / size.y);
            egui::Image::new(&texture).paint_at(ui, Rect::from_center_size(room.center(), size * scale));
        }
        if sticker.sound {
            sound_mark(ui, rect, &response, icon::SPEAKER_HIGH, 10.0);
        }
        let name = if sticker.sound { t!("Invia questo sticker con il suo suono", "Send this sticker with its sound") } else { t!("Invia questo sticker", "Send this sticker") };
        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, name));
        response.context_menu(|ui| {
            let text = if sticker.favorite { t!("Togli dai preferiti", "Remove from favourites") } else { t!("Aggiungi ai preferiti", "Add to favourites") };
            if ui.button(text).clicked() {
                let raw: &[u8] = if sticker.favorite { &[] } else { &sticker.raw };
                let now = jiff::Timestamp::now().as_second();
                self.hub.save(&chat.account, self.hub.store.set_favorite_sticker(&chat.account, &sticker.hash, raw, now));
                ui.close();
            }
        });
        if response.on_hover_text(if sticker.sound { t!("Clic per inviarlo con il suo suono", "Click to send it with its sound") } else { t!("Clic per inviarlo", "Click to send") }).clicked() {
            let quote = self.reply.take().map(|m| m.id);
            self.act(&chat.account, Action::Sticker { chat: chat.id.clone(), raw: sticker.raw.clone(), file: sticker.file.clone(), quote });
        }
    }

    /// Le facce di chi ha letto fin qui. Con un clic, i nomi e l'ora.
    fn reader_row(&mut self, ui: &mut Ui, chat: &ChatRow, readers: &[Reader]) {
        const SIDE: f32 = 17.0;
        const SHOWN: usize = 8;
        let t = Theme::of(ui);
        if !chat.is_group() {
            let (line, _) = ui.allocate_exact_size(vec2(ui.available_width(), SIDE), Sense::hover());
            let place = pos2(line.right() - 12.0, line.center().y + 1.0);
            ui.painter().text(place, egui::Align2::RIGHT_CENTER, read_at(readers[0].ts), FontId::proportional(12.0), t.soft);
            return;
        }
        let name = |r: &Reader| if r.name.is_empty() { r.id.split('@').next().map(|n| format!("+{n}")).unwrap_or_default() } else { r.name.clone() };
        let shown = readers.len().min(SHOWN);
        let rest = if readers.len() > SHOWN { format!("+{}", readers.len() - SHOWN) } else { String::new() };
        let (line, _) = ui.allocate_exact_size(vec2(ui.available_width(), SIDE + 5.0), Sense::hover());
        let mut right = line.right() - 12.0;
        let top = line.bottom() - SIDE;
        if !rest.is_empty() {
            let text = ui.painter().text(pos2(right, top + SIDE / 2.0), egui::Align2::RIGHT_CENTER, rest, FontId::proportional(11.5), t.soft);
            right = text.left() - 4.0;
        }
        let left = right - SIDE - (shown.saturating_sub(1)) as f32 * 13.0;
        let area = Rect::from_min_max(pos2(left, top), pos2(line.right() - 12.0, top + SIDE));
        let response = ui.interact(area, Id::unique(("letto", &readers[0].msg)), Sense::click());
        // Prima chi ha letto da poco.
        for (index, reader) in readers.iter().rev().take(SHOWN).enumerate() {
            let circle = Rect::from_min_size(pos2(left + index as f32 * 13.0, top), vec2(SIDE, SIDE));
            ui.painter().circle_filled(circle.center(), SIDE / 2.0 + 1.5, t.page);
            self.face(ui, circle, &chat.account, &reader.id, &name(reader));
        }
        let names: Vec<_> = readers.iter().rev().take(12).map(name).collect();
        let text = tf!("Letto da {}", "Read by {}", names.join(", "));
        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &text));
        let response = response.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(&text);
        egui::Popup::menu(&response).show(|ui| {
            ui.label(bold(t!("Hanno letto", "Read by"), 13.5));
            ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                for reader in readers.iter().rev() {
                    ui.horizontal(|ui| {
                        let (circle, _) = ui.allocate_exact_size(vec2(24.0, 24.0), Sense::hover());
                        self.face(ui, circle, &chat.account, &reader.id, &name(reader));
                        ui.label(name(reader));
                        ui.label(RichText::new(format!("{}, {}", day(reader.ts), local(reader.ts, "%H:%M"))).size(12.5).color(t.soft));
                    });
                }
            });
        });
    }

    fn card(&mut self, chat: &ChatRow, msg: &Msg) -> Option<Rc<LinkCard>> {
        if chat.network != Network::WhatsApp {
            return None;
        }
        let key = format!("{} {} {}", chat.account, chat.id, msg.id);
        if let Some(card) = self.cards.get(&key) {
            return card.clone();
        }
        if self.cards.len() > 500 {
            self.cards.clear();
        }
        let card = self.hub.store.raw(&chat.account, &chat.id, &msg.id).and_then(|raw| crate::whatsapp::link_card(&raw)).map(Rc::new);
        self.cards.insert(key, card.clone());
        card
    }

    /// Dove sta il suono di un adesivo, se ne ha uno; il file può non essere ancora arrivato.
    pub(super) fn sticker_sound(&mut self, chat: &ChatRow, msg: &Msg) -> Option<PathBuf> {
        if chat.network != Network::WhatsApp || msg.kind != Kind::Sticker || msg.deleted {
            return None;
        }
        let key = format!("{} {} {}", chat.account, chat.id, msg.id);
        if let Some(sound) = self.sounds.get(&key) {
            return sound.clone();
        }
        // Un messaggio in partenza non ha ancora il contenuto definitivo: si riguarda.
        let raw = self.hub.store.raw(&chat.account, &chat.id, &msg.id).filter(|raw| !raw.is_empty())?;
        let sound = crate::whatsapp::sticker_sound(&raw).and_then(|name| match msg.file.as_str() {
            "" => crate::actions::sound_path(&self.hub, &chat.account, &name).ok(),
            // Sta accanto all'immagine.
            file => Some(Path::new(file).with_file_name(crate::actions::sound_file(&name))),
        });
        if self.sounds.len() > 500 {
            self.sounds.clear();
        }
        self.sounds.insert(key, sound.clone());
        sound
    }

    /// Falso se il suono non è ancora sul computer.
    pub(super) fn play_sticker(&mut self, ctx: &egui::Context, chat: &ChatRow, msg: &Msg) -> bool {
        // Come sul telefono: tre volte, poi basta.
        const TIMES: usize = 3;
        let Some(sound) = self.sticker_sound(chat, msg).filter(|path| path.exists()) else { return false };
        let (from, repaint) = ((chat.account.clone(), chat.id.clone()), ctx.clone());
        self.player = Some(Player::repeat(msg.id.clone(), from, chat.title.clone(), sound, TIMES, 0.0, 1.0, move || repaint.request_repaint()));
        true
    }

    /// L'anteprima chiesta al sito. Per i link ricevuti (`mine` falso) decide la persona, e quelli personali restano chiusi.
    fn site_card(&mut self, ctx: &egui::Context, url: &str, mine: bool) -> Option<Rc<LinkCard>> {
        let allowed = !self.demo && self.setting("link_previews", true)
            && (mine || crate::preview::is_video_site(url) || (self.setting("link_previews_received", true) && !crate::preview::is_personal(url)));
        if !allowed {
            return None;
        }
        let ctx = ctx.clone();
        self.previews.get(url, &self.hub.dir.join("anteprime"), move || ctx.request_repaint())
    }

    /// Sopra al campo, mentre si scrive: quello che partirà insieme al link.
    fn upcoming_card(&mut self, ui: &mut Ui, chat: &ChatRow) {
        // Telegram le prepara da sé.
        let url = text::first_link(&self.input).to_string();
        if url.is_empty() || chat.network != Network::WhatsApp || self.editing.is_some() || !self.attachments.is_empty() {
            self.typed_link = None;
            return;
        }
        if self.typed_link.as_ref().is_none_or(|(known, ..)| *known != url) {
            self.typed_link = Some((url.clone(), Instant::now(), true));
        }
        let Some((_, since, wanted)) = self.typed_link else { return };
        // Si aspetta che l'indirizzo sia finito, per non chiedere a ogni lettera.
        const PAUSE: Duration = Duration::from_millis(700);
        if let Some(left) = PAUSE.checked_sub(since.elapsed()) {
            ui.ctx().request_repaint_after(left);
            return;
        }
        let Some(card) = wanted.then(|| self.site_card(ui.ctx(), &url, true)).flatten() else { return };
        let t = Theme::of(ui);
        ui.allocate_ui_with_layout(vec2(ui.available_width(), 52.0), Layout::right_to_left(Align::Center), |ui| {
            if icon_button(ui, icon::X, t!("Invia senza anteprima", "Send without preview")).clicked()
                && let Some(link) = &mut self.typed_link
            {
                link.2 = false;
            }
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                ui.add_space(50.0);
                if let Some(bytes) = card.image.clone()
                    && let Ok(Some(texture)) = self.pictures.load(ui.ctx(), format!("anteprima {url}"), move || super::pictures::from_memory(&bytes))
                {
                    let (rect, _) = ui.allocate_exact_size(vec2(80.0, 46.0), Sense::hover());
                    paint_cropped(ui, &texture, rect, 8);
                }
                ui.with_layout(Layout::top_down(Align::Min), |ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.add_space(5.0);
                    ui.add(egui::Label::new(bold(&card.title, 13.5).color(t.ink)).truncate());
                    ui.add(egui::Label::new(RichText::new(crate::preview::host(&url)).size(12.5).color(t.soft)).truncate());
                });
            });
        });
    }

    /// Immagine, titolo e sito. Il sito è quello dell'indirizzo vero, non quello che dichiara chi scrive.
    fn link_card(&mut self, ui: &mut Ui, chat: &ChatRow, msg: &Msg, card: &LinkCard, url: &str, (ink, soft): (Color32, Color32), wishes: &mut Vec<Wish>) {
        let width = ui.available_width();
        let host = crate::preview::host(url);
        let mut large = None;
        if card.large {
            large = crate::actions::link_path(&self.hub, &chat.account, &msg.id).ok().filter(|p| p.exists());
            let near = ui.is_rect_visible(Rect::from_min_size(ui.cursor().min, vec2(width, 200.0)));
            if large.is_none() && near && self.setting("auto_download", true) && self.requested.insert(format!("link {} {}", chat.id, msg.id)) {
                wishes.push(Wish::Act(Action::LinkPicture { chat: chat.id.clone(), id: msg.id.clone() }));
            }
        }
        let picture = match large {
            _ if card.image.is_some() => {
                let bytes = card.image.clone().unwrap_or_default();
                self.pictures.load(ui.ctx(), format!("anteprima {url}"), move || super::pictures::from_memory(&bytes))
            }
            Some(path) => self.pictures.get(ui.ctx(), &path.to_string_lossy(), 720),
            None if card.small => self.preview(ui.ctx(), chat, msg),
            None => Err(()),
        };
        let top = ui.cursor().min;
        let text = |ui: &Ui, text: &str, font: FontId, color: Color32, rows: usize| {
            let mut job = egui::text::LayoutJob::simple(text.into(), font, color, width);
            job.wrap.max_rows = rows;
            ui.painter().layout_job(job)
        };
        let title = text(ui, &card.title, bold_font(14.0), ink, 2);
        let about = text(ui, if card.about == card.title { "" } else { &card.about }, FontId::proportional(12.5), soft, 2);
        let site = text(ui, &host, FontId::proportional(12.5), soft, 1);
        // Le immagini larghe riempiono la bolla come una foto; quelle quasi quadrate restano contenute.
        let height = match &picture {
            Ok(Some(p)) => ((width + 18.0) * p.resolution_vec2().y / p.resolution_vec2().x.max(1.0)).clamp(90.0, 200.0),
            Ok(None) => 180.0,
            Err(()) => 0.0,
        };
        let gap = if height > 0.0 { 8.0 } else { 0.0 };
        let bare = about.text().is_empty();
        let about_height = if bare { 0.0 } else { about.size().y + 2.0 };
        let total = height + gap + title.size().y + about_height + site.size().y + 6.0;
        let (rect, response) = ui.allocate_exact_size(vec2(width, total), Sense::click());
        if height > 0.0 {
            let lift = if top.y - ui.max_rect().top() < 1.0 { 4.0 } else { 0.0 };
            let frame = Rect::from_min_max(rect.min - vec2(9.0, lift), pos2(rect.right() + 9.0, rect.top() + height));
            ui.painter().rect_filled(frame, 14.0, ink.gamma_multiply(0.07));
            if let Ok(Some(texture)) = &picture {
                paint_cropped(ui, texture, frame, 14);
                if crate::preview::is_video_site(url) {
                    badge(ui, frame, &response, icon::PLAY);
                }
            }
        }
        let mut y = rect.top() + height + gap;
        for (galley, space) in [(title, 2.0), (about, 0.0), (site, 0.0)] {
            if galley.text().is_empty() {
                continue;
            }
            let tall = galley.size().y;
            ui.painter().galley(pos2(rect.left(), y), galley, ink);
            y += tall + space;
        }
        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Link, true, format!("{}, {host}", card.title)));
        if response.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(url).clicked() {
            wishes.push(Wish::Link(url.to_string()));
        }
    }

    /// L'immagine di un messaggio: dal file, oppure dalla miniatura che WhatsApp allega.
    pub(super) fn preview(&mut self, ctx: &egui::Context, chat: &ChatRow, msg: &Msg) -> Result<Option<egui::TextureHandle>, ()> {
        if !msg.file.is_empty() {
            return self.pictures.get(ctx, &msg.file, 720);
        }
        if chat.network != Network::WhatsApp {
            return Err(());
        }
        let (hub, account, to, id) = (self.hub.clone(), chat.account.clone(), chat.id.clone(), msg.id.clone());
        self.pictures.load(ctx, format!("miniatura {account} {to} {id}"), move || {
            let bytes = crate::whatsapp::thumbnail(&hub.store.raw(&account, &to, &id)?)?;
            super::pictures::from_memory(&bytes)
        })
    }

    /// Il fotogramma del momento di una GIF; si muove solo con la finestra davanti.
    fn clip(&mut self, ctx: &egui::Context, file: &str) -> Option<egui::TextureHandle> {
        let moving = ctx.input(|i| i.focused);
        let clip = self.clips.entry(file.into()).or_insert_with(|| {
            let ctx = ctx.clone();
            Clip::start(PathBuf::from(file), move || ctx.request_repaint())
        });
        clip.texture(ctx, moving)
    }

    fn begin_edit(&mut self, msg: Msg) {
        self.save_draft();
        self.reply = None;
        self.input = msg.text;
        self.editing = Some(msg.id);
        self.focus_input = true;
    }

    fn bubble(&mut self, ui: &mut Ui, chat: &ChatRow, msg: &Msg, cover: Color32, (first, ends): (bool, bool), wishes: &mut Vec<Wish>) -> Rect {
        const PAD: f32 = 13.0;
        let t = Theme::of(ui);
        let mut area = ui.max_rect().shrink2(vec2(12.0, 0.0));
        let faces = chat.is_group();
        if faces {
            area.min.x += 38.0;
        }
        let limit = (area.width() * 0.74).clamp(180.0, 560.0) - 2.0 * PAD;
        let mine = msg.from_me;
        // Gli adesivi stanno sul foglio, senza bolla. Sopra uno sfondo la bolla serve a leggere l'ora.
        let loose = msg.kind == Kind::Sticker && msg.once == 0 && !msg.deleted && !self.walled;
        let dyed = mine && !loose;
        let fill = if loose { Color32::TRANSPARENT } else if mine { cover } else if self.walled && !t.dark { t.page } else { t.incoming };
        let ink = if dyed { Color32::WHITE } else { t.ink };
        let soft = if dyed { Color32::from_white_alpha(215) } else { t.soft };
        let link = if dyed || t.dark { ink } else { t.cover_text(cover) };

        let body = if msg.deleted || msg.once > 0 { String::new() } else { msg.text.clone() };
        let (job, links) = text::message(&body, 15.0, ink, link, limit);
        let galley = ui.painter().layout_job(job);
        let mut footer = if ends { local(msg.ts, "%H:%M") } else { String::new() };
        if msg.edited && !msg.deleted {
            footer = tf!("Modificato {footer}", "Edited {footer}").trim_end().into();
        }
        let shows = ends || msg.status <= delivery::PENDING;
        let status = (msg.from_me && shows && !msg.deleted).then_some(match msg.status {
            delivery::FAILED => (icon::WARNING, ink, t!("Non inviato", "Not sent")),
            delivery::PENDING if chat.network == Network::Tacitus => {
                (icon::CLOCK, soft, t!("In attesa: parte da solo appena siete in linea insieme", "Waiting: it goes out as soon as you're both online"))
            }
            delivery::PENDING => (icon::CLOCK, soft, t!("In attesa: parte da solo appena c'è rete", "Waiting: it goes out as soon as you're online")),
            delivery::SENT => (icon::CHECK, soft, t!("Inviato", "Sent")),
            delivery::DELIVERED => (icon::CHECKS, soft, t!("Consegnato", "Delivered")),
            _ => (icon::CHECKS, t.read(dyed), t!("Letto", "Read")),
        });
        let who = first && !msg.from_me && (chat.is_group() || chat.is_channel()) && !msg.sender_name.is_empty();
        let small = FontId::proportional(11.5);
        let bare = footer.is_empty() && status.is_none() && !msg.starred;
        let measure = |text: &str, font: FontId| ui.painter().layout_no_wrap(text.into(), font, ink).size().x;
        let footer_width =
            measure(&footer, small.clone()) + if status.is_some() { 20.0 } else { 0.0 } + if msg.starred { 18.0 } else { 0.0 };

        // L'ora sta in coda all'ultima riga, se c'è posto.
        let tail = galley.rows.last().map_or(0.0, |row| row.rect().right()) + if bare { 0.0 } else { footer_width + 10.0 };
        let plain = !matches!(msg.kind, Kind::Document | Kind::Poll | Kind::Voice) && !(msg.kind == Kind::Audio && is_clock(&body));
        let short = plain && !body.is_empty() && tail <= limit;
        let card = if msg.kind == Kind::Text && !links.is_empty() && !msg.deleted { self.card(chat, msg).or_else(|| self.site_card(ui.ctx(), &links[0].1, false)) } else { None };
        let mut width: f32 = if short { galley.size().x.max(tail) } else { galley.size().x.max(footer_width) };
        if who {
            width = width.max(measure(&msg.sender_name, bold_font(12.5)));
        }
        if msg.deleted {
            width = width.max(170.0);
        } else if msg.once > 0 {
            width = width.max(250.0);
        } else {
            if !msg.quote_id.is_empty() {
                let quote = measure(&msg.quote_text.replace('\n', " "), FontId::proportional(12.5));
                width = width.max(quote.max(measure(&msg.quote_sender, bold_font(12.0))).min(300.0) + 18.0);
            }
            if card.is_some() {
                width = width.max(320.0);
            }
            width = width.max(match msg.kind {
                Kind::Text => 0.0,
                Kind::Image | Kind::Video | Kind::Gif | Kind::Poll => 270.0,
                Kind::Voice | Kind::Audio => 280.0,
                Kind::Sticker => 132.0,
                _ => 236.0,
            });
        }
        let width = width.min(limit).ceil();
        let outer = width + 2.0 * PAD;

        let top = ui.cursor().top();
        let left = if msg.from_me { area.right() - outer } else { area.left() };
        let builder = UiBuilder::new()
            .id_salt(("messaggio", &msg.id))
            .max_rect(Rect::from_min_size(pos2(left, top), vec2(outer, 6000.0)))
            .layout(Layout::top_down(Align::Min))
            .sense(Sense::click());
        // Nei messaggi di seguito gli angoli dal lato di chi scrive si stringono.
        let (up, down) = (if first { 18 } else { 6 }, if ends { 18 } else { 6 });
        let round = if mine {
            egui::CornerRadius { nw: 18, sw: 18, ne: up, se: down }
        } else {
            egui::CornerRadius { nw: up, sw: down, ne: 18, se: 18 }
        };
        let mut inner_response: Option<Response> = None;
        let response = ui
            .scope_builder(builder, |ui| {
                Frame::new().fill(fill).corner_radius(round).inner_margin(Margin::symmetric(PAD as i8, 8)).show(ui, |ui| {
                    ui.set_width(width);
                    ui.visuals_mut().override_text_color = Some(ink);
                    ui.spacing_mut().item_spacing.y = 5.0;
                    if who {
                        ui.label(bold(&msg.sender_name, 12.5).color(t.person(&msg.sender_name)));
                    }
                    if msg.deleted {
                        ui.label(RichText::new(t!("Messaggio eliminato", "Deleted message")).italics().color(soft));
                    } else if msg.once > 0 {
                        self.view_once(ui, chat, msg, wishes);
                    } else {
                        if !msg.quote_id.is_empty() {
                            let (rect, quote) = ui.allocate_exact_size(vec2(width, 42.0), Sense::click());
                            ui.painter().rect_filled(rect, 9.0, ink.gamma_multiply(if dyed { 0.18 } else { 0.08 }));
                            let right = rect.right() - 9.0;
                            line(ui, &msg.quote_sender, rect.min + vec2(9.0, 5.0), right, bold_font(12.0), ink);
                            line(ui, &msg.quote_text, rect.min + vec2(9.0, 21.0), right, FontId::proportional(12.5), soft);
                            if quote.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                                wishes.push(Wish::Jump(msg.quote_id.clone()));
                            }
                        }
                        if let (Some(card), Some((_, url))) = (&card, links.first()) {
                            self.link_card(ui, chat, msg, card, url, (ink, soft), wishes);
                        }
                        self.media(ui, chat, msg, width, soft, wishes);
                    }
                    if plain && !body.is_empty() {
                        // Trascinando si sceglie il testo, anche su più messaggi; due clic rispondono.
                        let (rect, _) = ui.allocate_exact_size(galley.size(), Sense::hover());
                        let label = ui.interact(rect, Id::unique(("testo", &msg.id)), Sense::click_and_drag());
                        LabelSelectionState::label_text_selection(ui, &label, rect.min, galley.clone(), ink, Stroke::NONE);
                        if label.double_clicked() {
                            ui.ctx().plugin::<LabelSelectionState>().lock().clear_selection();
                        }
                        if label.hovered() {
                            ui.ctx().set_cursor_icon(egui::CursorIcon::Text);
                        }
                        label.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, &body));
                        if let Some(pointer) = label.hover_pos() {
                            let at = galley.cursor_from_pos(pointer - rect.min).index.0;
                            if let Some((_, url)) = links.iter().find(|(range, _)| range.contains(&at)) {
                                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                                if label.clicked() {
                                    wishes.push(Wish::Link(url.clone()));
                                }
                            }
                        }
                        inner_response = Some(label);
                    }
                    // Ora e stato: in coda all'unica riga, oppure sotto.
                    if bare {
                        return;
                    }
                    let height = 15.0;
                    let rect = if short {
                        let row = ui.min_rect();
                        Rect::from_min_max(pos2(row.left(), row.bottom() - height - 1.0), row.right_bottom())
                    } else {
                        ui.allocate_exact_size(vec2(width, height), Sense::hover()).0
                    };
                    let mut right = rect.right();
                    if let Some((glyph, color, name)) = status {
                        let at = pos2(right, rect.center().y);
                        let mark = ui.painter().text(at, egui::Align2::RIGHT_CENTER, glyph, FontId::proportional(14.0), color);
                        ui.interact(mark, ui.scope_id().with("stato"), Sense::hover()).on_hover_text(name);
                        right -= 18.0;
                    }
                    let time = ui.painter().text(pos2(right, rect.center().y), egui::Align2::RIGHT_CENTER, &footer, small, soft);
                    if msg.starred {
                        let at = pos2(time.left() - 5.0, rect.center().y);
                        ui.painter().text(at, egui::Align2::RIGHT_CENTER, icon::STAR, FontId::proportional(12.0), soft);
                    }
                });
                if !msg.reactions.is_empty() {
                    // Le reazioni si appoggiano sul bordo della bolla, dal lato opposto all'ora.
                    ui.add_space(-6.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 3.0;
                        ui.add_space(8.0);
                        for reaction in &msg.reactions {
                            let text = if reaction.count > 1 { format!("{} {}", reaction.emoji, reaction.count) } else { reaction.emoji.clone() };
                            let (fill, ink) = if reaction.mine { (cover, Color32::WHITE) } else { (t.incoming, t.ink) };
                            let chip = egui::Button::new(RichText::new(text).size(13.0).color(ink)).fill(fill).corner_radius(12).stroke(egui::Stroke::new(2.0, t.page)).min_size(vec2(32.0, 25.0));
                            let hint = if reaction.mine { t!("Togli la reazione", "Remove the reaction") } else { t!("Aggiungi la stessa reazione", "Add the same reaction") };
                            let mut chip = ui.add(chip);
                            if chip.hovered() {
                                ask_reactors(ui, chat, msg, wishes);
                            }
                            let who = |ui: &mut Ui| {
                                ui.set_max_width(280.0);
                                ui.label(who_reacted(reaction));
                                ui.weak(hint);
                            };
                            if self.showing_who && reaction.who.len() > 1 {
                                chip.show_tooltip_ui(who);
                            } else {
                                chip = chip.on_hover_ui(who);
                            }
                            if chip.clicked() {
                                let emoji = if reaction.mine { String::new() } else { reaction.emoji.clone() };
                                wishes.push(Wish::Act(Action::React { chat: chat.id.clone(), id: msg.id.clone(), emoji }));
                            }
                        }
                    });
                }
            })
            .response;
        let rect = response.rect;
        if faces && !mine && ends {
            let face = Rect::from_min_size(pos2(area.left() - 38.0, rect.bottom() - 30.0), vec2(30.0, 30.0));
            self.face(ui, face, &chat.account, &msg.sender, &msg.sender_name);
            self.enlargeable(ui, face, Id::unique(("foto-di", &msg.id)), &chat.account, &msg.sender, &msg.sender_name);
        }
        if !msg.deleted {
            let response = match inner_response {
                Some(label) => response.union(label),
                None => response,
            };
            if response.double_clicked() && !(msg.from_me && msg.status <= delivery::PENDING) {
                wishes.push(Wish::Reply(msg.clone()));
            }
            response.context_menu(|ui| message_menu(ui, chat, msg, wishes));
            if msg.from_me && msg.status == delivery::FAILED {
                // Il pulsante sta sotto la bolla: quelle corte non lo conterrebbero.
                let place = Rect::from_min_size(pos2(area.left(), rect.bottom() + 4.0), vec2(area.width(), 28.0));
                ui.scope_builder(UiBuilder::new().id_salt(("riprova", &msg.id)).max_rect(place).layout(Layout::right_to_left(Align::Center)), |ui| {
                    let text = RichText::new(format!("{}  {}", icon::ARROW_CLOCKWISE, t!("Non inviato, riprova", "Not sent, try again"))).size(13.0).color(t.danger);
                    let button = egui::Button::new(text).fill(if self.walled { t.page } else { t.incoming }).corner_radius(14).min_size(vec2(0.0, 28.0));
                    if ui.add(button).clicked() {
                        wishes.push(Wish::Act(Action::Retry { chat: chat.id.clone(), id: msg.id.clone() }));
                    }
                });
            } else if msg.status > delivery::PENDING || !msg.from_me {
                self.quick_actions(ui, msg, rect, area, wishes);
            }
        }
        rect
    }

    /// Rispondi, reagisci e altro, accanto al messaggio sotto il puntatore.
    fn quick_actions(&mut self, ui: &mut Ui, msg: &Msg, rect: Rect, area: Rect, wishes: &mut Vec<Wish>) {
        let Some(chat) = self.open.clone() else { return };
        let id = Id::unique(("azioni", &msg.id));
        let popup_id = id.with("reazioni");
        let row = Rect::from_x_y_ranges(area.x_range(), rect.y_range());
        let popup_open = egui::Popup::is_id_open(ui.ctx(), popup_id);
        if !popup_open && !(ui.rect_contains_pointer(row) && ui.is_enabled()) {
            return;
        }
        let size = vec2(68.0, 32.0);
        let top = rect.top().max(ui.clip_rect().top());
        let at = if msg.from_me { pos2(rect.left() - size.x - 4.0, top) } else { pos2(rect.right() + 4.0, top) };
        // Doppio clic nello spazio vuoto della riga: si risponde, come sulla nuvoletta.
        let twice = ui.input(|i| i.pointer.button_double_clicked(egui::PointerButton::Primary).then(|| i.pointer.interact_pos()).flatten());
        let bar_rect = Rect::from_min_size(at, size);
        if twice.is_some_and(|pos| !popup_open && row.contains(pos) && !rect.contains(pos) && !bar_rect.contains(pos)) {
            wishes.push(Wish::Reply(msg.clone()));
        }
        let builder = UiBuilder::new().id_salt(id).max_rect(Rect::from_min_size(at, size)).layout(Layout::left_to_right(Align::Min));
        if self.walled {
            ui.painter().rect_filled(Rect::from_min_size(at, size), 16.0, Theme::of(ui).page);
        }
        let mut bar = ui.new_child(builder);
        bar.spacing_mut().item_spacing.x = 4.0;
        if icon_button(&mut bar, icon::ARROW_BEND_UP_LEFT, t!("Rispondi", "Reply")).clicked() {
            wishes.push(Wish::Reply(msg.clone()));
        }
        let smile = icon_button(&mut bar, icon::SMILEY, t!("Reagisci", "React"));
        if smile.clicked() {
            self.emoji_search.clear();
        }
        let popup = egui::Popup::menu(&smile).id(popup_id).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside);
        popup.show(|ui| {
            ui.set_width(8.0 * 36.0 + 12.0);
            ui.set_height(330.0);
            if let Some(emoji) = self.emoji_picker(ui) {
                wishes.push(Wish::Act(Action::React { chat: chat.id.clone(), id: msg.id.clone(), emoji }));
                ui.close();
            }
        });
    }

    /// Una riga sola, come sul telefono: l'"1" nel cerchio e che cos'è. Se si può aprire, si preme.
    fn view_once(&mut self, ui: &mut Ui, chat: &ChatRow, msg: &Msg, wishes: &mut Vec<Wish>) {
        let ink = if msg.from_me { Color32::WHITE } else { Theme::of(ui).ink };
        let what = if msg.kind == Kind::Text { t!("Messaggio", "Message") } else { msg.kind.label() };
        let sealed = msg.once == once::SEALED && !msg.from_me;
        let (text, hint) = match msg.once {
            once::SEALED if sealed => (what.to_string(), t!("Si apre una volta sola, poi sparisce", "Opens once, then disappears")),
            once::PHONE_ONLY => (tf!("{what}, si apre dal telefono", "{what}, opens on your phone"), if chat.network == Network::WhatsApp { t!("WhatsApp non lo consegna ai computer", "WhatsApp doesn't deliver it to computers") } else { t!("Si autodistrugge: Piuma non ne tiene copia", "It self-destructs: Piuma keeps no copy") }),
            _ if msg.from_me => (what.to_string(), t!("Si vede una volta sola", "Can be viewed once")),
            _ => (t!("Aperto", "Opened").to_string(), t!("Era da vedere una volta sola", "Was view once")),
        };
        let font = if sealed { bold_font(14.5) } else { FontId::proportional(14.5) };
        let galley = ui.painter().layout_no_wrap(text.clone(), font, ink);
        let (rect, response) = ui.allocate_exact_size(vec2(galley.size().x + 32.0, 26.0), if sealed { Sense::click() } else { Sense::hover() });
        let at = pos2(rect.left() + 11.0, rect.center().y);
        if sealed {
            let shade = if response.hovered() || response.has_focus() { 1.0 } else { 0.85 };
            ui.painter().circle_filled(at, 11.0, ink.gamma_multiply(shade));
        } else {
            ui.painter().circle_stroke(at, 10.0, egui::Stroke::new(1.5, ink.gamma_multiply(0.7)));
        }
        let number = if sealed { Theme::of(ui).incoming } else { ink };
        ui.painter().text(at, egui::Align2::CENTER_CENTER, "1", bold_font(12.5), number);
        ui.painter().galley(pos2(rect.left() + 32.0, rect.center().y - galley.size().y / 2.0), galley, ink);
        if sealed {
            response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, tf!("Apri {text}, una volta sola", "Open {text}, view once")));
        }
        let response = if sealed { response.on_hover_cursor(egui::CursorIcon::PointingHand) } else { response };
        if response.on_hover_text(hint).clicked() {
            wishes.push(Wish::Act(Action::ViewOnce { chat: chat.id.clone(), id: msg.id.clone() }));
        }
    }

    fn media(&mut self, ui: &mut Ui, chat: &ChatRow, msg: &Msg, width: f32, soft: Color32, wishes: &mut Vec<Wish>) {
        let ink = if msg.from_me { Color32::WHITE } else { Theme::of(ui).ink };
        let here = !msg.file.is_empty();
        let fetch = |auto| Action::Download { chat: chat.id.clone(), id: msg.id.clone(), auto };
        let download = || fetch(false);
        // Foto, adesivi e vocali si scaricano quando compaiono; il resto a richiesta.
        let light = matches!(msg.kind, Kind::Image | Kind::Sticker | Kind::Voice | Kind::Gif);
        let sound = self.sticker_sound(chat, msg);
        let ready = here && sound.as_ref().is_none_or(|path| path.exists());
        // Su Tacitus le prime foto di un contatto aspettano un sì.
        let consent = if here || chat.network != Network::Tacitus { Consent::Allow } else { crate::tacitus::consent(&self.hub, chat, msg) };
        let open = consent == Consent::Allow;
        let get = match consent {
            Consent::Allow => t!("Scarica", "Download"),
            Consent::Ask => t!("Aspetta che tu la accetti", "Waiting for you to accept"),
            Consent::Block => t!("Bloccata", "Blocked"),
        };
        if !ready && light && open && self.setting("auto_download", true) && ui.is_rect_visible(ui.max_rect().intersect(ui.clip_rect()))
            && self.requested.insert(format!("file {} {}", chat.id, msg.id))
        {
            wishes.push(Wish::Act(fetch(true)));
        }
        match msg.kind {
            Kind::Text => {}
            Kind::Image | Kind::Gif => {
                // La foto riempie la bolla fin quasi al bordo; se è molto alta si ritaglia al centro.
                let visible = ui.is_rect_visible(Rect::from_min_size(ui.cursor().min, vec2(width, 340.0)));
                let still = self.preview(ui.ctx(), chat, msg);
                let moving = if here && visible && msg.kind == Kind::Gif { self.clip(ui.ctx(), &msg.file) } else { None };
                let picture = moving.map_or(still, |frame| Ok(Some(frame)));
                let full = width + 18.0;
                let ratio = match &picture {
                    Ok(Some(texture)) => texture.resolution_vec2().y / texture.resolution_vec2().x.max(1.0),
                    _ => 0.62,
                };
                let height = (full * ratio).clamp(90.0, 340.0);
                let flush = ui.cursor().top() - ui.max_rect().top() < 1.0;
                let (space, response) = ui.allocate_exact_size(vec2(width, height - 4.0 - if flush { 4.0 } else { 0.0 }), Sense::click());
                let rect = Rect::from_min_max(pos2(space.left() - 9.0, space.top() - if flush { 4.0 } else { 0.0 }), pos2(space.right() + 9.0, space.bottom() + 4.0));
                response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, msg.kind.label()));
                // L'immagine prende i clic al posto della bolla: il menu va messo anche qui, e così sotto.
                response.context_menu(|ui| message_menu(ui, chat, msg, wishes));
                match picture {
                    // Non ancora scaricata: si vede la miniatura arrivata con il messaggio.
                    Ok(Some(texture)) if !here => {
                        paint_cropped(ui, &texture, rect, 14);
                        badge(ui, rect, &response, icon::DOWNLOAD_SIMPLE);
                        if response.clicked() {
                            wishes.push(Wish::Act(download()));
                        }
                    }
                    Ok(Some(texture)) => {
                        paint_cropped(ui, &texture, rect, 14);
                        if msg.kind == Kind::Gif {
                            return;
                        }
                        if response.on_hover_cursor(egui::CursorIcon::ZoomIn).clicked() {
                            wishes.push(Wish::Zoom(msg.file.clone()));
                        }
                    }
                    other => {
                        ui.painter().rect_filled(rect, 14.0, ink.gamma_multiply(0.07));
                        let text = match other {
                            Err(()) if here => t!("Immagine non leggibile", "Couldn't read the image"),
                            _ if here => t!("Carico…", "Loading…"),
                            _ => get,
                        };
                        ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, text, FontId::proportional(13.0), soft);
                        if response.clicked() && !here && open {
                            wishes.push(Wish::Act(download()));
                        }
                    }
                }
            }
            Kind::Sticker => {
                let playing = self.player.as_ref().is_some_and(|p| p.id == msg.id && !p.paused());
                let id = Id::unique(("adesivo in chat", &msg.id));
                // Si muove mentre suona, o con il puntatore sopra.
                let lively = here && (playing || ui.ctx().read_response(id).is_some_and(|r| r.hovered()));
                let moving = if lively { self.clip(ui.ctx(), &msg.file) } else { None };
                let picture = if let Some(moving) = moving { Ok(Some(moving)) } else if here { self.pictures.get(ui.ctx(), &msg.file, 720) } else { Ok(None) };
                match picture {
                    Ok(Some(texture)) => {
                        let size = texture.resolution_vec2();
                        let scale = (width / size.x).min(340.0 / size.y).min(1.0);
                        let (rect, _) = ui.allocate_exact_size(size * scale, Sense::hover());
                        let response = ui.interact(rect, id, Sense::click());
                        egui::Image::new(&texture).corner_radius(9).paint_at(ui, rect);
                        response.context_menu(|ui| message_menu(ui, chat, msg, wishes));
                        if sound.is_none() {
                            response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Image, true, msg.kind.label()));
                        } else {
                            let name = if playing { t!("Ferma lo sticker", "Stop the sticker") } else { t!("Ascolta lo sticker", "Play the sticker") };
                            sound_mark(ui, rect, &response, if playing { icon::STOP } else { icon::SPEAKER_HIGH }, 14.0);
                            response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, name));
                            if response.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(name).clicked() {
                                wishes.push(Wish::Sound(msg.clone()));
                            }
                        }
                    }
                    other => {
                        let (rect, response) = ui.allocate_exact_size(vec2(width, width), Sense::click());
                        response.context_menu(|ui| message_menu(ui, chat, msg, wishes));
                        ui.painter().rect_filled(rect, 9.0, ink.gamma_multiply(0.07));
                        let text = match other {
                            Err(()) => t!("Immagine non leggibile", "Couldn't read the image"),
                            _ if here => t!("Carico…", "Loading…"),
                            _ => get,
                        };
                        ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, text, FontId::proportional(13.0), soft);
                        if response.clicked() && !here && open {
                            wishes.push(Wish::Act(download()));
                        }
                    }
                }
            }
            Kind::Voice | Kind::Audio => self.sound(ui, chat, msg, width, ink, soft, wishes),
            // Il primo fotogramma se il video è sul Mac, altrimenti la miniatura arrivata con il messaggio.
            Kind::Video if let Ok(Some(texture)) = self.preview(ui.ctx(), chat, msg) => {
                let size = texture.resolution_vec2();
                let height = ((width + 18.0) * size.y / size.x.max(1.0)).clamp(90.0, 340.0);
                let (space, response) = ui.allocate_exact_size(vec2(width, height - 4.0), Sense::click());
                let rect = Rect::from_min_max(space.min - vec2(9.0, 0.0), space.max + vec2(9.0, 4.0));
                paint_cropped(ui, &texture, rect, 14);
                badge(ui, rect, &response, if here { icon::PLAY } else { icon::DOWNLOAD_SIMPLE });
                response.context_menu(|ui| message_menu(ui, chat, msg, wishes));
                response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, if here { t!("Guarda il video", "Watch the video") } else { t!("Scarica il video", "Download the video") }));
                if response.clicked() {
                    if here {
                        wishes.push(Wish::Zoom(msg.file.clone()));
                    } else {
                        // Appena arriva parte da solo.
                        self.awaited = Some(msg.id.clone());
                        wishes.push(Wish::Act(download()));
                    }
                }
            }
            Kind::Video | Kind::Document => {
                let glyph = match msg.kind {
                    Kind::Video => icon::VIDEO_CAMERA,
                    _ => icon::FILE,
                };
                let name = if msg.kind == Kind::Document && !msg.text.is_empty() { msg.text.as_str() } else { msg.kind.label() };
                let (rect, response) = ui.allocate_exact_size(vec2(width, 44.0), Sense::click());
                response.context_menu(|ui| message_menu(ui, chat, msg, wishes));
                let shade = if response.hovered() || response.has_focus() { 0.24 } else { 0.13 };
                let at = pos2(rect.left() + 19.0, rect.center().y);
                ui.painter().circle_filled(at, 19.0, ink.gamma_multiply(shade));
                ui.painter().text(at, egui::Align2::CENTER_CENTER, glyph, FontId::proportional(20.0), ink);
                let right = rect.right();
                line(ui, name, rect.min + vec2(48.0, 6.0), right, bold_font(13.0), ink);
                let hint = if here { t!("Apri", "Open") } else { get };
                line(ui, hint, rect.min + vec2(48.0, 23.0), right, FontId::proportional(12.0), soft);
                response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, format!("{hint} {name}")));
                if response.clicked() && (here || open) {
                    wishes.push(if here { Wish::OpenFile(msg.file.clone()) } else { Wish::Act(download()) });
                }
            }
            Kind::Contact => {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(icon::USER).size(20.0));
                    ui.label(bold(t!("Contatto", "Contact"), 13.0));
                });
            }
            Kind::Location => {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(icon::MAP_PIN).size(20.0));
                    ui.label(bold(t!("Posizione", "Location"), 13.0));
                });
            }
            Kind::Poll => {
                ui.add(egui::Label::new(bold(&msg.text, 14.5)).wrap());
                let total: usize = msg.poll.iter().map(|o| o.votes).max().unwrap_or(0).max(1);
                for option in &msg.poll {
                    let named = option.votes > 0;
                    let (rect, response) = ui.allocate_exact_size(vec2(width, if named { 50.0 } else { 34.0 }), Sense::click());
                    if response.hovered() || response.has_focus() {
                        ui.painter().rect_filled(rect, 9.0, ink.gamma_multiply(0.07));
                    }
                    let voters = people(option.mine, &option.who, option.votes);
                    if named {
                        line(ui, &voters, rect.min + vec2(25.0, 31.0), rect.right() - 6.0, FontId::proportional(12.0), soft);
                    }
                    let glyph = if option.mine { icon::CHECK_CIRCLE } else { icon::CIRCLE };
                    let at = pos2(rect.left() + 10.0, rect.top() + 12.0);
                    ui.painter().text(at, egui::Align2::CENTER_CENTER, glyph, FontId::proportional(17.0), ink);
                    let votes = option.votes.to_string();
                    let count = ui.painter().text(rect.right_top() + vec2(-6.0, 4.0), egui::Align2::RIGHT_TOP, votes, bold_font(13.0), ink);
                    line(ui, &option.name, rect.min + vec2(25.0, 4.0), count.left() - 6.0, FontId::proportional(13.5), ink);
                    let bar = Rect::from_min_max(rect.min + vec2(25.0, 26.0), pos2(rect.right() - 6.0, rect.top() + 30.0));
                    ui.painter().rect_filled(bar, 2.0, ink.gamma_multiply(0.15));
                    let done = bar.width() * option.votes as f32 / total as f32;
                    ui.painter().rect_filled(Rect::from_min_size(bar.min, vec2(done, bar.height())), 2.0, ink.gamma_multiply(0.75));
                    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, true, option.mine, format!("{}. {voters}", option.name)));
                    response.context_menu(|ui| message_menu(ui, chat, msg, wishes));
                    if response.clicked() {
                        let options = msg
                            .poll
                            .iter()
                            .filter(|o| if o.name == option.name { !o.mine } else { o.mine })
                            .map(|o| o.name.clone())
                            .collect();
                        wishes.push(Wish::Act(Action::Vote { chat: chat.id.clone(), id: msg.id.clone(), options }));
                    }
                }
            }
        }
    }

    /// Immagini e file incollati diventano allegati.
    fn pasted(&mut self, ui: &mut Ui, chat: &ChatRow) {
        let (text, image) = ui.input(|i| {
            let text = i.events.iter().any(|e| matches!(e, egui::Event::Paste(_)));
            (text, i.events.iter().find_map(|e| if let egui::Event::PasteImage(image) = e { Some(image.clone()) } else { None }))
        });
        if text || image.is_some() {
            // Un file copiato nel Finder porta con sé anche il suo nome come testo.
            let files = arboard::Clipboard::new().and_then(|mut c| c.get().file_list()).unwrap_or_default();
            let files: Vec<PathBuf> = files.into_iter().filter(|p| p.is_file()).collect();
            if !files.is_empty() {
                ui.input_mut(|i| i.events.retain(|e| !matches!(e, egui::Event::Paste(_) | egui::Event::PasteImage(_))));
                self.attachments.extend(files.into_iter().map(|path| (path, false)));
                self.focus_input = true;
                return;
            }
        }
        let Some(picture) = image else { return };
        let saved = self.hub.media_dir(&chat.account).map_err(anyhow::Error::from).and_then(|dir| {
            let path = dir.join(format!("incollata-{}.png", jiff::Timestamp::now().as_millisecond()));
            let bytes: Vec<u8> = picture.pixels().iter().flat_map(|p| p.to_srgba_unmultiplied()).collect();
            image::save_buffer(&path, &bytes, picture.width() as u32, picture.height() as u32, image::ColorType::Rgba8)?;
            Ok(path)
        });
        match saved {
            Ok(path) => self.attachments.push((path, false)),
            Err(e) => self.fail(tf!("Immagine non incollata: {e:#}", "Image not pasted: {e:#}")),
        }
        self.focus_input = true;
    }

    /// Dopo una "@" in un gruppo propone le persone: frecce e Invio per scegliere, o un clic.
    fn suggest(&mut self, ui: &mut Ui, chat: &ChatRow, field: Id) {
        if !chat.is_group() || !ui.memory(|m| m.has_focus(field)) {
            return;
        }
        let cursor = self.cursor(ui, field);
        let Some((start, wanted)) = mention_at(&self.input, cursor) else {
            self.mention_index = 0;
            return;
        };
        let Some(group) = self.hub.live(&chat.account, &chat.id).group else {
            if self.requested.insert(format!("persone {} {}", chat.account, chat.id)) {
                self.act(&chat.account, Action::Info { chat: chat.id.clone() });
            }
            return;
        };
        let wanted = wanted.to_lowercase();
        let everyone = Member { name: EVERYONE.into(), address: EVERYONE.into(), ..Default::default() };
        let all = (chat.network == Network::WhatsApp && group.can_call_everyone() && ["all", "tutti"].iter().any(|w| w.starts_with(&wanted))).then_some(&everyone);
        let found: Vec<_> = all.into_iter().chain(group.members.iter().filter(|m| !m.me && m.name.to_lowercase().split(' ').any(|w| w.starts_with(&wanted)) || wanted.is_empty() && !m.me)).take(6).collect();
        if found.is_empty() {
            return;
        }
        let (index, pick) = choose(ui, self.mention_index, found.len());
        self.mention_index = index;
        let mut chosen = pick.then_some(self.mention_index);
        let t = Theme::of(ui);
        Frame::new().fill(t.incoming).corner_radius(14).inner_margin(6).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for (index, member) in found.iter().enumerate() {
                let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width().min(320.0), 36.0), Sense::click());
                if index == self.mention_index || response.hovered() {
                    ui.painter().rect_filled(rect, 9.0, t.wash(index == self.mention_index));
                }
                let circle = Rect::from_min_size(rect.min + vec2(6.0, 5.0), vec2(26.0, 26.0));
                let shown = if member.address == EVERYONE {
                    ui.painter().circle_filled(circle.center(), 13.0, t.wash(true));
                    ui.painter().text(circle.center(), egui::Align2::CENTER_CENTER, icon::MEGAPHONE, FontId::proportional(15.0), t.ink);
                    t!("Tutto il gruppo (@all)", "Whole group (@all)")
                } else {
                    self.face(ui, circle, &chat.account, &member.id, &member.name);
                    member.name.as_str()
                };
                line(ui, shown, rect.min + vec2(42.0, 9.0), rect.right() - 6.0, FontId::proportional(14.0), t.ink);
                response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, tf!("Tagga {shown}", "Mention {shown}")));
                if response.clicked() {
                    chosen = Some(index);
                }
            }
        });
        if let Some(member) = chosen.and_then(|index| found.get(index)) {
            self.mentions.push((member.name.clone(), member.address.clone()));
            self.mention_index = 0;
            self.replace_typed(ui, field, start..cursor, &format!("@{}", member.name));
        }
    }

    /// Dove sta il cursore nel campo, in caratteri.
    pub(super) fn cursor(&self, ui: &Ui, field: Id) -> usize {
        egui::text_edit::TextEditState::load(ui.ctx(), field)
            .and_then(|s| s.cursor.char_range())
            .map_or(self.input.chars().count(), |r| r.primary.index.0)
    }

    /// Al posto di ciò che si è cominciato a scrivere mette la voce scelta, e il cursore subito dopo.
    pub(super) fn replace_typed(&mut self, ui: &Ui, field: Id, typed: std::ops::Range<usize>, chosen: &str) {
        let before: String = self.input.chars().take(typed.start).collect();
        let after: String = self.input.chars().skip(typed.end).collect();
        let space = if after.starts_with(' ') { "" } else { " " };
        let at = typed.start + chosen.chars().count() + 1;
        self.input = format!("{before}{chosen}{space}{after}");
        if let Some(mut state) = egui::text_edit::TextEditState::load(ui.ctx(), field) {
            state.cursor.set_char_range(Some(egui::text::CCursorRange::one(egui::text::CCursor::new(at))));
            state.store(ui.ctx(), field);
        }
        ui.memory_mut(|m| m.request_focus(field));
    }

    /// File trascinati sulla finestra.
    fn dropped(&mut self, ui: &mut Ui, chat: &ChatRow) {
        self.pasted(ui, chat);
        let (files, hovering) = ui.input(|i| {
            let files: Vec<PathBuf> = i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).filter(|p| p.is_file()).collect();
            (files, !i.raw.hovered_files.is_empty())
        });
        self.attachments.extend(files.into_iter().map(|path| (path, false)));
        if hovering {
            let rect = ui.max_rect();
            ui.painter().rect_filled(rect, 12.0, self.cover(&chat.account).gamma_multiply(0.92));
            ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, t!("Lascia qui per allegare", "Drop here to attach"), bold_font(18.0), Color32::WHITE);
        }
    }

    /// Su Tacitus la cifratura con una persona si apre solo quando si è in linea insieme: senza dirlo, sembra un guasto.
    fn waiting_for(&self, chat: &ChatRow, live: &Live) -> Option<String> {
        if chat.network != Network::Tacitus || self.hub.status(&chat.account) != Some(super::Status::Online) {
            return None;
        }
        let stuck = |m: &Msg| m.from_me && m.status == delivery::PENDING && m.ts + 3 < jiff::Timestamp::now().as_second();
        if !live.online && self.messages.iter().any(stuck) {
            return Some(if chat.is_group() {
                t!("Nessuno del gruppo è in linea. Il primo messaggio da qui parte appena sei in linea insieme a qualcuno.", "Nobody in the group is online. Your first message from here goes out as soon as you're online together with someone.").into()
            } else {
                tf!("{} non è in linea. Il primo messaggio da qui parte appena siete in linea insieme: tieni Piuma aperta.", "{} is offline. Your first message from here goes out as soon as you're both online: keep Piuma open.", chat.title)
            });
        }
        match live.unreached.as_slice() {
            [] => None,
            [one] => Some(tf!("{one} leggerà i messaggi scritti da qui appena siete in linea insieme.", "{one} can read your messages from here once you're both online.")),
            [one, two] => Some(tf!("{one} e {two} leggeranno i messaggi scritti da qui appena siete in linea insieme.", "{one} and {two} can read your messages from here once you're online together.")),
            [one, rest @ ..] => {
                let more = rest.len();
                Some(tf!("{one} e altre {more} persone leggeranno i messaggi scritti da qui appena siete in linea insieme.", "{one} and {more} others can read your messages from here once you're online together."))
            }
        }
    }

    fn composer(&mut self, ui: &mut Ui, chat: &ChatRow, cover: Color32) {
        let t = Theme::of(ui);
        let label = self.label(&chat.account).to_string();
        let whatsapp = chat.network == Network::WhatsApp;
        let live = self.hub.live(&chat.account, &chat.id);
        if live.blocked {
            ui.horizontal(|ui| {
                ui.label(t!("Hai bloccato questo contatto.", "You blocked this contact."));
                if plain(ui, t!("Sblocca", "Unblock")) {
                    self.act(&chat.account, Action::Block { chat: chat.id.clone(), on: false });
                }
            });
            return;
        }
        if matches!(chat.role, role::TACITUS_REQUEST | role::TACITUS_INVITE) {
            ui.horizontal(|ui| {
                let note = if chat.role == role::TACITUS_INVITE { t!("Ti invita in questo gruppo.", "You're invited to this group.") } else { t!("Chiede di poterti scrivere.", "Wants to chat with you.") };
                ui.label(note);
                for (text, accept) in [(t!("Accetta", "Accept"), true), (t!("Rifiuta", "Decline"), false)] {
                    if if accept { super::theme::primary(ui, text, cover, true) } else { plain(ui, text) } {
                        self.act(&chat.account, Action::Respond { chat: chat.id.clone(), accept });
                    }
                }
            });
            return;
        }
        if chat.role == role::TACITUS_WAITING {
            ui.label(t!("Richiesta inviata: potrai scrivere quando verrà accettata.", "Request sent: you can write once it's accepted."));
            return;
        }
        if chat.visiting && (chat.is_channel() || chat.is_group()) {
            ui.horizontal(|ui| {
                let (note, join) = if chat.is_channel() {
                    (t!("Non segui questo canale.", "You don't follow this channel."), t!("Segui", "Follow"))
                } else {
                    (t!("Non fai parte di questo gruppo.", "You're not in this group."), t!("Entra nel gruppo", "Join the group"))
                };
                ui.label(note);
                if super::theme::primary(ui, join, cover, true) {
                    self.act(&chat.account, Action::Follow { chat: chat.id.clone() });
                }
            });
            return;
        }
        if chat.is_channel() {
            ui.label(t!("Nei canali scrive solo chi li gestisce.", "Only admins can write in channels."));
            return;
        }
        if live.group.as_ref().is_some_and(|g| g.only_admins_write && !g.i_am_admin) {
            ui.label(t!("In questo gruppo scrivono solo gli amministratori.", "Only admins can write in this group."));
            return;
        }

        ui.spacing_mut().item_spacing.y = 6.0;
        if chat.network == Network::Tacitus && live.files == Consent::Ask && crate::tacitus::asks(&self.hub, chat, &self.messages) {
            ui.label(bold(&tf!("Accettare foto e video da {}?", "Accept photos and videos from {}?", chat.title), 14.0));
            let note = t!("Se accetti, riceverai anche i prossimi. Se rifiuti, blocchi tutti i suoi file. Puoi cambiare scelta nelle informazioni della chat.", "If you accept, you'll get the next ones too. If you decline, all their files are blocked. You can change this in the chat's info.");
            ui.label(RichText::new(note).size(13.0).color(t.soft));
            ui.horizontal(|ui| {
                for (text, consent) in [(t!("Accetta", "Accept"), Consent::Allow), (t!("Rifiuta", "Decline"), Consent::Block)] {
                    if if consent == Consent::Allow { super::theme::primary(ui, text, cover, true) } else { plain(ui, text) } {
                        self.act(&chat.account, Action::AcceptFiles { chat: chat.id.clone(), consent });
                    }
                }
            });
        }
        if let Some(note) = self.waiting_for(chat, &live) {
            ui.label(egui::RichText::new(note).size(13.0).color(t.soft));
        }
        let context = match (&self.editing, &self.reply) {
            (Some(_), _) => Some(t!("Modifichi un messaggio", "Editing a message").to_string()),
            (_, Some(msg)) => {
                let who = if msg.from_me { "te" } else if msg.sender_name.is_empty() { &chat.title } else { &msg.sender_name };
                Some(tf!("Rispondi a {who}: {}", "Replying to {who}: {}", msg.summary().replace('\n', " ")))
            }
            _ => None,
        };
        if let Some(context) = context {
            ui.allocate_ui_with_layout(vec2(ui.available_width(), 32.0), Layout::right_to_left(Align::Center), |ui| {
                if icon_button(ui, icon::X, t!("Annulla (Esc)", "Cancel (Esc)")).clicked() {
                    self.reply = None;
                    if self.editing.take().is_some() {
                        self.input.clear();
                    }
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    ui.add_space(50.0);
                    ui.add(egui::Label::new(RichText::new(context).size(13.0).color(t.soft)).truncate());
                });
            });
        }
        self.attachment_row(ui);
        self.upcoming_card(ui, chat);

        if let Some(recorder) = &self.recorder {
            let seconds = recorder.seconds();
            ui.ctx().request_repaint_after(Duration::from_millis(250));
            let mut send = false;
            let mut cancel = false;
            let mut words = false;
            ui.horizontal(|ui| {
                ui.label(RichText::new(icon::MICROPHONE).size(18.0));
                ui.label(tf!("Registro {}", "Recording {}", clock(seconds)));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    send = round_button(ui, icon::ARROW_UP, t!("Invia il vocale", "Send the voice message"), cover, Color32::WHITE).clicked();
                    words = icon_button(ui, icon::TEXT_AA, t!("Trasforma in testo", "Turn into text")).clicked();
                    cancel = icon_button(ui, icon::TRASH, t!("Butta la registrazione", "Discard the recording")).clicked();
                });
            });
            if cancel {
                self.recorder = None;
            } else if words {
                self.dictate(chat);
            } else if send {
                self.send_voice(chat);
            }
            return;
        }

        let field = field_id(chat);
        if !self.suggest_emoji(ui, field) {
            self.suggest(ui, chat, field);
        }
        // I pulsanti restano in basso anche quando il campo cresce: l'altezza è quella del disegno precedente.
        let height_id = Id::unique("altezza-campo");
        let height = ui.data(|d| d.get_temp::<f32>(height_id)).unwrap_or(32.0).max(32.0);
        ui.allocate_ui_with_layout(vec2(ui.available_width(), height + 6.0), Layout::left_to_right(Align::Max), |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let attach = round_button(ui, icon::PLUS, t!("Allega", "Attach"), t.incoming, t.ink);
            egui::Popup::menu(&attach).show(|ui| {
                if ui.button(t!("Foto, video o audio", "Photo, video or audio")).clicked() {
                    self.pick(false);
                    ui.close();
                }
                if ui.button(t!("Documento", "Document")).clicked() {
                    self.pick(true);
                    ui.close();
                }
                // Contatti e sondaggi su Telegram per ora non si mandano.
                if chat.network == Network::Telegram {
                    return;
                }
                if ui.button(t!("Contatto", "Contact")).clicked() {
                    self.show_panel(Panel::Contact);
                    ui.close();
                }
                // Tacitus ha i sondaggi solo nei gruppi.
                if (whatsapp || chat.is_group()) && ui.button(t!("Sondaggio", "Poll")).clicked() {
                    self.show_panel(Panel::Poll);
                    ui.close();
                }
            });
            let field_id = field_id(chat);
            // Il nome dell'account è sempre scritto dove si sta per scrivere.
            let mut title: String = chat.title.chars().take(28).collect();
            if title.len() < chat.title.len() {
                title.push('…');
            }
            let hint = if self.hub.scribe.working(&format!("dettato {} {}", chat.account, chat.id)) {
                t!("Scrivo quello che hai detto…", "Writing what you said…").into()
            } else if self.once_mode {
                t!("Si vedrà una volta sola", "Will be viewed once").into()
            } else if !self.attachments.is_empty() {
                t!("Aggiungi una didascalia", "Add a caption").into()
            } else if chat.role == role::TACITUS_NOTES {
                t!("Scrivi una nota per te", "Write a note to yourself").into()
            } else if ui.available_width() < 480.0 {
                tf!("Messaggio da {label}", "Message from {label}")
            } else {
                tf!("Messaggio per {title}, da {label}", "Message {title}, from {label}")
            };
            let empty = self.input.trim().is_empty() && self.attachments.is_empty();
            let voice = empty && self.editing.is_none();
            let width = ui.available_width() - 46.0;
            let (frame, _) = ui.allocate_exact_size(vec2(width, height + 6.0), Sense::hover());
            let active = ui.memory(|m| m.has_focus(field_id));
            let stroke = egui::Stroke::new(1.0, if active { t.soft } else { t.line });
            ui.painter().rect(frame, 19.0, t.incoming.lerp_to_gamma(t.page, 0.4), stroke, egui::StrokeKind::Inside);
            let mut inside = ui.new_child(
                UiBuilder::new().max_rect(frame.shrink2(vec2(6.0, 3.0))).layout(Layout::right_to_left(Align::Max)),
            );
            inside.spacing_mut().item_spacing.x = 0.0;
            // Come sul telefono: un "1" dentro il campo, pieno quando è acceso.
            if self.once_allowed {
                let on = self.once_mode;
                let name = if on { t!("Si vedrà una volta sola", "Will be viewed once") } else { t!("Fai vedere una volta sola", "Make it view once") };
                let (place, press) = inside.allocate_exact_size(vec2(32.0, 32.0), Sense::click());
                if on {
                    inside.painter().circle_filled(place.center(), 11.0, cover);
                } else {
                    let color = if press.hovered() || press.has_focus() { t.ink } else { t.soft };
                    inside.painter().circle_stroke(place.center(), 10.0, egui::Stroke::new(1.6, color));
                }
                let color = if on { Color32::WHITE } else { t.soft };
                inside.painter().text(place.center(), egui::Align2::CENTER_CENTER, "1", bold_font(13.0), color);
                press.widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, true, on, name));
                if press.on_hover_text(name).clicked() {
                    self.once_mode = !on;
                }
            }
            let record = voice && icon_button(&mut inside, icon::MICROPHONE, t!("Registra un vocale", "Record a voice message")).clicked();
            if icon_button(&mut inside, icon::SMILEY, if whatsapp { t!("Emoji, sticker e GIF", "Emoji, stickers and GIFs") } else { t!("Emoji e GIF", "Emoji and GIFs") }).clicked() {
                if self.panel.as_ref().is_some_and(Panel::is_picker) {
                    self.panel = None;
                } else {
                    let last = self.picker_choices().into_iter().map(|(panel, _)| panel).find(|p| *p == self.picker);
                    self.show_panel(last.unwrap_or(Panel::Emoji));
                }
            }
            if !self.input.is_empty() {
                let button = icon_button(&mut inside, icon::TEXT_AA, t!("Formato del testo", "Text formatting"));
                egui::Popup::menu(&button).show(|ui| self.format_menu(ui, field_id));
            }
            self.format_keys(ui, field_id);
            // Oltre sei righe il campo scorre.
            let response = inside
                .with_layout(Layout::top_down(Align::Min), |ui| {
                    ScrollArea::vertical().id_salt("campo").min_scrolled_height(0.0).max_height(120.0).show(ui, |ui| {
                        ui.add(
                            TextEdit::multiline(&mut self.input)
                                .id(field_id)
                                .hint_text(RichText::new(hint).color(t.soft))
                                .frame(Frame::new().inner_margin(Margin::symmetric(8, 7)))
                                .desired_rows(1)
                                .desired_width(f32::INFINITY)
                                .return_key(KeyboardShortcut::new(Modifiers::SHIFT, Key::Enter)),
                        )
                    })
                })
                .inner
                .inner;
            if std::mem::take(&mut self.focus_input) {
                response.request_focus();
                if let Some(mut state) = egui::text_edit::TextEditState::load(ui.ctx(), field_id) {
                    let end = egui::text::CCursor::new(self.input.chars().count());
                    state.cursor.set_char_range(Some(egui::text::CCursorRange::one(end)));
                    state.store(ui.ctx(), field_id);
                }
            }
            let shown = response.rect.height().clamp(32.0, 120.0);
            if shown != height {
                ui.data_mut(|d| d.insert_temp(height_id, shown));
                ui.ctx().request_repaint();
            }
            if response.changed() {
                self.tell_typing(chat);
                self.continue_list(ui, field_id);
                // La chat sale in cima appena si comincia a scrivere, e torna al suo posto se si cancella tutto.
                if chat.draft.trim().is_empty() != self.input.trim().is_empty() {
                    self.save_draft();
                }
            }
            self.format_bar(ui, field_id, frame);
            let focused = response.has_focus();
            let enter = focused && ui.input(|i| i.key_pressed(Key::Enter) && i.modifiers.is_none());
            if focused && self.input.is_empty() && ui.input(|i| i.key_pressed(Key::ArrowUp) && i.modifiers.is_none()) {
                let last = self.messages.iter().rev().find(|m| editable(m)).cloned();
                if let Some(msg) = last {
                    self.begin_edit(msg);
                }
            }
            // Il tasto d'invio ha il colore dell'account; da vuoto è spento.
            let (fill, ink) = if empty { (t.incoming, t.soft) } else { (cover, Color32::WHITE) };
            let send = round_button(ui, icon::ARROW_UP, t!("Invia (Invio)", "Send (Enter)"), fill, ink).clicked();
            if record {
                self.player = None;
                if self.microphone_allowed() {
                    self.record();
                }
            } else if (send || enter) && !(empty && self.editing.is_none()) {
                self.send(chat);
            }
        });
    }

    pub(super) fn record(&mut self) {
        match Recorder::start() {
            Ok(recorder) => self.recorder = Some(recorder),
            Err(e) => self.fail(format!("{e:#}")),
        }
    }

    fn attachment_row(&mut self, ui: &mut Ui) {
        if self.attachments.is_empty() {
            (self.once_mode, self.once_allowed) = (false, false);
            return;
        }
        let mut remove = None;
        let mut zoom = None;
        ui.horizontal_wrapped(|ui| {
            for (index, (path, document)) in self.attachments.iter().enumerate() {
                let extension = path.extension().and_then(|e| e.to_str()).unwrap_or_default().to_lowercase();
                let film = matches!(extension.as_str(), "mp4" | "mov" | "m4v");
                let shown = !document && (is_picture(path) || film);
                if let Some(picture) = shown.then(|| self.pictures.get(ui.ctx(), &path.to_string_lossy(), 480)).and_then(Result::ok) {
                    // Si vede ciò che si sta per inviare; un clic la ingrandisce.
                    let ratio = picture.as_ref().map_or(1.4, |p| p.resolution_vec2().x / p.resolution_vec2().y.max(1.0));
                    let (rect, response) = ui.allocate_exact_size(vec2((130.0 * ratio).clamp(80.0, 230.0), 130.0), Sense::click());
                    match &picture {
                        Some(texture) => paint_cropped(ui, texture, rect, 14),
                        None => drop(ui.painter().rect_filled(rect, 14.0, Theme::of(ui).incoming)),
                    }
                    if film {
                        badge(ui, rect, &response, icon::PLAY);
                    }
                    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, t!("Ingrandisci l'allegato", "Enlarge the attachment")));
                    let close = Rect::from_center_size(rect.right_top() + vec2(-17.0, 17.0), vec2(26.0, 26.0));
                    let remove_it = ui.interact(close, Id::unique(("togli", index)), Sense::click());
                    let shade = if remove_it.hovered() || remove_it.has_focus() { 230 } else { 170 };
                    ui.painter().circle_filled(close.center(), 13.0, Color32::from_black_alpha(shade));
                    ui.painter().text(close.center(), egui::Align2::CENTER_CENTER, icon::X, FontId::proportional(14.0), Color32::WHITE);
                    remove_it.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, t!("Togli l'allegato", "Remove the attachment")));
                    if remove_it.on_hover_text(t!("Togli l'allegato", "Remove the attachment")).clicked() {
                        remove = Some(index);
                    } else if response.clicked() {
                        zoom = Some(path.clone());
                    }
                    continue;
                }
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                ui.label(name);
                if icon_button(ui, icon::X, t!("Togli l'allegato", "Remove the attachment")).clicked() {
                    remove = Some(index);
                }
            }
        });
        match zoom {
            Some(path) => self.photo = Some(path.to_string_lossy().into_owned()),
            None => {}
        }
        if let Some(index) = remove {
            self.attachments.remove(index);
        }
        let media = |path: &Path| {
            let extension = path.extension().and_then(|e| e.to_str()).unwrap_or_default().to_lowercase();
            is_picture(path) || matches!(extension.as_str(), "mp4" | "mov" | "m4v")
        };
        let whatsapp = self.open.as_ref().is_some_and(|c| c.network == Network::WhatsApp);
        self.once_allowed = whatsapp && !self.attachments.is_empty() && self.attachments.iter().all(|(path, document)| !document && media(path));
        self.once_mode &= self.once_allowed;
    }

    fn pick(&mut self, document: bool) {
        let mut dialog = rfd::FileDialog::new();
        if !document {
            dialog = dialog.add_filter(t!("Foto, video e audio", "Photos, videos and audio"), &["jpg", "jpeg", "png", "webp", "gif", "mp4", "mov", "m4v", "mp3", "m4a", "ogg", "opus", "aac"]);
        }
        for path in dialog.pick_files().unwrap_or_default() {
            self.attachments.push((path, document));
        }
        self.focus_input = true;
    }

    fn tell_typing(&mut self, chat: &ChatRow) {
        // Su WhatsApp chi non mostra di essere in linea non mostra neppure che scrive.
        let hidden = chat.network == Network::WhatsApp && !self.setting("show_online", false);
        if hidden || self.typing_sent.is_some_and(|at| at.elapsed() < Duration::from_secs(8)) {
            return;
        }
        self.typing_sent = Some(Instant::now());
        self.act(&chat.account, Action::Typing { chat: chat.id.clone(), on: !self.input.is_empty() });
    }

    fn send(&mut self, chat: &ChatRow) {
        let text = self.input.trim().to_string();
        let id = chat.id.clone();
        if let Some(message) = self.editing.take() {
            if text.is_empty() {
                self.editing = Some(message);
                return;
            }
            self.act(&chat.account, Action::Edit { chat: id, id: message, text });
        } else {
            let mut quote = self.reply.take().map(|m| m.id);
            // "@all" vale anche scritto a mano, senza passare dall'elenco.
            let telegram = chat.network == Network::Telegram;
            let tacitus = chat.network == Network::Tacitus;
            let allowed = chat.is_group() && chat.network == Network::WhatsApp && self.hub.live(&chat.account, &chat.id).group.is_some_and(|g| g.can_call_everyone());
            if allowed && !self.mentions.iter().any(|(_, id)| id == EVERYONE) {
                self.mentions.push((EVERYONE.into(), EVERYONE.into()));
            }
            let tagged = std::mem::take(&mut self.mentions);
            let (text, mut mentions) = if telegram {
                let mut tagged: Vec<_> = tagged.into_iter().filter(|(name, _)| text.contains(&format!("@{name}"))).collect();
                tagged.sort_by_key(|(name, _)| std::cmp::Reverse(name.len()));
                (text, tagged.iter().map(|(name, id)| format!("{name}\u{1f}{id}")).collect())
            } else if tacitus {
                // Qui il nome resta scritto com'è.
                let mut found: Vec<String> = tagged.into_iter().filter(|(name, _)| text.contains(&format!("@{name}"))).map(|(_, id)| id).collect();
                found.sort();
                found.dedup();
                (text, found)
            } else {
                address(text, &tagged)
            };
            let files = std::mem::take(&mut self.attachments);
            if files.is_empty() {
                if text.is_empty() {
                    return;
                }
                let card = self.typed_link.take().filter(|(url, _, wanted)| *wanted && text.contains(url.as_str()));
                // Parte solo se è già pronta: il messaggio non aspetta.
                let card = card.and_then(|(url, ..)| self.site_card(&self.hub.ctx.clone(), &url, true).map(|c| (url, (*c).clone())));
                self.act(&chat.account, Action::Text { chat: id, text, quote, mentions, card });
            } else {
                // La didascalia va con il primo file.
                let mut caption = text;
                for (path, as_document) in files {
                    let action = Action::File {
                        chat: id.clone(),
                        path,
                        caption: std::mem::take(&mut caption),
                        as_document,
                        once: self.once_mode,
                        quote: quote.take(),
                        mentions: std::mem::take(&mut mentions),
                    };
                    self.act(&chat.account, action);
                }
                self.once_mode = false;
            }
        }
        self.input.clear();
        self.mentions.clear();
        self.typing_sent = None;
        let _ = self.hub.store.set_draft(&chat.account, &chat.id, "");
        self.focus_input = true;
    }

    /// Dettato: la registrazione diventa testo nel campo, da rileggere prima di inviare.
    fn dictate(&mut self, chat: &ChatRow) {
        if !self.can_transcribe(None) {
            return;
        }
        self.dictated(chat);
    }

    pub(super) fn dictated(&mut self, chat: &ChatRow) {
        let Some(recorder) = self.recorder.take() else { return };
        let path = std::env::temp_dir().join(format!("piuma-dettato-{}.ogg", jiff::Timestamp::now().as_millisecond()));
        match recorder.finish(path) {
            Ok(voice) => crate::scribe::start(self.hub.clone(), Work::Dictation { account: chat.account.clone(), chat: chat.id.clone(), file: voice.path }),
            Err(e) => self.fail(format!("{e:#}")),
        }
    }

    fn send_voice(&mut self, chat: &ChatRow) {
        let Some(recorder) = self.recorder.take() else { return };
        let name = format!("vocale-{}.ogg", jiff::Timestamp::now().as_millisecond());
        let path = match self.hub.media_dir(&chat.account) {
            Ok(dir) => dir.join(name),
            Err(e) => return self.fail(tf!("Vocale non salvato: {e}", "Voice message not saved: {e}")),
        };
        match recorder.finish(path) {
            Ok(voice) => self.act(
                &chat.account,
                Action::Voice { chat: chat.id.clone(), path: voice.path, seconds: voice.seconds, waveform: voice.waveform },
            ),
            Err(e) => self.fail(format!("{e:#}")),
        }
    }
}

/// Il campo in cui si scrive: uno per chat.
pub fn field_id(chat: &ChatRow) -> Id {
    Id::unique(("campo", &chat.account, &chat.id))
}

/// Frecce per spostarsi in un elenco sopra il campo, Invio o Tab per scegliere.
pub fn choose(ui: &Ui, index: usize, count: usize) -> (usize, bool) {
    let (down, up, pick) = ui.input_mut(|i| {
        let none = Modifiers::NONE;
        (i.consume_key(none, Key::ArrowDown), i.consume_key(none, Key::ArrowUp), i.consume_key(none, Key::Enter) || i.consume_key(none, Key::Tab))
    });
    ((index + down as usize + if up { count - 1 } else { 0 }) % count, pick)
}

/// La "@" appena scritta prima del cursore: dove comincia e che cosa la segue.
fn mention_at(text: &str, cursor: usize) -> Option<(usize, String)> {
    let before: Vec<char> = text.chars().take(cursor).collect();
    let start = before.iter().rposition(|c| *c == '@')?;
    let word: String = before[start + 1..].iter().collect();
    let free = start == 0 || !before[start - 1].is_alphanumeric();
    (free && !word.contains(char::is_whitespace)).then_some((start, word))
}

/// Se nel testo c'è "@all" come parola a sé.
fn calls_everyone(text: &str) -> bool {
    text.match_indices("@all").any(|(at, found)| {
        let word = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
        !word(text[..at].chars().next_back()) && !word(text[at + found.len()..].chars().next())
    })
}

/// Al posto dei nomi taggati WhatsApp vuole gli indirizzi. Prima i nomi lunghi, che possono contenere i corti.
pub fn address(mut text: String, tagged: &[(String, String)]) -> (String, Vec<String>) {
    let mut tagged: Vec<_> = tagged.iter().collect();
    tagged.sort_by_key(|(name, _)| std::cmp::Reverse(name.len()));
    let mut out = Vec::new();
    for (name, id) in tagged {
        let shown = format!("@{name}");
        if id == EVERYONE {
            // Solo come parola intera: "@allegra" non deve chiamare tutto il gruppo.
            if calls_everyone(&text) {
                out.push(id.clone());
            }
            continue;
        }
        if text.contains(&shown) && !out.contains(id) {
            text = text.replace(&shown, &format!("@{}", id.split('@').next().unwrap_or_default()));
            out.push(id.clone());
        }
    }
    (text, out)
}

/// WhatsApp accetta modifiche ai propri testi entro 15 minuti.
pub fn editable(msg: &Msg) -> bool {
    msg.from_me
        && msg.kind == Kind::Text
        && !msg.deleted
        && msg.status >= delivery::SENT
        && jiff::Timestamp::now().as_second() - msg.ts < 15 * 60
}

pub fn round_button(ui: &mut Ui, glyph: &str, name: &str, fill: Color32, ink: Color32) -> Response {
    let (rect, response) = ui.allocate_exact_size(vec2(38.0, 38.0), Sense::click());
    let over = response.hovered() || response.has_focus();
    let fill = if over { fill.lerp_to_gamma(Theme::of(ui).ink, 0.15) } else { fill };
    ui.painter().circle_filled(rect.center(), 19.0, fill);
    ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, glyph, FontId::proportional(19.0), ink);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, name));
    response.on_hover_text(name)
}

fn plain(ui: &mut Ui, text: &str) -> bool {
    ui.button(text).clicked()
}

/// Telegram a volte dice solo quante persone hanno reagito: i nomi si chiedono quando si guarda.
fn ask_reactors(ui: &Ui, chat: &ChatRow, msg: &Msg, wishes: &mut Vec<Wish>) {
    if chat.network != Network::Telegram || chat.is_channel() || msg.reactions.iter().all(|r| r.unnamed() == 0) {
        return;
    }
    let (key, now) = (Id::unique(("chi ha reagito", &msg.id)), ui.input(|i| i.time));
    if ui.data(|d| d.get_temp::<f64>(key)).is_none_or(|last| now - last > 30.0) {
        ui.data_mut(|d| d.insert_temp(key, now));
        wishes.push(Wish::Act(Action::Reactors { chat: chat.id.clone(), id: msg.id.clone() }));
    }
}

fn read_at(ts: i64) -> String {
    tf!("Letto {} alle {}", "Read {} at {}", super::day_inside(ts), local(ts, "%H:%M"))
}

/// In cima al menu di un mio messaggio: se e quando è stato letto.
fn read_note(ui: &mut Ui, chat: &ChatRow, msg: &Msg, wishes: &mut Vec<Wish>) {
    if !msg.from_me || msg.status <= delivery::PENDING || msg.deleted || chat.is_channel() {
        return;
    }
    let note = |ui: &mut Ui, text: String| {
        ui.add_space(2.0);
        ui.add(egui::Label::new(RichText::new(text).size(12.5).color(Theme::of(ui).soft)).selectable(false));
        ui.separator();
    };
    match msg.read.as_slice() {
        [] if msg.status >= delivery::READ => {
            // L'ora Telegram la dice solo se la si chiede.
            if chat.network == Network::Telegram && !chat.is_group() {
                let (key, now) = (Id::unique(("quando letto", &msg.id)), ui.input(|i| i.time));
                if ui.data(|d| d.get_temp::<f64>(key)).is_none_or(|last| now - last > 30.0) {
                    ui.data_mut(|d| d.insert_temp(key, now));
                    wishes.push(Wish::Act(Action::ReadTime { chat: chat.id.clone(), id: Some(msg.id.clone()) }));
                }
            }
            note(ui, t!("Letto", "Read").into());
        }
        [] if msg.status == delivery::DELIVERED => note(ui, t!("Consegnato", "Delivered").into()),
        [] => {}
        [(_, ts)] if !chat.is_group() => note(ui, read_at(*ts)),
        readers => {
            let title = if let [_] = readers { t!("Letto da 1 persona", "Read by 1 person").into() } else { tf!("Letto da {} persone", "Read by {} people", readers.len()) };
            ui.menu_button(title, |ui| {
                ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                    for (name, ts) in readers.iter().rev() {
                        ui.horizontal(|ui| {
                            ui.label(name);
                            ui.label(RichText::new(format!("{}, {}", day(*ts), local(*ts, "%H:%M"))).size(12.5).color(Theme::of(ui).soft));
                        });
                    }
                });
            });
            ui.separator();
        }
    }
}

fn who_reacted(reaction: &Reaction) -> String {
    people(reaction.mine, &reaction.who, reaction.count)
}

/// "Tu, Anna Rossi, Luca Neri e altri 3".
fn people(mine: bool, who: &[String], count: usize) -> String {
    const SHOWN: usize = 12;
    let me = mine.then_some(t!("Tu", "You"));
    let names: Vec<&str> = me.into_iter().chain(who.iter().map(String::as_str)).take(SHOWN).collect();
    let (named, others) = (names.join(", "), count.saturating_sub(names.len()));
    match (names.len(), others) {
        (_, 0) => named,
        (0, 1) => t!("Una persona", "1 person").into(),
        (0, n) => tf!("{n} persone", "{n} people"),
        (_, 1) => tf!("{named} e un'altra persona", "{named} and 1 other"),
        (_, n) => tf!("{named} e altri {n}", "{named} and {n} others"),
    }
}

fn message_menu(ui: &mut Ui, chat: &ChatRow, msg: &Msg, wishes: &mut Vec<Wish>) {
    ui.set_min_width(190.0);
    ask_reactors(ui, chat, msg, wishes);
    read_note(ui, chat, msg, wishes);
    let id = || msg.id.clone();
    let to = || chat.id.clone();
    let mut item = |ui: &mut Ui, text: &str, wish: Wish| {
        if ui.button(text).clicked() {
            wishes.push(wish);
            ui.close();
        }
    };
    // Non è ancora partito: per gli altri non esiste, quindi non c'è altro da farci.
    if msg.from_me && msg.status <= delivery::PENDING {
        if msg.status == delivery::FAILED {
            item(ui, t!("Riprova", "Try again"), Wish::Act(Action::Retry { chat: to(), id: id() }));
        }
        if !msg.text.is_empty() {
            item(ui, t!("Copia", "Copy"), Wish::Copy(msg.text.clone()));
        }
        item(ui, t!("Elimina senza inviarlo", "Delete without sending"), Wish::Act(Action::DeleteForMe { chat: to(), id: id() }));
        return;
    }
    item(ui, t!("Rispondi", "Reply"), Wish::Reply(msg.clone()));
    if !msg.text.is_empty() && msg.once == 0 {
        if ui.ctx().plugin::<LabelSelectionState>().lock().has_selection() && ui.button(t!("Copia la selezione", "Copy selection")).clicked() {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::RequestCopy);
            ui.close();
        }
        item(ui, t!("Copia", "Copy"), Wish::Copy(msg.text.clone()));
    }
    let whatsapp = chat.network == Network::WhatsApp;
    if msg.once == 0 {
        item(ui, t!("Inoltra", "Forward"), Wish::Forward(id()));
    }
    if msg.once == 0 && whatsapp {
        item(ui, if msg.starred { t!("Togli dagli importanti", "Unstar") } else { t!("Segna come importante", "Star") }, Wish::Act(Action::Star { chat: to(), id: id(), on: !msg.starred }));
    }
    let tacitus = chat.network == Network::Tacitus;
    if tacitus {
        item(ui, if msg.pinned { t!("Togli dai fissati", "Unpin") } else { t!("Fissa nella chat", "Pin in chat") }, Wish::Act(Action::PinMessage { chat: to(), id: id(), on: !msg.pinned }));
    } else {
        item(ui, if whatsapp { t!("Fissa nella chat per 7 giorni", "Pin in chat for 7 days") } else { t!("Fissa nella chat", "Pin in chat") }, Wish::Act(Action::PinMessage { chat: to(), id: id(), on: true }));
    }
    if msg.kind.has_file() && msg.once == 0 {
        item(ui, t!("Salva in Download", "Save to Downloads"), Wish::Save(msg.clone()));
        if msg.kind == Kind::Image && !msg.file.is_empty() {
            item(ui, t!("Copia l'immagine", "Copy image"), Wish::CopyImage(msg.file.clone()));
        }
        if msg.file.is_empty() {
            item(ui, t!("Scarica", "Download"), Wish::Act(Action::Download { chat: to(), id: id(), auto: false }));
        } else {
            item(ui, t!("Apri il file", "Open the file"), Wish::OpenFile(msg.file.clone()));
        }
    }
    if editable(msg) {
        item(ui, t!("Modifica", "Edit"), Wish::Edit(msg.clone()));
    }
    if !msg.reactions.is_empty() {
        ui.menu_button(t!("Chi ha reagito", "Who reacted"), |ui| {
            ui.set_max_width(280.0);
            egui::ScrollArea::vertical().max_height(300.0).show(ui, |ui| {
                for reaction in &msg.reactions {
                    ui.horizontal_top(|ui| {
                        ui.label(RichText::new(&reaction.emoji).size(16.0));
                        ui.add(egui::Label::new(who_reacted(reaction)).wrap());
                    });
                }
            });
        });
    }
    if msg.poll.iter().any(|o| o.votes > 0) {
        ui.menu_button(t!("Chi ha votato", "Who voted"), |ui| {
            ui.set_max_width(280.0);
            egui::ScrollArea::vertical().max_height(300.0).show(ui, |ui| {
                for option in msg.poll.iter().filter(|o| o.votes > 0) {
                    ui.add(egui::Label::new(bold(&option.name, 13.0)).wrap());
                    for name in option.mine.then_some(t!("Tu", "You")).into_iter().chain(option.who.iter().map(String::as_str)) {
                        ui.label(name);
                    }
                    ui.add_space(4.0);
                }
            });
        });
    }
    ui.separator();
    item(ui, t!("Elimina per me", "Delete for me"), Wish::Act(Action::DeleteForMe { chat: to(), id: id() }));
    if msg.from_me && msg.status >= delivery::SENT && !tacitus {
        // Il sottomenu fa da conferma: per tutti non si torna indietro.
        ui.menu_button(t!("Elimina per tutti", "Delete for everyone"), |ui| {
            if ui.button(RichText::new(t!("Sì, elimina per tutti", "Yes, delete for everyone")).color(Theme::of(ui).danger)).clicked() {
                wishes.push(Wish::ConfirmRevoke(id()));
                ui.close();
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn i_nomi_taggati_diventano_indirizzi() {
        assert_eq!(mention_at("ciao @an", 8), Some((5, "an".into())));
        assert_eq!(mention_at("mail a@b", 8), None);
        assert_eq!(mention_at("@anna ciao", 10), None);
        let tagged = [("Anna".to_string(), "1@lid".to_string()), ("Anna Rossi".into(), "2@lid".into()), ("Tolto".into(), "3@lid".into())];
        let (text, ids) = address("@Anna Rossi e @Anna".into(), &tagged);
        assert_eq!((text.as_str(), ids), ("@2 e @1", vec!["2@lid".to_string(), "1@lid".into()]));
        let all = [(EVERYONE.to_string(), EVERYONE.to_string())];
        assert_eq!(address("Ciao @all, a dopo".into(), &all), ("Ciao @all, a dopo".into(), vec![EVERYONE.to_string()]));
        for quiet in ["@allegra ci sei?", "posta@all.it", "ciao a tutti"] {
            assert!(address(quiet.into(), &all).1.is_empty(), "{quiet}");
        }
    }
}
