//! Pannello di destra: informazioni, ricerca, importanti e moduli brevi.

use eframe::egui::{self, Align, FontId, Frame, Layout, Margin, Rect, ScrollArea, Sense, TextEdit, Ui, pos2, vec2};
use egui_phosphor::regular as icon;

use super::theme::{Theme, bold_font, check, icon_button, line, primary};
use super::{App, Panel, local};
use crate::actions::Action;
use crate::store::{Account, ChatRow, Msg, Network, Section};

impl App {
    pub(super) fn side_panel(&mut self, ui: &mut Ui) {
        let Some(panel) = self.panel.clone() else { return };
        let title = match &panel {
            Panel::Info => "",
            Panel::Shelf(_) => t!("Media, documenti e link", "Media, documents and links"),
            Panel::Search => t!("Cerca nella chat", "Search in chat"),
            Panel::Starred => t!("Messaggi importanti", "Starred messages"),
            Panel::Forward(_) => t!("Inoltra a", "Forward to"),
            Panel::AddMembers => t!("Aggiungi persone", "Add people"),
            Panel::NewChat => t!("Nuova chat", "New chat"),
            Panel::NewGroup => t!("Nuovo gruppo", "New group"),
            Panel::Poll => t!("Sondaggio", "Poll"),
            Panel::Contact => t!("Invia un contatto", "Send a contact"),
            Panel::Emoji | Panel::Gifs | Panel::Stickers => "",
        };
        // Le informazioni hanno la loro barra, con silenzia e fissa.
        if panel == Panel::Info {
            match self.open.clone() {
                Some(chat) => drop(Frame::new().inner_margin(Margin { left: 12, right: 12, top: 10, bottom: 0 }).show(ui, |ui| self.info(ui, &chat))),
                None => self.panel = None,
            }
            return;
        }
        Frame::new().inner_margin(Margin { left: 16, right: 8, top: 12, bottom: 4 }).show(ui, |ui| {
            ui.horizontal(|ui| {
                if panel.is_picker() {
                    self.picker_tabs(ui, &panel);
                } else {
                    ui.heading(title);
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if icon_button(ui, icon::X, t!("Chiudi (Esc)", "Close (Esc)")).clicked() {
                        self.panel = None;
                    }
                });
            });
        });
        let chat = self.open.clone();
        Frame::new().inner_margin(Margin::symmetric(16, 4)).show(ui, |ui| match (panel, chat) {
            (Panel::NewChat, _) => self.new_chat(ui),
            (Panel::Emoji, Some(_)) => self.emoji_panel(ui),
            (Panel::Gifs, Some(chat)) => self.gifs(ui, &chat),
            (Panel::Stickers, Some(chat)) => self.sticker_panel(ui, &chat),
            (Panel::NewGroup, _) => self.new_group(ui),
            (Panel::Shelf(shelf), Some(chat)) => self.shelf_panel(ui, &chat, shelf),
            (Panel::Search, Some(chat)) => self.find(ui, &chat),
            (Panel::Starred, Some(chat)) => {
                let found = self.hub.store.starred(&chat.account, &chat.id).unwrap_or_default();
                if found.is_empty() {
                    ui.weak(t!("Nessuno. Per aggiungerne uno, clic destro su un messaggio e poi \"Segna come importante\".", "None. To add one, right-click a message and choose \"Star\"."));
                }
                self.results(ui, &chat, &found);
            }
            (Panel::Forward(id), Some(chat)) => self.forward(ui, &chat, id),
            (Panel::AddMembers, Some(chat)) => {
                self.choose_people(ui, &chat.account);
                if self.confirm_row(ui, &chat.account, t!("Aggiungi", "Add"), !self.form.chosen.is_empty()) {
                    let people = std::mem::take(&mut self.form.chosen);
                    self.act(&chat.account, Action::AddMembers { chat: chat.id, people });
                    self.show_panel(Panel::Info);
                }
            }
            (Panel::Poll, Some(chat)) => self.poll(ui, &chat),
            (Panel::Contact, Some(chat)) => {
                search_field(ui, &mut self.form.search, t!("Nome o numero", "Name or number"));
                let people = self.hub.store.people(&chat.account, self.form.search.trim(), 200).unwrap_or_default();
                if let Some(id) = self.people_rows(ui, &chat.account, &people, &[], 0.0) {
                    self.act(&chat.account, Action::Contact { chat: chat.id, id });
                    self.panel = None;
                }
            }
            _ => self.panel = None,
        });
    }

    fn confirm_row(&self, ui: &mut Ui, account: &str, text: &str, enabled: bool) -> bool {
        ui.add_space(6.0);
        primary(ui, text, self.cover(account), enabled)
    }

    /// Righe cliccabili con persone o chat; restituisce quella scelta.
    fn people_rows(&mut self, ui: &mut Ui, account: &str, people: &[(String, String)], chosen: &[String], foot: f32) -> Option<String> {
        const ROW: f32 = 44.0;
        let t = Theme::of(ui);
        let mut picked = None;
        if people.is_empty() {
            ui.weak(if self.form.search.trim().is_empty() {
                t!("I contatti compaiono appena arrivano dal telefono.", "Contacts appear as soon as they arrive from your phone.")
            } else {
                t!("Nessun contatto con questo nome.", "No contact with this name.")
            });
            return None;
        }
        ui.spacing_mut().item_spacing.y = 0.0;
        let height = (ui.available_height() - foot).max(ROW * 2.0);
        ScrollArea::vertical().auto_shrink([false, true]).max_height(height).show_rows(ui, ROW, people.len(), |ui, rows| {
            for (id, name) in &people[rows] {
                let on = chosen.contains(id);
                let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::click());
                if on || response.hovered() || response.has_focus() {
                    let fill = t.wash(on);
                    ui.painter().rect_filled(rect, 10.0, fill);
                }
                let square = Rect::from_min_size(rect.min + vec2(6.0, 7.0), vec2(30.0, 30.0));
                self.face(ui, square, account, id, name);
                let right = rect.right() - if on { 28.0 } else { 6.0 };
                line(ui, name, pos2(square.right() + 10.0, rect.top() + 13.0), right, FontId::proportional(14.0), t.ink);
                if on {
                    let at = pos2(rect.right() - 16.0, rect.center().y);
                    ui.painter().text(at, egui::Align2::CENTER_CENTER, icon::CHECK, FontId::proportional(16.0), t.ink);
                }
                response.widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, true, on, name));
                if response.clicked() {
                    picked = Some(id.clone());
                }
            }
        });
        ui.spacing_mut().item_spacing.y = 6.0;
        picked
    }

    fn choose_people(&mut self, ui: &mut Ui, account: &str) {
        search_field(ui, &mut self.form.search, t!("Nome o numero", "Name or number"));
        let people = self.hub.store.people(account, self.form.search.trim(), 200).unwrap_or_default();
        let chosen = self.form.chosen.clone();
        if let Some(id) = self.people_rows(ui, account, &people, &chosen, 48.0) {
            toggle(&mut self.form.chosen, id);
        }
    }

    fn new_chat(&mut self, ui: &mut Ui) {
        let Some(account) = self.writing_account() else {
            ui.weak(t!("Serve un account WhatsApp o Tacitus collegato.", "You need a connected WhatsApp or Tacitus account."));
            return;
        };
        ui.label(tf!("Scrivi da {}", "Write from {}", account.label));
        if account.network == Network::Tacitus {
            return self.new_tacitus(ui, &account);
        }
        search_field(ui, &mut self.form.search, t!("Nome o numero con prefisso", "Name or number with country code"));
        let search = self.form.search.trim().to_string();
        let digits: String = search.chars().filter(char::is_ascii_digit).collect();
        let number = digits.len() >= 8 && search.chars().all(|c| c.is_ascii_digit() || " +-()".contains(c));
        if number && self.form.contact.is_none() && primary(ui, &tf!("Scrivi a +{digits}", "Write to +{digits}"), self.cover(&account.id), true) {
            self.act(&account.id, Action::NewChat { phone: digits.clone() });
            return;
        }
        if number && self.form.contact.is_none() && ui.button(t!("Salva come contatto", "Save as a contact")).clicked() {
            self.form.contact = Some(Default::default());
        }
        if number && self.form.contact.is_some() {
            if let Some((first, last)) = self.contact_fields(ui, &account.id, t!("Salva e scrivi", "Save and write")) {
                self.act(&account.id, Action::SaveContact { chat: format!("{digits}@s.whatsapp.net"), first, last });
            }
            return;
        }
        if search.contains("chat.whatsapp.com/") {
            if primary(ui, t!("Entra nel gruppo", "Join the group"), self.cover(&account.id), true) {
                self.act(&account.id, Action::Join { link: search });
                self.panel = None;
            }
            return;
        }
        if ui.button(tf!("{}  Nuovo gruppo", "{}  New group", icon::USERS)).clicked() {
            self.show_panel(Panel::NewGroup);
            return;
        }
        let people = self.hub.store.people(&account.id, &search, 200).unwrap_or_default();
        if number && people.is_empty() {
            return;
        }
        if let Some(id) = self.people_rows(ui, &account.id, &people, &[], 0.0) {
            match self.hub.store.chat(&account.id, &id) {
                Some(chat) => self.open_chat(chat),
                None => {
                    let phone = id.split('@').next().unwrap_or_default().to_string();
                    self.act(&account.id, Action::NewChat { phone });
                }
            }
        }
    }

    /// Su Tacitus si parte dall'ID: la persona deve accettare prima che ci si possa scrivere.
    fn new_tacitus(&mut self, ui: &mut Ui, account: &Account) {
        search_field(ui, &mut self.form.search, t!("Nome, ID o link Tacitus", "Name, Tacitus ID or link"));
        let search = self.form.search.trim().to_string();
        if let Some(id) = crate::tacitus::person_id(&search) {
            if primary(ui, t!("Chiedi di scrivere", "Ask to chat"), self.cover(&account.id), true) {
                self.act(&account.id, Action::NewChat { phone: id });
            }
            return;
        }
        if ui.button(tf!("{}  Nuovo gruppo", "{}  New group", icon::USERS)).clicked() {
            self.show_panel(Panel::NewGroup);
            return;
        }
        let people = self.hub.store.people(&account.id, &search, 200).unwrap_or_default();
        if let Some(id) = self.people_rows(ui, &account.id, &people, &[], 0.0)
            && let Some(chat) = self.hub.store.chat(&account.id, &id)
        {
            self.open_chat(chat);
        }
    }

    fn new_group(&mut self, ui: &mut Ui) {
        let Some(account) = self.writing_account() else { return };
        ui.label(tf!("Lo crei da {}", "Creating from {}", account.label));
        ui.add(TextEdit::singleline(&mut self.form.name).hint_text(t!("Nome del gruppo", "Group name")).char_limit(100).desired_width(f32::INFINITY));
        self.choose_people(ui, &account.id);
        let ready = !self.form.name.trim().is_empty() && !self.form.chosen.is_empty();
        if self.confirm_row(ui, &account.id, t!("Crea il gruppo", "Create the group"), ready) {
            let people = std::mem::take(&mut self.form.chosen);
            self.act(&account.id, Action::CreateGroup { name: self.form.name.trim().into(), people });
            self.panel = None;
        }
    }

    fn forward(&mut self, ui: &mut Ui, chat: &ChatRow, id: String) {
        search_field(ui, &mut self.form.search, t!("Cerca una chat", "Search for a chat"));
        let search = self.form.search.trim();
        let chats = self.hub.store.chats(Some(&chat.account), search, Section::Chats, 300).unwrap_or_default();
        let rows: Vec<(String, String)> = chats.into_iter().map(|c| (c.id, c.title)).collect();
        let chosen = self.form.chosen.clone();
        // WhatsApp ammette al massimo cinque destinatari per volta.
        if let Some(to) = self.people_rows(ui, &chat.account, &rows, &chosen, 48.0)
            && (chosen.contains(&to) || chosen.len() < 5)
        {
            toggle(&mut self.form.chosen, to);
        }
        let text = match self.form.chosen.len() {
            0 | 1 => t!("Inoltra", "Forward").to_string(),
            n => tf!("Inoltra a {n} chat", "Forward to {n} chats"),
        };
        if self.confirm_row(ui, &chat.account, &text, !self.form.chosen.is_empty()) {
            let to = std::mem::take(&mut self.form.chosen);
            self.act(&chat.account, Action::Forward { chat: chat.id.clone(), id, to });
            self.panel = None;
        }
    }

    fn poll(&mut self, ui: &mut Ui, chat: &ChatRow) {
        let field = |text: &mut String, hint: &str, ui: &mut Ui| {
            ui.add(TextEdit::singleline(text).hint_text(hint).char_limit(100).desired_width(f32::INFINITY));
        };
        field(&mut self.form.name, t!("Domanda", "Question"), ui);
        ui.add_space(4.0);
        for (index, option) in self.form.options.iter_mut().enumerate() {
            field(option, &tf!("Risposta {}", "Answer {}", index + 1), ui);
        }
        // Una riga vuota in più appena l'ultima viene usata.
        if self.form.options.len() < 12 && self.form.options.last().is_some_and(|o| !o.trim().is_empty()) {
            self.form.options.push(String::new());
        }
        check(ui, &mut self.form.multiple, t!("Si può scegliere più di una risposta", "Allow more than one answer"));
        let mut options: Vec<String> = Vec::new();
        for option in self.form.options.iter().map(|o| o.trim().to_string()).filter(|o| !o.is_empty()) {
            if !options.contains(&option) {
                options.push(option);
            }
        }
        let ready = !self.form.name.trim().is_empty() && options.len() >= 2;
        if self.confirm_row(ui, &chat.account, t!("Invia il sondaggio", "Send the poll"), ready) {
            let action =
                Action::Poll { chat: chat.id.clone(), question: self.form.name.trim().into(), options, multiple: self.form.multiple };
            self.act(&chat.account, action);
            self.panel = None;
        }
        if !ready {
            ui.weak(t!("Servono la domanda e almeno due risposte diverse.", "You need the question and at least two different answers."));
        }
    }

    fn find(&mut self, ui: &mut Ui, chat: &ChatRow) {
        search_field(ui, &mut self.form.search, t!("Parola o frase", "Word or phrase"));
        let search = self.form.search.trim();
        if search.chars().count() < 2 {
            return;
        }
        let found = self.hub.store.search_messages(&chat.account, &chat.id, search, 200).unwrap_or_default();
        if found.is_empty() {
            ui.weak(t!("Nessun messaggio con queste parole tra quelli scaricati sul Mac.", "No messages with these words among those on this Mac."));
        }
        self.results(ui, chat, &found);
    }

    fn results(&mut self, ui: &mut Ui, chat: &ChatRow, found: &[Msg]) {
        const ROW: f32 = 48.0;
        let t = Theme::of(ui);
        let mut jump = None;
        ScrollArea::vertical().auto_shrink(false).show_rows(ui, ROW, found.len(), |ui, rows| {
            for msg in &found[rows] {
                let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::click());
                if response.hovered() || response.has_focus() {
                    ui.painter().rect_filled(rect, 6.0, t.wash(false));
                }
                let who = if msg.from_me { t!("Tu", "You") } else if msg.sender_name.is_empty() { &chat.title } else { &msg.sender_name };
                let when = local(msg.ts, "%d/%m/%y %H:%M");
                let at = rect.right_top() + vec2(-6.0, 6.0);
                let time = ui.painter().text(at, egui::Align2::RIGHT_TOP, when, FontId::proportional(11.5), t.soft);
                line(ui, who, rect.min + vec2(6.0, 5.0), time.left() - 6.0, bold_font(12.5), t.ink);
                line(ui, &msg.summary(), rect.min + vec2(6.0, 24.0), rect.right() - 6.0, FontId::proportional(13.0), t.soft);
                if response.clicked() {
                    jump = Some(msg.id.clone());
                }
            }
        });
        if let Some(id) = jump {
            self.jump(ui.ctx(), id);
        }
    }
}

fn toggle(list: &mut Vec<String>, id: String) {
    match list.iter().position(|x| *x == id) {
        Some(at) => {
            list.remove(at);
        }
        None => list.push(id),
    }
}

fn search_field(ui: &mut Ui, text: &mut String, hint: &str) {
    let response = ui.add(TextEdit::singleline(text).hint_text(hint).margin(Margin::symmetric(10, 7)).desired_width(f32::INFINITY));
    // Il campo riceve il cursore appena il pannello si apre.
    let first = ui.scope_id().with("già aperto");
    let now = ui.ctx().cumulative_frame_nr();
    let last = ui.data(|d| d.get_temp::<u64>(first)).unwrap_or(0);
    ui.data_mut(|d| d.insert_temp(first, now));
    if now > last + 2 {
        response.request_focus();
    }
}
