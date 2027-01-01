//! Informazioni su una chat: azioni, descrizione, community, persone, media.

use eframe::egui::{self, Align, Align2, Color32, FontId, Frame, Layout, Margin, Rect, Response, RichText, ScrollArea, Sense, TextEdit, Ui, pos2, vec2};
use egui_phosphor::regular as icon;

use super::theme::{Theme, bold, bold_font, check, icon_button, line, lines, primary};
use super::{App, Panel, local, open_file, text};
use crate::actions::Action;
use crate::hub::{Consent, GroupInfo, Live};
use crate::store::{ChatRow, Kind, Msg, Network, Shelf, role};

/// Quante righe si vedono prima di "Mostra tutti".
const FEW: usize = 5;
const PERSON: f32 = 42.0;

const CLEAR: &str = "Svuota la chat";
const LEAVE: &str = "Esci dal gruppo";
const UNFOLLOW: &str = "Smetti di seguire";
const BLOCK: &str = "Blocca il contatto";
const DELETE: &str = "Elimina la chat";

/// Le azioni si riconoscono dal testo italiano; a schermo va questo.
fn shown(action: &'static str) -> &'static str {
    match action {
        CLEAR => t!(CLEAR, "Clear chat"),
        LEAVE => t!(LEAVE, "Leave group"),
        UNFOLLOW => t!(UNFOLLOW, "Unfollow"),
        BLOCK => t!(BLOCK, "Block contact"),
        _ => t!(DELETE, "Delete chat"),
    }
}

impl App {
    pub(super) fn info(&mut self, ui: &mut Ui, chat: &ChatRow) {
        let live = self.hub.live(&chat.account, &chat.id);
        let whatsapp = chat.network == Network::WhatsApp;
        let tacitus = chat.network == Network::Tacitus;
        let may_edit = !tacitus && live.group.as_ref().is_some_and(|g| g.i_am_admin || !g.only_admins_edit);
        ui.horizontal(|ui| {
            let muted = chat.muted();
            let (glyph, name) = if muted { (icon::BELL_SLASH, t!("Riattiva le notifiche", "Unmute")) } else { (icon::BELL, t!("Silenzia", "Mute")) };
            if toggle_button(ui, glyph, name, muted) {
                self.act(&chat.account, Action::Mute { chat: chat.id.clone(), hours: if muted { Some(0) } else { None } });
            }
            if toggle_button(ui, icon::PUSH_PIN, if chat.pinned { t!("Togli dall'alto", "Unpin") } else { t!("Fissa in alto", "Pin to top") }, chat.pinned) {
                self.act(&chat.account, Action::PinChat { chat: chat.id.clone(), on: !chat.pinned });
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if icon_button(ui, icon::X, t!("Chiudi (Esc)", "Close (Esc)")).clicked() {
                    self.panel = None;
                }
                if may_edit && link(ui, t!("Modifica nome", "Edit name")) {
                    self.form.editing = Some(("nome", chat.title.clone()));
                }
            });
        });
        ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 8.0;
            self.identity(ui, chat);
            self.main_actions(ui, chat, &live);
            self.confirmation(ui, chat);
            if let Some(group) = &live.group {
                self.description(ui, chat, group, may_edit);
                self.community(ui, chat, group);
                if !group.members.is_empty() || group.i_am_admin {
                    self.members(ui, chat, group);
                }
                if group.i_am_admin && !tacitus {
                    self.permissions(ui, chat, group, whatsapp);
                }
            } else {
                if !live.about.is_empty() {
                    section(ui, "Info", None);
                    card(ui, |ui| ui.add(egui::Label::new(&live.about).wrap()));
                }
                if !tacitus {
                    self.last_seen(ui, chat, &live);
                }
            }
            if tacitus && chat.role == role::PLAIN {
                section(ui, t!("Foto e file", "Photos and files"), None);
                card(ui, |ui| {
                    for (consent, text) in [
                        (Consent::Ask, t!("Chiedi per foto e video", "Ask about photos and videos")),
                        (Consent::Allow, t!("Accetta sempre", "Always accept")),
                        (Consent::Block, t!("Blocca tutti i file", "Block all files")),
                    ] {
                        let on = live.files == consent;
                        let glyph = if on { icon::RADIO_BUTTON } else { icon::CIRCLE };
                        let choice = ui.add(egui::Button::new(format!("{glyph}  {text}")).frame(false));
                        choice.widget_info(|| egui::WidgetInfo::selected(egui::Role::RadioButton, true, on, text));
                        if choice.clicked() && !on {
                            self.act(&chat.account, Action::AcceptFiles { chat: chat.id.clone(), consent });
                        }
                    }
                });
            }
            section(ui, t!("Sfondo", "Wallpaper"), None);
            card(ui, |ui| self.wall_picker(ui, &super::wall::key(&chat.account, &chat.id)));
            self.media_summary(ui, chat);
            ui.add_space(14.0);
            if self.form.wide.contains(&"fondo") {
                ui.scroll_to_cursor(Some(Align::BOTTOM));
            }
        });
    }

    fn identity(&mut self, ui: &mut Ui, chat: &ChatRow) {
        let t = Theme::of(ui);
        ui.add_space(8.0);
        ui.vertical_centered(|ui| {
            let (rect, _) = ui.allocate_exact_size(vec2(76.0, 76.0), Sense::hover());
            self.portrait(ui, rect, &chat.account, &chat.id, &chat.title);
            self.enlargeable(ui, rect, egui::Id::unique("foto-info"), &chat.account, &chat.id, &chat.title);
            ui.spacing_mut().item_spacing.y = 3.0;
            if matches!(self.form.editing, Some(("nome", _))) {
                self.editor(ui, chat, 1);
                return;
            }
            ui.add(egui::Label::new(bold(&chat.title, 17.0)).wrap());
            if let Some(phone) = chat.id.strip_suffix("@s.whatsapp.net").filter(|_| !chat.title.starts_with('+')) {
                ui.label(RichText::new(format!("+{phone}")).color(t.soft));
            }
            let network = chat.network.name();
            ui.label(RichText::new(tf!("{network}, da {}", "{network}, from {}", self.label(&chat.account))).size(12.5).color(t.soft));
        });
        self.contact(ui, chat);
        ui.add_space(4.0);
    }

    fn main_actions(&mut self, ui: &mut Ui, chat: &ChatRow, live: &Live) {
        const SIDE: f32 = 46.0;
        let whatsapp = chat.network == Network::WhatsApp;
        let writable = whatsapp && !chat.is_channel();
        let count = if writable { 5.0 } else if whatsapp { 4.0 } else { 3.0 };
        let id = chat.id.clone();
        let (area, _) = ui.allocate_exact_size(vec2(ui.available_width(), SIDE), Sense::hover());
        let gap = ((area.width() - count * SIDE) / (count - 1.0)).clamp(2.0, 14.0);
        let width = count * SIDE + (count - 1.0) * gap;
        let row = Rect::from_center_size(area.center(), vec2(width, SIDE));
        ui.scope_builder(egui::UiBuilder::new().max_rect(row).layout(Layout::left_to_right(Align::Center)), |ui| {
            ui.spacing_mut().item_spacing.x = gap;
            if round(ui, icon::MAGNIFYING_GLASS, t!("Cerca nella chat", "Search in chat")).clicked() {
                self.show_panel(Panel::Search);
            }
            if round(ui, icon::ARCHIVE, if chat.archived { t!("Togli dall'archivio", "Unarchive") } else { t!("Archivia", "Archive") }).clicked() {
                self.act(&chat.account, Action::Archive { chat: id.clone(), on: !chat.archived });
            }
            if writable {
                let response = round(ui, icon::TIMER, t!("Messaggi temporanei", "Disappearing messages"));
                egui::Popup::menu(&response).show(|ui| {
                    ui.label(RichText::new(t!("I messaggi nuovi spariscono dopo", "New messages disappear after")).color(Theme::of(ui).soft));
                    for (seconds, name) in [(0, t!("Mai", "Never")), (86_400, t!("24 ore", "24 hours")), (604_800, t!("7 giorni", "7 days")), (7_776_000, t!("90 giorni", "90 days"))] {
                        if ui.selectable_label(chat.ephemeral == seconds, name).clicked() {
                            self.act(&chat.account, Action::Ephemeral { chat: id.clone(), seconds });
                            ui.close();
                        }
                    }
                });
            }
            if whatsapp && round(ui, icon::STAR, t!("Messaggi importanti", "Starred messages")).clicked() {
                self.show_panel(Panel::Starred);
            }
            let more = round(ui, icon::DOTS_THREE, t!("Altro", "More"));
            egui::Popup::menu(&more).show(|ui| {
                if live.blocked && ui.button(t!("Sblocca il contatto", "Unblock contact")).clicked() {
                    self.act(&chat.account, Action::Block { chat: id.clone(), on: false });
                    ui.close();
                }
                let danger = Theme::of(ui).danger;
                let risky: &[&'static str] = match (chat.is_group(), chat.is_channel(), whatsapp) {
                    _ if chat.visiting => &[],
                    _ if matches!(chat.role, role::TACITUS_REQUEST | role::TACITUS_INVITE) => &[],
                    _ if chat.role == role::TACITUS_WAITING => &[DELETE],
                    _ if chat.role == role::TACITUS_NOTES => &[CLEAR],
                    (true, _, true) => &[CLEAR, LEAVE],
                    (true, ..) if chat.network == Network::Tacitus => &[CLEAR, LEAVE],
                    _ if chat.network == Network::Tacitus && live.blocked => &[CLEAR, DELETE],
                    _ if chat.network == Network::Tacitus => &[CLEAR, BLOCK, DELETE],
                    (true, _, false) => &[LEAVE],
                    (_, true, _) => &[UNFOLLOW],
                    (_, _, true) if live.blocked => &[CLEAR, DELETE],
                    (_, _, true) => &[CLEAR, BLOCK, DELETE],
                    _ => &[],
                };
                for text in risky {
                    if ui.button(RichText::new(shown(text)).color(danger)).clicked() {
                        self.form.confirm = Some(text);
                        ui.close();
                    }
                }
                if risky.is_empty() {
                    ui.label(t!("Nessun'altra azione per questa chat", "No other actions for this chat"));
                }
            });
        });
    }

    /// Azioni che non si annullano: si spiega cosa succede, e serve un secondo clic.
    fn confirmation(&mut self, ui: &mut Ui, chat: &ChatRow) {
        let Some(text) = self.form.confirm else { return };
        let id = chat.id.clone();
        let whatsapp = chat.network == Network::WhatsApp;
        let (warning, action) = match text {
            // Qui non c'è un telefono: tutto sta su questo computer.
            CLEAR if chat.network == Network::Tacitus => (t!("Cancella tutti i messaggi da questo computer.", "Deletes every message from this computer."), Action::Clear { chat: id }),
            DELETE if chat.network == Network::Tacitus => (t!("La chat sparisce da questo computer.", "The chat disappears from this computer."), Action::DeleteChat { chat: id }),
            BLOCK if chat.network == Network::Tacitus => (t!("Non potrà più scriverti.", "They won't be able to message you."), Action::Block { chat: id, on: true }),
            CLEAR => (t!("Cancella tutti i messaggi, anche sul telefono.", "Deletes every message, on your phone too."), Action::Clear { chat: id }),
            LEAVE if chat.network == Network::Tacitus => (t!("Se il gruppo l'hai creato tu, uscendo lo chiudi per tutti.", "If you own this group, leaving closes it for everyone."), Action::Leave { chat: id }),
            LEAVE => (t!("Gli altri potranno vedere che sei uscito.", "The others will be able to see that you left."), Action::Leave { chat: id }),
            UNFOLLOW if whatsapp => (t!("Non segui più il canale.", "You'll stop following the channel."), Action::LeaveChannel { chat: id }),
            UNFOLLOW => (t!("Non segui più il canale.", "You'll stop following the channel."), Action::Leave { chat: id }),
            BLOCK => (t!("Non potrà più scriverti né chiamarti.", "They won't be able to message or call you."), Action::Block { chat: id, on: true }),
            _ => (t!("La chat sparisce anche dal telefono.", "The chat disappears from your phone too."), Action::DeleteChat { chat: id }),
        };
        card(ui, |ui| {
            ui.add(egui::Label::new(bold(format!("{}?", shown(text)), 14.0)).wrap());
            ui.add(egui::Label::new(warning).wrap());
            ui.horizontal(|ui| {
                let button = egui::Button::new(bold(shown(text), 13.0).color(Color32::WHITE)).fill(Color32::from_rgb(0xB4, 0x23, 0x18));
                if ui.add(button).clicked() {
                    self.form.confirm = None;
                    self.act(&chat.account, action);
                }
                if ui.button(t!("Annulla", "Cancel")).clicked() {
                    self.form.confirm = None;
                }
            });
        });
    }

    /// Salvare la persona in rubrica, o cambiarle nome.
    fn contact(&mut self, ui: &mut Ui, chat: &ChatRow) {
        let telegram = chat.network == Network::Telegram;
        let person = if chat.network == Network::Tacitus { chat.role == 0 } else if telegram { !chat.is_group() && !chat.is_channel() && chat.role != role::TELEGRAM_BOT } else { chat.id.ends_with("@s.whatsapp.net") };
        let me = self.hub.store.setting(&format!("me {}", chat.account)).is_some_and(|me| me == chat.id);
        if !person || me {
            return;
        }
        if self.form.contact.is_some() {
            card(ui, |ui| {
                if let Some((first, last)) = self.contact_fields(ui, &chat.account, t!("Salva", "Save")) {
                    self.act(&chat.account, Action::SaveContact { chat: chat.id.clone(), first, last });
                }
            });
            return;
        }
        let saved = if telegram { self.hub.live(&chat.account, &chat.id).contact } else { self.hub.store.saved_contact(&chat.account, &chat.id) };
        ui.vertical_centered(|ui| {
            if link(ui, if saved { t!("Cambia nome", "Change name") } else { t!("Salva nei contatti", "Save to contacts") }) {
                // Senza un nome il titolo è il numero: non serve come punto di partenza.
                let name = if chat.title.starts_with('+') { "" } else { chat.title.as_str() };
                let (first, last) = name.split_once(' ').unwrap_or((name, ""));
                self.form.contact = Some((first.into(), last.into()));
            }
        });
    }

    /// Nome e cognome. Restituisce che cosa salvare quando si conferma.
    pub(super) fn contact_fields(&mut self, ui: &mut Ui, account: &str, confirm: &str) -> Option<(String, String)> {
        let (mut first, mut last) = self.form.contact.take()?;
        for (name, text) in [(t!("Nome", "First name"), &mut first), (t!("Cognome, se vuoi", "Last name, optional"), &mut last)] {
            let field = TextEdit::singleline(text).hint_text(name).margin(Margin::symmetric(10, 7)).desired_width(f32::INFINITY);
            ui.add(field).widget_info(|| egui::WidgetInfo::labeled(egui::Role::TextInput, true, name));
        }
        let only_here = self.accounts.iter().any(|a| a.id == account && a.network == Network::Tacitus);
        let note = if only_here {
            t!("Il nome lo vedi solo tu, su questo computer.", "Only you see this name, on this computer.")
        } else {
            t!("Si salva anche sul telefono e sugli altri dispositivi collegati.", "Also saved on your phone and other linked devices.")
        };
        ui.label(RichText::new(note).size(12.5).color(Theme::of(ui).soft));
        let (mut save, mut cancel) = (false, false);
        ui.horizontal(|ui| {
            save = primary(ui, confirm, self.cover(account), !first.trim().is_empty());
            cancel = ui.button(t!("Annulla", "Cancel")).clicked();
        });
        if save {
            return Some((first.trim().into(), last.trim().into()));
        }
        if !cancel {
            self.form.contact = Some((first, last));
        }
        None
    }

    fn editor(&mut self, ui: &mut Ui, chat: &ChatRow, rows: usize) {
        let Some((what, mut text)) = self.form.editing.take() else { return };
        ui.add(TextEdit::multiline(&mut text).desired_rows(rows).margin(Margin::symmetric(10, 7)).desired_width(f32::INFINITY));
        let mut keep = true;
        ui.horizontal(|ui| {
            if primary(ui, t!("Salva", "Save"), self.cover(&chat.account), what != "nome" || !text.trim().is_empty()) {
                let (id, value) = (chat.id.clone(), text.trim().to_string());
                let action = if what == "nome" { Action::Rename { chat: id, name: value } } else { Action::Describe { chat: id, text: value } };
                self.act(&chat.account, action);
                keep = false;
            }
            keep &= !ui.button(t!("Annulla", "Cancel")).clicked();
        });
        if keep {
            self.form.editing = Some((what, text));
        }
    }

    /// WhatsApp dice l'ultimo accesso degli altri solo a chi si fa vedere in linea: se manca, qui si legge perché.
    fn last_seen(&mut self, ui: &mut Ui, chat: &ChatRow, live: &Live) {
        if chat.is_channel() || chat.role == role::TELEGRAM_BOT || live.blocked {
            return;
        }
        let known = super::presence(live, false);
        let hidden = chat.network == Network::WhatsApp && !self.setting("show_online", false);
        section(ui, t!("Ultimo accesso", "Last seen"), None);
        let show = card(ui, |ui| {
            if !known.is_empty() {
                ui.label(known);
                return false;
            }
            let why = if hidden {
                t!("WhatsApp lo dice solo a chi si fa vedere in linea, e ora tu non ti mostri.", "WhatsApp only tells people who show when they're online, and right now you don't.")
            } else {
                t!("Non disponibile. Forse questa persona lo nasconde.", "Not available. This person may be hiding it.")
            };
            ui.add(egui::Label::new(why).wrap());
            hidden && link(ui, t!("Mostrami in linea", "Show me online"))
        });
        if show {
            self.show_online(true);
        }
    }

    fn description(&mut self, ui: &mut Ui, chat: &ChatRow, group: &GroupInfo, may_edit: bool) {
        let editing = matches!(self.form.editing, Some(("descrizione", _)));
        if group.description.is_empty() && !may_edit {
            return;
        }
        let title = if chat.is_channel() { t!("Descrizione del canale", "Channel description") } else { t!("Descrizione", "Description") };
        if section(ui, title, (may_edit && !editing).then_some(if group.description.is_empty() { t!("Aggiungi", "Add") } else { t!("Modifica", "Edit") })) {
            self.form.editing = Some(("descrizione", group.description.clone()));
        }
        if editing {
            self.editor(ui, chat, 4);
        } else if !group.description.is_empty() {
            let long = group.description.chars().count() > 130 || group.description.lines().count() > 3;
            let open = self.form.wide.contains(&"descrizione");
            card(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                if long && !open {
                    let t = Theme::of(ui);
                    let width = ui.available_width();
                    let (rect, _) = ui.allocate_exact_size(vec2(width, 50.0), Sense::hover());
                    lines(ui, &group.description, rect.min, rect.right(), FontId::proportional(14.0), t.ink, 3);
                } else {
                    ui.add(egui::Label::new(&group.description).wrap().selectable(true));
                }
                if long && link(ui, if open { t!("Mostra meno", "Show less") } else { t!("Mostra tutto", "Show all") }) {
                    self.widen("descrizione");
                }
            });
        }
    }

    fn widen(&mut self, what: &'static str) {
        match self.form.wide.iter().position(|w| *w == what) {
            Some(at) => drop(self.form.wide.remove(at)),
            None => self.form.wide.push(what),
        }
    }

    /// La community a cui appartiene il gruppo, con gli altri suoi gruppi.
    fn community(&mut self, ui: &mut Ui, chat: &ChatRow, group: &GroupInfo) {
        if chat.parent.is_empty() {
            return;
        }
        let t = Theme::of(ui);
        let title = if chat.community.is_empty() { "Community".to_string() } else { format!("Community {}", chat.community) };
        let open = self.form.wide.contains(&"community");
        let more = (group.subgroups.len() > FEW).then_some(if open { t!("Mostra meno", "Show less") } else { t!("Mostra tutti", "Show all") });
        if section(ui, &title, more) {
            self.widen("community");
        }
        card(ui, |ui| {
            if chat.role == role::ANNOUNCEMENTS {
                ui.add(egui::Label::new(RichText::new(t!("Questo è il gruppo degli annunci: scrivono gli amministratori della community.", "This is the announcements group: community admins write here.")).color(t.soft)).wrap());
            }
            if group.subgroups.is_empty() {
                ui.label(RichText::new(t!("Carico gli altri gruppi", "Loading the other groups")).color(t.soft));
            }
            let shown = if open { group.subgroups.len() } else { FEW };
            for sub in group.subgroups.iter().take(shown) {
                let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 44.0), Sense::click());
                highlight(ui, rect, &response, &t);
                let square = Rect::from_min_size(rect.min + vec2(0.0, 6.0), vec2(32.0, 32.0));
                self.portrait(ui, square, &chat.account, &sub.id, &sub.name);
                let here = sub.id == chat.id;
                let label = if here { t!("Qui", "Here") } else if sub.joined { t!("Apri", "Open") } else { t!("Entra", "Join") };
                let color = if here { t.soft } else { t.accent() };
                let tag = ui.painter().text(pos2(rect.right(), rect.center().y), Align2::RIGHT_CENTER, label, bold_font(12.5), color);
                let left = square.right() + 10.0;
                line(ui, &sub.name, pos2(left, rect.top() + 5.0), tag.left() - 8.0, FontId::proportional(14.0), t.ink);
                let note = match (sub.announcements, sub.people) {
                    (true, _) => t!("Annunci", "Announcements").to_string(),
                    (_, Some(1)) => t!("1 persona", "1 person").into(),
                    (_, Some(n)) => tf!("{n} persone", "{n} people"),
                    _ => String::new(),
                };
                line(ui, &note, pos2(left, rect.top() + 23.0), tag.left() - 8.0, FontId::proportional(12.0), t.soft);
                response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, !here, format!("{label} {}", sub.name)));
                if response.clicked() && !here {
                    match self.hub.store.chat(&chat.account, &sub.id).filter(|_| sub.joined) {
                        Some(row) => self.open_chat(row),
                        None => self.act(&chat.account, Action::JoinSubgroup { community: chat.parent.clone(), chat: sub.id.clone() }),
                    }
                }
            }
        });
    }

    fn members(&mut self, ui: &mut Ui, chat: &ChatRow, group: &GroupInfo) {
        let t = Theme::of(ui);
        let id = chat.id.clone();
        let can_add = chat.network != Network::Telegram;
        let total = group.total.max(group.members.len());
        let open = self.form.wide.contains(&"persone");
        let wanted = self.form.search.trim().to_lowercase();
        let more = (group.members.len() > FEW && wanted.is_empty()).then_some(if open { t!("Mostra meno", "Show less") } else { t!("Mostra tutti", "Show all") });
        if section(ui, if total == 1 { t!("1 persona", "1 person").into() } else { tf!("{total} persone", "{total} people") }.as_str(), more) {
            self.widen("persone");
        }
        card(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            if group.members.len() > FEW {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(icon::MAGNIFYING_GLASS).size(17.0).color(t.soft));
                    let hint = tf!("Cerca tra {} persone", "Search {} people", group.members.len());
                    ui.add(TextEdit::singleline(&mut self.form.search).hint_text(hint).frame(Frame::new().inner_margin(Margin { left: 5, right: 0, top: 6, bottom: 4 })).desired_width(f32::INFINITY));
                });
                ui.add_space(6.0);
            }
            if can_add && group.i_am_admin && wanted.is_empty() {
                let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), PERSON), Sense::click());
                highlight(ui, rect, &response, &t);
                ui.painter().text(pos2(rect.left() + 15.0, rect.center().y), Align2::CENTER_CENTER, icon::USER_PLUS, FontId::proportional(19.0), t.ink);
                line(ui, t!("Aggiungi persone", "Add people"), pos2(rect.left() + 40.0, rect.top() + 12.0), rect.right(), FontId::proportional(14.0), t.ink);
                response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, t!("Aggiungi persone", "Add people")));
                if response.clicked() {
                    self.show_panel(Panel::AddMembers);
                }
            }
            let found: Vec<_> = group.members.iter().filter(|m| wanted.is_empty() || m.name.to_lowercase().contains(&wanted)).collect();
            if found.is_empty() {
                ui.label(RichText::new(if wanted.is_empty() { t!("Solo gli amministratori vedono l'elenco.", "Only admins can see the list.") } else { t!("Nessuno con questo nome.", "Nobody with this name.") }).color(t.soft));
            }
            let shown = if open || !wanted.is_empty() { found.len() } else { FEW };
            for member in found.into_iter().take(shown) {
                let sense = if member.me { Sense::hover() } else { Sense::click() };
                let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), PERSON), sense);
                if !ui.is_rect_visible(rect) {
                    continue;
                }
                if !member.me {
                    highlight(ui, rect, &response, &t);
                }
                let square = Rect::from_min_size(rect.min + vec2(0.0, 6.0), vec2(30.0, 30.0));
                self.face(ui, square, &chat.account, &member.id, &member.name);
                let here = self.hub.here(&chat.account, member);
                if here {
                    super::list::dot(ui, square, t.wash(response.hovered() || response.has_focus()));
                }
                let room = rect.right() - if member.admin { 52.0 } else { 0.0 };
                let name = line(ui, &member.name, pos2(square.right() + 10.0, rect.top() + 12.0), room, FontId::proportional(14.0), t.ink);
                if member.admin {
                    let tag = Rect::from_min_size(pos2(name.right() + 6.0, rect.center().y - 9.0), vec2(44.0, 18.0));
                    ui.painter().rect_filled(tag, 5.0, t.page);
                    ui.painter().text(tag.center(), Align2::CENTER_CENTER, "Admin", bold_font(11.0), t.ink);
                }
                let spoken = if member.admin { tf!("{}, amministratore", "{}, admin", member.name) } else { member.name.clone() };
                let spoken = if here { tf!("{spoken}, in linea", "{spoken}, online") } else { spoken };
                response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &spoken));
                if member.me {
                    continue;
                }
                egui::Popup::menu(&response.on_hover_cursor(egui::CursorIcon::PointingHand)).id(ui.scope_id().with(&member.id)).show(|ui| {
                    if ui.button(t!("Scrivi in privato", "Message privately")).clicked() {
                        match self.hub.store.chat(&chat.account, &member.id) {
                            Some(row) => self.open_chat(row),
                            None => {
                                let phone = member.id.split('@').next().unwrap_or_default().to_string();
                                self.act(&chat.account, Action::NewChat { phone });
                            }
                        }
                        ui.close();
                    }
                    if group.i_am_admin {
                        if ui.button(if member.admin { t!("Togli da amministratore", "Remove as admin") } else { t!("Rendi amministratore", "Make admin") }).clicked() {
                            self.act(&chat.account, Action::SetAdmin { chat: id.clone(), id: member.id.clone(), on: !member.admin });
                            ui.close();
                        }
                        if ui.button(RichText::new(t!("Togli dal gruppo", "Remove from group")).color(t.danger)).clicked() {
                            self.act(&chat.account, Action::RemoveMember { chat: id.clone(), id: member.id.clone() });
                            ui.close();
                        }
                    }
                });
            }
            if total > group.members.len() && open {
                ui.add_space(4.0);
                ui.label(RichText::new(tf!("Qui vedi i primi {}.", "Showing the first {}.", group.members.len())).size(12.5).color(t.soft));
            }
        });
    }

    fn permissions(&mut self, ui: &mut Ui, chat: &ChatRow, group: &GroupInfo, whatsapp: bool) {
        let t = Theme::of(ui);
        let id = chat.id.clone();
        section(ui, t!("Permessi e invito", "Permissions and invite"), None);
        card(ui, |ui| {
            if whatsapp {
                let mut write = group.only_admins_write;
                if check(ui, &mut write, t!("Scrivono solo gli amministratori", "Only admins can write")) {
                    self.act(&chat.account, Action::OnlyAdminsWrite { chat: id.clone(), on: write });
                }
                let mut edit = group.only_admins_edit;
                if check(ui, &mut edit, t!("Nome e foto li cambiano solo gli amministratori", "Only admins can change name and photo")) {
                    self.act(&chat.account, Action::OnlyAdminsEdit { chat: id.clone(), on: edit });
                }
            }
            if group.invite.is_empty() {
                if link(ui, t!("Mostra il link d'invito", "Show the invite link")) {
                    self.act(&chat.account, Action::InviteLink { chat: id.clone(), reset: false });
                }
                return;
            }
            ui.add(egui::Label::new(RichText::new(&group.invite).size(12.5).color(t.soft)).wrap());
            ui.horizontal(|ui| {
                if link(ui, t!("Copia il link", "Copy link")) {
                    ui.ctx().copy_text(group.invite.clone());
                    self.hub.notify(crate::hub::Notice::Done(t!("Link copiato", "Link copied").into()));
                }
                ui.add_space(10.0);
                if link(ui, t!("Cambia link", "Reset link")) {
                    self.act(&chat.account, Action::InviteLink { chat: id.clone(), reset: true });
                }
            });
        });
    }

    /// Le raccolte si rileggono solo quando l'archivio cambia.
    fn shelf(&mut self, chat: &ChatRow, shelf: Shelf) -> Vec<Msg> {
        let (now, key) = (self.hub.revision(), format!("{} {}", chat.account, chat.id));
        if let Some((seen, owner, found)) = self.shelves.get(&shelf)
            && (*seen, owner) == (now, &key)
        {
            return found.clone();
        }
        if self.requested.insert(format!("raccolta {shelf:?} {key}")) {
            self.act(&chat.account, Action::Gallery { chat: chat.id.clone(), shelf });
        }
        let found = self.hub.store.shelf(&chat.account, &chat.id, shelf, 300).unwrap_or_default();
        self.shelves.insert(shelf, (now, key, found.clone()));
        found
    }

    fn media_summary(&mut self, ui: &mut Ui, chat: &ChatRow) {
        let t = Theme::of(ui);
        let media = self.shelf(chat, Shelf::Media);
        if section(ui, "Media", (media.len() > 6).then_some(t!("Mostra tutti", "Show all"))) {
            self.show_panel(Panel::Shelf(Shelf::Media));
        }
        card(ui, |ui| {
            if media.is_empty() {
                ui.label(RichText::new(t!("Nessuna foto o video.", "No photos or videos.")).color(t.soft));
            } else {
                self.tiles(ui, chat, &media[..media.len().min(6)]);
            }
            ui.spacing_mut().item_spacing.y = 0.0;
            ui.add_space(4.0);
            for (shelf, glyph, name) in [(Shelf::Documents, icon::FILE, t!("Documenti", "Documents")), (Shelf::Links, icon::LINK, t!("Link", "Links"))] {
                let count = self.shelf(chat, shelf).len();
                let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 38.0), Sense::click());
                highlight(ui, rect, &response, &t);
                ui.painter().text(pos2(rect.left() + 11.0, rect.center().y), Align2::CENTER_CENTER, glyph, FontId::proportional(18.0), t.ink);
                line(ui, name, pos2(rect.left() + 32.0, rect.top() + 10.0), rect.right(), FontId::proportional(14.0), t.ink);
                let caret = ui.painter().text(rect.right_center(), Align2::RIGHT_CENTER, icon::CARET_RIGHT, FontId::proportional(13.0), t.soft);
                let count = if count >= 300 { t!("300 o più", "300 or more").to_string() } else { count.to_string() };
                ui.painter().text(pos2(caret.left() - 6.0, rect.center().y), Align2::RIGHT_CENTER, count, FontId::proportional(13.0), t.soft);
                response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, name));
                if response.clicked() {
                    self.show_panel(Panel::Shelf(shelf));
                }
            }
        });
    }

    pub(super) fn shelf_panel(&mut self, ui: &mut Ui, chat: &ChatRow, current: Shelf) {
        let t = Theme::of(ui);
        ui.horizontal(|ui| {
            for (shelf, name) in [(Shelf::Media, "Media"), (Shelf::Documents, t!("Documenti", "Documents")), (Shelf::Links, t!("Link", "Links"))] {
                if ui.selectable_label(shelf == current, name).clicked() {
                    self.show_panel(Panel::Shelf(shelf));
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if link(ui, "Info") {
                    self.show_panel(Panel::Info);
                }
            });
        });
        ui.add_space(6.0);
        let found = self.shelf(chat, current);
        if found.is_empty() {
            ui.add(egui::Label::new(RichText::new(match current {
                Shelf::Media => t!("Nessuna foto o video.", "No photos or videos."),
                Shelf::Documents => t!("Nessun documento.", "No documents."),
                Shelf::Links => t!("Nessun link.", "No links."),
            }).color(t.soft)).wrap());
        }
        if current == Shelf::Media {
            let row = tile_side(ui.available_width()) + 4.0;
            ui.spacing_mut().item_spacing.y = 0.0;
            ScrollArea::vertical().id_salt("media").auto_shrink(false).show_rows(ui, row, found.len().div_ceil(3), |ui, rows| {
                self.tiles(ui, chat, &found[rows.start * 3..(rows.end * 3).min(found.len())]);
            });
            return;
        }
        ui.spacing_mut().item_spacing.y = 0.0;
        ScrollArea::vertical().id_salt("righe").auto_shrink(false).show_rows(ui, 52.0, found.len(), |ui, rows| {
            for msg in &found[rows] {
                let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 52.0), Sense::click());
                highlight(ui, rect, &response, &t);
                let url = text::first_link(&msg.text);
                let (glyph, title) = match current {
                    Shelf::Links => (icon::LINK, url.trim_start_matches("https://").trim_start_matches("http://").to_string()),
                    _ => (icon::FILE, if msg.text.is_empty() { t!("Documento", "Document").into() } else { msg.text.clone() }),
                };
                ui.painter().text(pos2(rect.left() + 12.0, rect.center().y), Align2::CENTER_CENTER, glyph, FontId::proportional(20.0), t.ink);
                line(ui, &title, rect.min + vec2(34.0, 8.0), rect.right(), FontId::proportional(14.0), t.ink);
                let who = if msg.from_me { t!("Tu", "You") } else if msg.sender_name.is_empty() { &chat.title } else { &msg.sender_name };
                let state = if current == Shelf::Documents && msg.file.is_empty() { t!(", da scaricare", ", not downloaded") } else { "" };
                let note = format!("{who}, {}{state}", local(msg.ts, "%d/%m/%Y"));
                line(ui, &note, rect.min + vec2(34.0, 28.0), rect.right(), FontId::proportional(12.0), t.soft);
                response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &title));
                if !response.clicked() {
                    continue;
                }
                if current == Shelf::Links {
                    self.browse(url);
                } else if msg.file.is_empty() {
                    self.act(&chat.account, Action::Download { chat: chat.id.clone(), id: msg.id.clone(), auto: false });
                } else {
                    open_file(std::path::Path::new(&msg.file));
                }
            }
        });
    }

    /// Griglia a tre colonne; le foto si scaricano solo quando si vedono.
    fn tiles(&mut self, ui: &mut Ui, chat: &ChatRow, found: &[Msg]) {
        let t = Theme::of(ui);
        let side = tile_side(ui.available_width());
        let auto = self.setting("auto_download", true);
        for row in found.chunks(3) {
            let (area, _) = ui.allocate_exact_size(vec2(ui.available_width(), side + 4.0), Sense::hover());
            for (column, msg) in row.iter().enumerate() {
                let rect = Rect::from_min_size(area.min + vec2(column as f32 * (side + 4.0), 0.0), vec2(side, side));
                let response = ui.interact(rect, egui::Id::unique(("media", &chat.id, &msg.id)), Sense::click());
                let here = !msg.file.is_empty();
                let photo = msg.kind == Kind::Image;
                let light = photo || msg.kind == Kind::Gif;
                let download = Action::Download { chat: chat.id.clone(), id: msg.id.clone(), auto: false };
                if light && !here && auto && ui.is_rect_visible(rect) && self.requested.insert(format!("file {} {}", chat.id, msg.id)) {
                    self.act(&chat.account, Action::Download { chat: chat.id.clone(), id: msg.id.clone(), auto: true });
                }
                ui.painter().rect_filled(rect, 8.0, t.side.lerp_to_gamma(t.ink, 0.14));
                match self.preview(ui.ctx(), chat, msg) {
                    Ok(Some(texture)) => {
                        // Si ritaglia al centro, senza deformare.
                        let size = texture.resolution_vec2();
                        let part = vec2(size.min_elem() / size.x, size.min_elem() / size.y);
                        let uv = Rect::from_center_size(pos2(0.5, 0.5), part);
                        egui::Image::new(&texture).uv(uv).corner_radius(8).paint_at(ui, rect);
                    }
                    other => {
                        let glyph = if !photo { icon::PLAY } else if other.is_err() { icon::IMAGE_BROKEN } else { icon::IMAGE };
                        ui.painter().text(rect.center(), Align2::CENTER_CENTER, glyph, FontId::proportional(24.0), t.soft);
                    }
                }
                if !photo {
                    ui.painter().circle_filled(rect.center(), 15.0, egui::Color32::from_black_alpha(150));
                    ui.painter().text(rect.center(), Align2::CENTER_CENTER, icon::PLAY, FontId::proportional(15.0), egui::Color32::WHITE);
                }
                // Nei gruppi si vede chi l'ha mandata.
                if chat.is_group() {
                    let face = Rect::from_min_size(rect.left_bottom() + vec2(5.0, -27.0), vec2(22.0, 22.0));
                    ui.painter().circle_filled(face.center(), 12.5, t.page);
                    let name = if msg.from_me { t!("Tu", "You") } else { &msg.sender_name };
                    self.face(ui, face, &chat.account, &msg.sender, name);
                }
                if response.has_focus() || response.hovered() {
                    ui.painter().rect_stroke(rect, 8.0, egui::Stroke::new(2.0, t.ink), egui::StrokeKind::Inside);
                }
                let who = match (msg.from_me, msg.sender_name.is_empty()) {
                    (true, _) => " tua".to_string(),
                    (_, false) if chat.is_group() => tf!(" di {}", " from {}", msg.sender_name),
                    _ => String::new(),
                };
                let name = format!("{}{who}, {}", msg.kind.label(), local(msg.ts, "%d/%m/%Y"));
                response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &name));
                response.context_menu(|ui| {
                    if ui.button(t!("Salva in Download", "Save to Downloads")).clicked() {
                        self.save(&chat.account, &chat.id, &chat.title, msg);
                        ui.close();
                    }
                });
                if response.on_hover_text(name).clicked() {
                    match (here, photo) {
                        (false, _) => self.act(&chat.account, download),
                        (_, true) => self.photo = Some(msg.file.clone()),
                        _ if crate::film::is_film(&msg.file) => self.photo = Some(msg.file.clone()),
                        _ => open_file(std::path::Path::new(&msg.file)),
                    }
                }
            }
        }
    }
}

fn tile_side(width: f32) -> f32 {
    ((width - 8.0) / 3.0).floor()
}

/// Titolo di una sezione, con un'eventuale azione a destra.
fn section(ui: &mut Ui, title: &str, action: Option<&str>) -> bool {
    let t = Theme::of(ui);
    ui.add_space(10.0);
    ui.horizontal(|ui| {
        ui.add_space(4.0);
        let reserved = if action.is_some() { 96.0 } else { 0.0 };
        let width = (ui.available_width() - reserved).max(40.0);
        let mut job = egui::text::LayoutJob::simple_singleline(title.into(), bold_font(13.5), t.soft);
        job.wrap = egui::text::TextWrapping::truncate_at_width(width);
        ui.label(job);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| action.is_some_and(|a| link(ui, a))).inner
    })
    .inner
}

fn card<R>(ui: &mut Ui, content: impl FnOnce(&mut Ui) -> R) -> R {
    let fill = Theme::of(ui).wash(false);
    Frame::new().fill(fill).corner_radius(14).inner_margin(Margin::symmetric(12, 10)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        content(ui)
    })
    .inner
}

fn highlight(ui: &Ui, rect: Rect, response: &Response, t: &Theme) {
    if response.hovered() || response.has_focus() {
        ui.painter().rect_filled(rect.expand2(vec2(6.0, 0.0)), 8.0, t.wash(true));
    }
}

fn link(ui: &mut Ui, text: &str) -> bool {
    let color = Theme::of(ui).accent();
    ui.add(egui::Button::new(bold(text, 13.0).color(color)).frame(false)).on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
}

fn round(ui: &mut Ui, glyph: &str, name: &str) -> Response {
    let t = Theme::of(ui);
    let (rect, response) = ui.allocate_exact_size(vec2(46.0, 46.0), Sense::click());
    let fill = t.wash(response.hovered() || response.has_focus());
    ui.painter().circle_filled(rect.center(), 23.0, fill);
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, glyph, FontId::proportional(20.0), t.ink);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, name));
    response.on_hover_text(name)
}

fn toggle_button(ui: &mut Ui, glyph: &str, name: &str, on: bool) -> bool {
    let t = Theme::of(ui);
    let (rect, response) = ui.allocate_exact_size(vec2(32.0, 32.0), Sense::click());
    if on || response.hovered() || response.has_focus() {
        ui.painter().rect_filled(rect, 9.0, t.wash(on));
    }
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, glyph, FontId::proportional(18.0), t.ink);
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, on, name));
    response.on_hover_text(name).clicked()
}
