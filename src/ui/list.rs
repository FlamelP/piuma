//! Barra delle sezioni e degli account, ed elenco delle chat.

use eframe::egui::{self, Align, Align2, Color32, FontId, Frame, Id, Layout, Rect, Response, ScrollArea, Sense, TextEdit, Ui, pos2, vec2};
use egui_phosphor::regular as icon;

use super::theme::{self, Theme, badge, bold, bold_font, count, icon_button, line};
use super::{App, Panel, View, short_time};
use crate::actions::{self, Action};
use crate::hub::Status;
use crate::store::{ChatRow, Network, Section};
use crate::update::State;

pub(super) const ROW: f32 = 60.0;
const PINNED: f32 = 104.0;

pub fn search_id() -> Id {
    Id::unique("cerca-chat")
}

impl App {
    /// Colonna di icone: sezioni in alto, poi gli account, in fondo i comandi.
    pub(super) fn rail(&mut self, ui: &mut Ui) {
        let t = Theme::of(ui);
        let mut dirty = false;
        let listing = !matches!(self.view, View::Statuses(_));
        ui.spacing_mut().item_spacing.y = 6.0;
        ui.with_layout(Layout::top_down(Align::Center), |ui| {
            ui.add_space(8.0);
            let unread: i64 = self.unread.values().sum();
            let sections = [
                (Section::Chats, icon::TRAY, t!("Tutte le chat", "All chats")),
                (Section::Archived, icon::ARCHIVE, t!("Archivio", "Archive")),
                (Section::Channels, icon::BROADCAST, t!("Canali", "Channels")),
            ];
            for (section, glyph, name) in sections {
                let on = self.view == View::Chat && self.section == section && (section != Section::Chats || self.filter.is_none());
                let (rect, response) = slot(ui, name, on);
                ui.painter().text(rect.center(), Align2::CENTER_CENTER, glyph, FontId::proportional(21.0), if on { t.ink } else { t.soft });
                if section == Section::Chats && unread > 0 {
                    theme::corner_badge(ui.painter(), &t, pos2(rect.right() + 6.0, rect.top() - 3.0), unread);
                }
                if response.clicked() {
                    self.section = section;
                    if section == Section::Chats {
                        self.filter = None;
                    }
                    self.leave_statuses();
                    dirty = true;
                    if section == Section::Channels {
                        for account in self.accounts.clone().iter().filter(|a| a.network == Network::WhatsApp) {
                            self.act(&account.id, Action::Channels);
                        }
                    }
                }
            }
            if let Some(account) = self.writing_account() {
                let (rect, response) = slot(ui, t!("Stati", "Status"), !listing);
                let color = if listing { t.soft } else { t.ink };
                ui.painter().text(rect.center(), Align2::CENTER_CENTER, icon::CIRCLE_DASHED, FontId::proportional(21.0), color);
                if response.clicked() {
                    self.view = View::Statuses(account.id);
                    self.panel = None;
                }
            }
            ui.add_space(8.0);
            for account in self.accounts.clone() {
                dirty |= self.account_slot(ui, &account);
            }
            let (rect, response) = slot(ui, t!("Aggiungi un account", "Add an account"), false);
            ui.painter().text(rect.center(), Align2::CENTER_CENTER, icon::PLUS, FontId::proportional(20.0), t.soft);
            egui::Popup::menu(&response).show(|ui| {
                if ui.button("WhatsApp").clicked() {
                    self.add(Network::WhatsApp);
                    ui.close();
                }
                if ui.button("Telegram").clicked() {
                    if self.hub.store.setting("tg_api_id").is_some() || self.demo {
                        self.add(Network::Telegram);
                    } else {
                        self.view = View::TelegramKeys;
                    }
                    ui.close();
                }
                if ui.button("Tacitus").clicked() {
                    self.add(Network::Tacitus);
                    self.answer = crate::tacitus::SERVER.into();
                    ui.close();
                }
            });
        });
        let bottom = Rect::from_center_size(pos2(ui.max_rect().center().x, ui.max_rect().bottom() - 28.0), vec2(40.0, 40.0));
        let mut corner = ui.new_child(egui::UiBuilder::new().max_rect(bottom));
        let on = matches!(self.view, View::General | View::Account(_) | View::TelegramKeys);
        let (rect, response) = slot(&mut corner, t!("Impostazioni", "Settings"), on);
        ui.painter().text(rect.center(), Align2::CENTER_CENTER, icon::GEAR_SIX, FontId::proportional(21.0), if on { t.ink } else { t.soft });
        if response.clicked() {
            self.settings_topic(super::settings::Topic::General);
        }
        if dirty {
            self.reload();
        }
    }

    fn leave_statuses(&mut self) {
        if matches!(self.view, View::Statuses(_)) {
            self.view = View::Chat;
        }
    }

    fn account_slot(&mut self, ui: &mut Ui, account: &crate::store::Account) -> bool {
        let t = Theme::of(ui);
        let on = self.filter.as_deref() == Some(&account.id);
        let status = self.hub.status(&account.id);
        let note = match &status {
            Some(Status::Online) => None,
            Some(Status::Qr(_) | Status::NeedPhone | Status::NeedCode | Status::NeedPassword(_) | Status::NeedServer | Status::NeedName | Status::NeedId | Status::Pairing(_)) => Some(t!("da collegare", "to connect")),
            Some(Status::Syncing(_)) => Some(t!("scarico le chat", "downloading chats")),
            Some(Status::LoggedOut) => Some(t!("scollegato", "disconnected")),
            Some(Status::Error(_)) => Some(t!("non si collega", "can't connect")),
            _ => Some(t!("mi collego", "connecting")),
        };
        let name = note.map_or(account.label.clone(), |note| format!("{}: {note}", account.label));
        let (rect, response) = slot(ui, &name, on);
        let tile = rect.shrink(6.0);
        theme::tile(ui.painter(), tile, self.cover(&account.id), account.network);
        if note.is_some() {
            // Contorno e simbolo: lo stato non dipende dal solo colore.
            let center = tile.right_bottom() - vec2(1.0, 1.0);
            ui.painter().circle_filled(center, 8.0, t.side);
            ui.painter().text(center, Align2::CENTER_CENTER, icon::WARNING_CIRCLE, FontId::proportional(14.0), t.ink);
        } else if let Some(unread) = self.unread.get(&account.id).filter(|n| **n > 0) {
            theme::corner_badge(ui.painter(), &t, pos2(rect.right() + 6.0, rect.top() - 1.0), *unread);
        }
        if !response.clicked() {
            return false;
        }
        let blocked = matches!(
            status,
            Some(Status::Qr(_) | Status::NeedPhone | Status::NeedCode | Status::NeedPassword(_) | Status::NeedServer | Status::NeedName | Status::NeedId | Status::Pairing(_) | Status::LoggedOut | Status::Error(_))
        );
        if blocked {
            self.settings_tab(View::Account(account.id.clone()));
            return false;
        }
        self.filter = if on { None } else { Some(account.id.clone()) };
        if account.network == Network::WhatsApp
            && let View::Statuses(current) = &mut self.view
        {
            *current = account.id.clone();
        } else if matches!(self.view, View::General | View::Account(_) | View::TelegramKeys) {
            self.view = View::Chat;
        }
        true
    }

    pub(super) fn sidebar(&mut self, ui: &mut Ui) {
        let mut dirty = false;
        Frame::new().inner_margin(egui::Margin { left: 12, right: 8, top: 10, bottom: 6 }).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                ui.set_height(32.0);
                if self.searching {
                    let field = TextEdit::singleline(&mut self.search)
                        .id(search_id())
                        .hint_text(t!("Cerca una chat", "Search for a chat"))
                        .margin(egui::Margin::symmetric(10, 7))
                        .desired_width(ui.available_width() - 36.0);
                    dirty |= ui.add(field).changed();
                    if icon_button(ui, icon::X, t!("Chiudi la ricerca", "Close search")).clicked() {
                        self.searching = false;
                        self.search.clear();
                        self.close_wide();
                        dirty = true;
                    }
                    return;
                }
                let mut title = match (&self.filter, self.section) {
                    (Some(id), _) => self.label(id).to_string(),
                    (_, Section::Archived) => t!("Archivio", "Archive").into(),
                    (_, Section::Channels) => t!("Canali", "Channels").into(),
                    _ => t!("Tutte le chat", "All chats").into(),
                };
                if self.only_unread {
                    let everything = self.filter.is_none() && self.section == Section::Chats;
                    title = if everything { t!("Da leggere", "Unread").into() } else { tf!("{title}, da leggere", "{title}, unread") };
                }
                let width = ui.available_width() - 108.0;
                ui.allocate_ui_with_layout(vec2(width, 32.0), Layout::left_to_right(Align::Center), |ui| {
                    ui.set_width(width);
                    ui.add_space(4.0);
                    ui.add(egui::Label::new(bold(title, 15.0)).truncate());
                });
                let name = if self.only_unread { t!("Mostra tutte le chat", "Show all chats") } else { t!("Mostra solo quelle da leggere", "Show unread only") };
                if theme::toggle_button(ui, icon::FUNNEL_SIMPLE, name, self.only_unread).clicked() {
                    self.only_unread = !self.only_unread;
                    dirty = true;
                }
                if icon_button(ui, icon::MAGNIFYING_GLASS, t!("Cerca (Cmd F)", "Search (Cmd F)")).clicked() {
                    self.searching = true;
                    ui.memory_mut(|m| m.request_focus(search_id()));
                }
                if icon_button(ui, icon::NOTE_PENCIL, t!("Nuova chat (Cmd N)", "New chat (Cmd N)")).clicked() {
                    self.show_panel(Panel::NewChat);
                }
            });
        });
        if dirty {
            self.reload();
        }

        if self.chats.is_empty() {
            let mut everything = false;
            Frame::new().inner_margin(16).show(ui, |ui| {
                if self.only_unread && self.search.is_empty() && !self.accounts.is_empty() {
                    ui.weak(t!("Hai letto tutto.", "You're all caught up."));
                    ui.add_space(6.0);
                    everything = ui.button(t!("Mostra tutte le chat", "Show all chats")).clicked();
                    return;
                }
                ui.weak(match (self.search.is_empty(), self.section) {
                    (false, _) => t!("Nessuna chat con questo nome. Per scrivere a un numero nuovo usa la matita.", "No chat with this name. To write to a new number, use the pencil."),
                    _ if self.accounts.is_empty() => t!("Aggiungi un account con il più, nella barra a sinistra.", "Add an account with the plus in the left bar."),
                    (_, Section::Archived) => t!("Qui trovi le chat archiviate. Per archiviarne una, fai clic destro sulla chat.", "Archived chats go here. To archive one, right-click the chat."),
                    (_, Section::Channels) => t!("Non segui nessun canale.", "You don't follow any channels."),
                    _ => t!("Le chat compaiono appena arrivano dal telefono.", "Chats appear as soon as they arrive from your phone."),
                });
            });
            if everything {
                self.only_unread = false;
                self.reload();
            }
            self.only_everywhere(ui);
            return;
        }

        let state = self.hub.update.state();
        let shown = match &state {
            State::Ready(release) => self.update_hidden.as_ref() != Some(&release.version),
            State::Downloading(..) | State::Installing(_) | State::Failed(_) => true,
            _ => false,
        };
        if shown && !self.at_updates() {
            Frame::new().fill(Theme::of(ui).wash(false)).corner_radius(10).inner_margin(egui::Margin::same(12)).outer_margin(egui::Margin::symmetric(8, 6)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                // Sul riquadro i pulsanti normali si confonderebbero con lo sfondo.
                ui.visuals_mut().widgets.inactive.weak_bg_fill = Theme::of(ui).wash(true);
                self.update_step(ui, &state);
            });
        }
        // Senza permesso gli avvisi non arrivano, e nessun altro lo direbbe.
        if !self.demo && crate::notify::denied() && self.setting("notifications", true) {
            Frame::new().fill(Theme::of(ui).wash(false)).corner_radius(10).inner_margin(egui::Margin::same(12)).outer_margin(egui::Margin::symmetric(8, 6)).show(ui, |ui| {
                ui.label(t!("Il Mac blocca gli avvisi dei messaggi nuovi.", "The Mac is blocking alerts for new messages."));
                ui.horizontal(|ui| {
                    if ui.button(t!("Consenti", "Allow")).clicked() {
                        crate::notify::open_settings();
                    }
                    if ui.button(t!("Non mi servono", "I don't need them")).clicked() {
                        let _ = self.hub.store.set_setting("notifications", "0");
                    }
                });
            });
        }
        let mut open = None;
        let mut action = None;
        let mut arranged: Option<Vec<usize>> = None;
        ui.spacing_mut().item_spacing.y = 0.0;
        let chats = std::mem::take(&mut self.chats);
        // L'archivio mette già in testa le chat fissate: qui diventano la griglia in alto.
        let grid = if self.search.is_empty() { chats.iter().take_while(|c| c.pinned).count() } else { 0 };
        let (pinned, rest) = chats.split_at(grid);
        // Con l'elenco filtrato non si riordina: le fissate nascoste perderebbero il posto.
        let movable = !self.only_unread;
        ScrollArea::vertical().auto_shrink(false).show_viewport(ui, |ui, viewport| {
            let width = ui.available_width();
            let origin = ui.max_rect().min;
            let grid_height = pinned.len().div_ceil(3) as f32 * PINNED + if pinned.is_empty() { 0.0 } else { 8.0 };
            let total = grid_height + rest.len() as f32 * ROW;
            ui.allocate_space(vec2(width, total));
            let mut show = |app: &mut Self, ui: &mut Ui, chat: &ChatRow, rect: Rect, small: bool, step: &mut i32| {
                let id = Id::unique(("riga", &chat.account, &chat.id));
                let response = ui.interact(rect, id, if small && movable { Sense::click_and_drag() } else { Sense::click() });
                app.paint_chat(ui, chat, rect, &response, small);
                if response.clicked() {
                    open = Some(chat.clone());
                }
                response.context_menu(|ui| {
                    // Le stesse mosse del trascinamento, per chi usa la tastiera.
                    if small && movable {
                        for (text, by) in [(t!("Sposta prima", "Move left"), -1), (t!("Sposta dopo", "Move right"), 1)] {
                            if ui.button(text).clicked() {
                                *step = by;
                                ui.close();
                            }
                        }
                        ui.separator();
                    }
                    if let Some(chosen) = chat_menu(ui, chat) {
                        action = Some((chat.account.clone(), chosen));
                        ui.close();
                    }
                });
                response
            };
            let cell = (width - 16.0) / 3.0;
            let place = |slot: usize| {
                let at = origin + vec2(8.0 + (slot % 3) as f32 * cell, (slot / 3) as f32 * PINNED);
                Rect::from_min_size(at, vec2(cell, PINNED))
            };
            // Trascinandone una, le altre le fanno posto.
            let pointer = ui.input(|i| i.pointer.interact_pos());
            let held = self.held.as_ref().and_then(|(account, id)| pinned.iter().position(|c| &c.account == account && &c.id == id)).zip(pointer);
            let mut order: Vec<usize> = (0..pinned.len()).collect();
            if let Some((from, at)) = held {
                let column = ((at.x - origin.x - 8.0) / cell).clamp(0.0, 2.0) as usize;
                let row = ((at.y - origin.y) / PINNED).max(0.0) as usize;
                let moved = order.remove(from);
                order.insert((row * 3 + column).min(order.len()), moved);
            }
            let mut slots: Vec<usize> = (0..order.len()).collect();
            // Quella in mano si disegna per ultima, sopra le altre.
            slots.sort_by_key(|slot| held.is_some_and(|(from, _)| order[*slot] == from));
            for slot in slots {
                let chat = &pinned[order[slot]];
                let mine = held.filter(|(from, _)| *from == order[slot]);
                let rect = mine.map_or(place(slot), |(_, at)| Rect::from_center_size(at, vec2(cell, PINNED)));
                let mut step = 0;
                let response = show(self, ui, chat, rect, true, &mut step);
                if response.drag_started() {
                    self.held = Some((chat.account.clone(), chat.id.clone()));
                }
                if response.drag_stopped() {
                    arranged = Some(order.clone());
                }
                let to = slot as i32 + step;
                if step != 0 && (0..order.len() as i32).contains(&to) {
                    let mut order = order.clone();
                    order.swap(slot, to as usize);
                    arranged = Some(order);
                }
            }
            // Si disegnano solo le righe visibili.
            let first = ((viewport.top() - grid_height) / ROW).floor().max(0.0) as usize;
            let last = (((viewport.bottom() - grid_height) / ROW).ceil().max(0.0) as usize).min(rest.len());
            for index in first.min(last)..last {
                let at = origin + vec2(8.0, grid_height + index as f32 * ROW);
                show(self, ui, &rest[index], Rect::from_min_size(at, vec2(width - 16.0, ROW)), false, &mut 0);
            }
            if let Some(chat) = self.all_telegram(ui) {
                open = Some(chat);
            }
        });
        if let Some(order) = arranged {
            self.held = None;
            let keys: Vec<_> = order.iter().map(|i| (chats[*i].account.clone(), chats[*i].id.clone())).collect();
            if let Err(e) = self.hub.store.order_pins(&keys) {
                self.fail(tf!("Ordine non salvato: {e}", "Order not saved: {e}"));
            }
            self.reload();
        } else {
            self.chats = chats;
        }
        if let Some((account, action)) = action {
            self.act(&account, action);
        }
        if let Some(chat) = open {
            self.open_chat(chat);
        }
    }

    fn paint_chat(&mut self, ui: &mut Ui, chat: &ChatRow, rect: Rect, response: &Response, small: bool) {
        let t = Theme::of(ui);
        let cover = self.cover(&chat.account);
        let open = self.view == View::Chat && self.open.as_ref().is_some_and(|o| o.id == chat.id && o.account == chat.account);
        let lit = open || response.hovered() || response.has_focus();
        let back = if lit { t.wash(open) } else { t.side };
        if lit {
            ui.painter().rect_filled(rect.shrink(1.0), 10.0, back);
        }
        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &chat.title));
        let unread = chat.unread != 0;
        let quiet = chat.muted();
        let (fill, on_fill) = if quiet { (t.side.lerp_to_gamma(t.ink, 0.28), t.ink) } else { (cover, Color32::WHITE) };

        if small {
            let circle = Rect::from_center_size(pos2(rect.center().x, rect.top() + 40.0), vec2(58.0, 58.0));
            self.portrait(ui, circle, &chat.account, &chat.id, &chat.title);
            self.network_mark(ui, circle, chat, back);
            self.online_dot(ui, circle, &chat.account, &chat.id, back);
            if unread {
                let at = pos2(circle.right() + 5.0, circle.top() + 7.0);
                ui.painter().rect_filled(badge(ui.painter(), at, &count(chat.unread), fill, on_fill).expand(2.0), 11.0, back);
                badge(ui.painter(), at, &count(chat.unread), fill, on_fill);
            }
            if chat.pinned {
                // In alto a sinistra: a destra stanno i messaggi da leggere e l'account.
                let at = circle.left_top() + vec2(7.0, 7.0);
                ui.painter().circle_filled(at, 11.0, back);
                ui.painter().circle_filled(at, 9.0, t.side.lerp_to_gamma(t.ink, 0.2));
                ui.painter().text(at, Align2::CENTER_CENTER, icon::PUSH_PIN, FontId::proportional(12.0), t.ink);
            }
            let sign = if quiet { 15.0 } else { 0.0 };
            let font = if unread { bold_font(12.0) } else { FontId::proportional(12.0) };
            let mut job = egui::text::LayoutJob::simple_singleline(chat.title.clone(), font, if open || unread { t.ink } else { t.soft });
            job.wrap = egui::text::TextWrapping::truncate_at_width(rect.width() - 10.0 - sign);
            let galley = ui.painter().layout_job(job);
            let left = rect.center().x - (galley.size().x + sign) / 2.0;
            let middle = circle.bottom() + 7.0 + galley.size().y / 2.0;
            if quiet {
                ui.painter().text(pos2(left, middle), Align2::LEFT_CENTER, icon::BELL_SLASH, FontId::proportional(12.0), t.soft);
            }
            ui.painter().galley(pos2(left + sign, circle.bottom() + 7.0), galley, t.ink);
            return;
        }

        let circle = Rect::from_min_size(rect.min + vec2(6.0, 8.0), vec2(44.0, 44.0));
        self.portrait(ui, circle, &chat.account, &chat.id, &chat.title);
        self.network_mark(ui, circle, chat, back);
        self.online_dot(ui, circle, &chat.account, &chat.id, back);
        let left = circle.right() + 11.0;
        let mut right = rect.right() - 8.0;
        let top = rect.top() + 11.0;
        let soft = if open { t.ink } else { t.soft };
        let time = ui.painter().text(pos2(right, top + 1.0), Align2::RIGHT_TOP, short_time(chat.ts), FontId::proportional(12.0), soft);
        let mut title_end = time.left() - 6.0;
        if quiet {
            let mark = ui.painter().text(pos2(title_end, top + 8.0), Align2::RIGHT_CENTER, icon::BELL_SLASH, FontId::proportional(13.0), soft);
            title_end = mark.left() - 4.0;
        }
        if !chat.parent.is_empty() {
            let glyph = if chat.role == crate::store::role::ANNOUNCEMENTS { icon::MEGAPHONE } else { icon::USERS_THREE };
            let mark = ui.painter().text(pos2(title_end, top + 8.0), Align2::RIGHT_CENTER, glyph, FontId::proportional(14.0), soft);
            title_end = mark.left() - 4.0;
        }
        line(ui, &chat.title, pos2(left, top), title_end, bold_font(14.0), t.ink);
        if unread {
            right = badge(ui.painter(), pos2(right, top + 29.0), &count(chat.unread), fill, on_fill).left() - 6.0;
        }
        let live = self.hub.live(&chat.account, &chat.id);
        let at = pos2(left, top + 20.0);
        let font = FontId::proportional(13.0);
        if let Some(typing) = super::chat::typing(&live, chat.is_group()) {
            line(ui, &typing, at, right, font, t.cover_text(cover));
        } else if !chat.draft.is_empty() && !open {
            let label = line(ui, t!("Bozza: ", "Draft: "), at, right, font.clone(), t.danger);
            line(ui, &chat.draft, pos2(label.right(), at.y), right, font, soft);
        } else {
            line(ui, &super::text::plain(&chat.preview).replace('\n', " "), at, right, font, soft);
        }
    }

    /// Tesserina dell'account sull'angolo della foto: dice da dove arriva la chat.
    fn network_mark(&self, ui: &Ui, circle: Rect, chat: &ChatRow, back: Color32) {
        if self.filter.is_some() {
            return;
        }
        let mark = Rect::from_center_size(circle.right_bottom() - vec2(6.0, 6.0), vec2(18.0, 18.0));
        ui.painter().rect_filled(mark.expand(2.0), 7.0, back);
        theme::tile(ui.painter(), mark, self.cover(&chat.account), chat.network);
    }

    /// Chi è in linea ha un pallino verde. In basso a sinistra, perché gli altri angoli sono già presi.
    pub(super) fn online_dot(&self, ui: &Ui, circle: Rect, account: &str, person: &str, back: Color32) {
        if self.hub.is_online(account, person) {
            dot(ui, circle, back);
        }
    }

    /// Foto del profilo se già scaricata, altrimenti le iniziali. L'account lo dice la tesserina.
    pub(super) fn portrait(&mut self, ui: &Ui, rect: Rect, account: &str, chat: &str, title: &str) {
        self.photo_or(ui, rect, account, chat, title, Theme::face(title));
    }

    /// Come `portrait`, ma con il colore della persona: distingue chi scrive in un gruppo.
    pub(super) fn face(&mut self, ui: &Ui, rect: Rect, account: &str, person: &str, name: &str) {
        self.photo_or(ui, rect, account, person, name, Theme::face(if name.is_empty() { person } else { name }));
    }

    /// Un clic sulla foto la apre grande. Dove ci sono solo le iniziali non succede niente.
    pub(super) fn enlargeable(&mut self, ui: &Ui, rect: Rect, id: Id, account: &str, person: &str, name: &str) {
        let Some(small) = actions::picture_path(&self.hub, account, person).ok().filter(|path| path.exists()) else { return };
        let response = ui.interact(rect, id, Sense::click());
        if response.hovered() || response.has_focus() {
            ui.painter().circle_stroke(rect.center(), rect.height() / 2.0 + 2.0, egui::Stroke::new(2.0, Theme::of(ui).soft));
        }
        let label = t!("Ingrandisci la foto del profilo", "Enlarge the profile photo");
        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label));
        if response.on_hover_cursor(egui::CursorIcon::ZoomIn).on_hover_text(label).clicked() {
            self.photo = Some(small.to_string_lossy().into_owned());
            self.likeness = Some((account.into(), person.into(), name.into()));
            self.act(account, Action::Picture { chat: person.into(), large: true });
        }
    }

    fn photo_or(&mut self, ui: &Ui, rect: Rect, account: &str, id: &str, name: &str, color: Color32) {
        let stored = actions::picture_path(&self.hub, account, id).ok().filter(|path| path.exists());
        // Le foto si chiedono una volta, e solo per chi compare davvero a schermo.
        let has_photo = id.ends_with("@s.whatsapp.net") || id.ends_with("@g.us") || id.parse::<i64>().is_ok();
        let online = matches!(self.hub.status(account), Some(Status::Online));
        if stored.is_none() && has_photo && online && self.requested.insert(format!("foto {account} {id}")) {
            self.act(account, Action::Picture { chat: id.into(), large: false });
        }
        if let Some(path) = stored
            && let Ok(Some(texture)) = self.pictures.get(ui.ctx(), &path.to_string_lossy(), 128)
        {
            egui::Image::new(&texture).corner_radius((rect.height() / 2.0) as u8).paint_at(ui, rect);
            return;
        }
        if id == crate::tacitus::NOTES {
            ui.painter().circle_filled(rect.center(), rect.height() / 2.0, color);
            ui.painter().text(rect.center(), Align2::CENTER_CENTER, icon::BOOKMARK_SIMPLE, FontId::proportional(rect.height() * 0.5), Color32::WHITE);
            return;
        }
        theme::initials(ui.painter(), rect, color, name);
    }
}

/// Posto nella barra: 40 punti, con il nome al passaggio.
pub(super) fn dot(ui: &Ui, circle: Rect, back: Color32) {
    let radius = circle.height() / 2.0;
    let at = circle.center() + vec2(-radius, radius) * std::f32::consts::FRAC_1_SQRT_2;
    let size = (radius * 0.26).clamp(4.0, 7.0);
    ui.painter().circle_filled(at, size + 2.0, back);
    ui.painter().circle_filled(at, size, Theme::of(ui).online());
}

fn slot(ui: &mut Ui, name: &str, on: bool) -> (Rect, Response) {
    let (rect, response) = ui.allocate_exact_size(vec2(40.0, 40.0), Sense::click());
    if on || response.hovered() || response.has_focus() {
        ui.painter().rect_filled(rect, 12.0, Theme::of(ui).wash(on));
    }
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::Tab, true, on, name));
    (rect, response.on_hover_text(name))
}

fn chat_menu(ui: &mut Ui, chat: &ChatRow) -> Option<Action> {
    let id = chat.id.clone();
    let mut chosen = None;
    let mut item = |ui: &mut Ui, text: &str, action: Action| {
        if ui.button(text).clicked() {
            chosen = Some(action);
        }
    };
    if chat.unread == 0 {
        item(ui, t!("Segna come da leggere", "Mark as unread"), Action::MarkUnread { chat: id.clone() });
    } else {
        item(ui, t!("Segna come letta", "Mark as read"), Action::Read { chat: id.clone() });
    }
    item(ui, if chat.pinned { t!("Togli dall'alto", "Unpin") } else { t!("Fissa in alto", "Pin to top") }, Action::PinChat { chat: id.clone(), on: !chat.pinned });
    if chat.muted() {
        item(ui, t!("Riattiva le notifiche", "Unmute"), Action::Mute { chat: id.clone(), hours: Some(0) });
    } else {
        item(ui, t!("Silenzia per 8 ore", "Mute for 8 hours"), Action::Mute { chat: id.clone(), hours: Some(8) });
        item(ui, t!("Silenzia per una settimana", "Mute for a week"), Action::Mute { chat: id.clone(), hours: Some(168) });
        item(ui, t!("Silenzia sempre", "Mute always"), Action::Mute { chat: id.clone(), hours: None });
    }
    item(ui, if chat.archived { t!("Togli dall'archivio", "Unarchive") } else { t!("Archivia", "Archive") }, Action::Archive { chat: id, on: !chat.archived });
    chosen
}
