//! La ricerca in tutto Telegram, sotto le proprie chat. Parte solo se la si chiede: quello che si scrive va ai suoi server.
//! https://core.telegram.org/api/sponsored-messages#getting-sponsored-search-results

use std::time::{Duration, Instant};

use eframe::egui::{self, FontId, Id, Rect, RichText, ScrollArea, Sense, Ui, pos2, vec2};
use egui_phosphor::regular as icon;

use super::App;
use super::list::ROW;
use super::theme::{Theme, bold, bold_font, icon_button, line};
use crate::actions::Action;
use crate::hub::{Hit, Status};
use crate::store::{ChatRow, Network, Section, role};

/// Telegram non risponde a parole più corte.
const SHORTEST: usize = 3;
/// Quanto si aspetta che chi scrive abbia finito.
const PAUSE: Duration = Duration::from_millis(500);

fn thousands(n: i32) -> String {
    let digits = n.max(0).to_string();
    let mark = if crate::lang::english() { ',' } else { '.' };
    let mut out = String::new();
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(mark);
        }
        out.push(digit);
    }
    out
}

fn about(hit: &Hit) -> String {
    let what = match (hit.role, hit.people) {
        (role::TELEGRAM_CHANNEL, Some(n)) => tf!("{} iscritti", "{} subscribers", thousands(n)),
        (role::TELEGRAM_CHANNEL, None) => t!("canale", "channel").into(),
        (role::TELEGRAM_GROUP, Some(n)) => tf!("{} membri", "{} members", thousands(n)),
        (role::TELEGRAM_GROUP, None) => t!("gruppo", "group").into(),
        (role::TELEGRAM_BOT, _) => "bot".into(),
        _ => String::new(),
    };
    // L'etichetta sta davanti a tutto: è la prima cosa da sapere, e non ruba spazio al nome.
    let paid = if hit.ad.is_some() { t!("Sponsorizzato", "Sponsored").to_string() } else { String::new() };
    let handle = if hit.handle.is_empty() { String::new() } else { format!("@{}", hit.handle) };
    [paid, handle, what].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(", ")
}

impl App {
    /// Un account solo, o gli stessi risultati comparirebbero due volte.
    fn wide_account(&self) -> Option<String> {
        let online = |id: &str| matches!(self.hub.status(id), Some(Status::Online | Status::Syncing(_)));
        let mut mine = self.accounts.iter().filter(|a| a.network == Network::Telegram && online(&a.id));
        if let Some(filter) = &self.filter {
            return mine.find(|a| &a.id == filter).map(|a| a.id.clone());
        }
        let open = self.open.as_ref().map(|c| &c.account);
        mine.clone().find(|a| Some(&a.id) == open).or_else(|| mine.next()).map(|a| a.id.clone())
    }

    pub(super) fn close_wide(&mut self) {
        self.wide = None;
        for account in &self.accounts {
            self.hub.look_for(&account.id, "");
        }
    }

    /// Nessuna delle proprie chat ha quel nome: resta la ricerca in tutto Telegram.
    pub(super) fn only_everywhere(&mut self, ui: &mut Ui) {
        let open = ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            self.all_telegram(ui)
        });
        let open = open.inner;
        if let Some(chat) = open {
            self.open_chat(chat);
        }
    }

    /// Restituisce la chat scelta, già pronta da aprire.
    pub(super) fn all_telegram(&mut self, ui: &mut Ui) -> Option<ChatRow> {
        let text = self.search.trim().trim_start_matches('@').to_string();
        if text.is_empty() || self.section != Section::Chats {
            return None;
        }
        let account = self.wide_account()?;
        let margin = egui::Margin { left: 14, right: 14, top: 10, bottom: 6 };
        let Some((typed, since)) = &mut self.wide else {
            egui::Frame::new().inner_margin(margin).show(ui, |ui| {
                let label = tf!("{}  Cerca “{text}” in tutto Telegram", "{}  Search all of Telegram for “{text}”", icon::GLOBE);
                if ui.add(egui::Button::new(label).truncate()).clicked() {
                    // Chiesta con un clic, parte subito.
                    self.wide = Some((text.clone(), Instant::now().checked_sub(PAUSE).unwrap_or_else(Instant::now)));
                }
            });
            return None;
        };
        if *typed != text {
            (*typed, *since) = (text.clone(), Instant::now());
        }
        let found = self.hub.found(&account);
        let long = text.chars().count() >= SHORTEST;
        if long && found.query != text {
            match PAUSE.checked_sub(since.elapsed()).filter(|left| !left.is_zero()) {
                Some(left) => ui.ctx().request_repaint_after(left),
                None => {
                    self.hub.look_for(&account, &text);
                    self.act(&account, Action::Find { text: text.clone() });
                }
            }
        }
        let t = Theme::of(ui);
        let several = self.accounts.iter().filter(|a| a.network == Network::Telegram).count() > 1;
        let known: Vec<_> = self.chats.iter().filter(|c| c.account == account).map(|c| c.id.clone()).collect();
        let hits: Vec<Hit> = found.hits.into_iter().filter(|h| h.ad.is_some() || !known.contains(&h.id)).collect();
        let ready = found.done && found.query == text;
        egui::Frame::new().inner_margin(margin).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 4.0;
            let title = if several { tf!("Tutto Telegram, da {}", "All of Telegram, from {}", self.label(&account)) } else { t!("Tutto Telegram", "All of Telegram").into() };
            ui.label(bold(title, 13.5).color(t.ink));
            let note = match &found.error {
                _ if !long => Some(t!("Scrivi almeno tre lettere.", "Type at least three letters.").to_string()),
                Some(error) if ready => Some(error.clone()),
                _ if ready && hits.is_empty() => Some(t!("Nessun altro risultato.", "No other results.").into()),
                _ if !ready && hits.is_empty() => Some(t!("Cerco…", "Searching…").into()),
                _ => None,
            };
            if let Some(note) = note {
                ui.add(egui::Label::new(RichText::new(note).size(13.0).color(t.soft)).wrap());
            }
        });
        if !long {
            return None;
        }
        let mut chosen = None;
        for hit in &hits {
            if self.hit_row(ui, &account, hit) {
                chosen = Some(hit);
            }
        }
        let hit = chosen?;
        if let Some(ad) = &hit.ad {
            self.act(&account, Action::AdClick { id: ad.id.clone(), media: false });
        }
        if let Err(e) = self.hub.store.visit(&account, &hit.id, &hit.title, hit.role) {
            self.fail(tf!("Chat non aperta: {e}", "Couldn't open the chat: {e}"));
        }
        self.hub.store.chat(&account, &hit.id)
    }

    fn hit_row(&mut self, ui: &mut Ui, account: &str, hit: &Hit) -> bool {
        let t = Theme::of(ui);
        let (space, _) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::hover());
        if !ui.is_rect_visible(space) {
            return false;
        }
        let rect = Rect::from_min_max(pos2(space.left() + 8.0, space.top()), pos2(space.right() - 8.0, space.bottom()));
        let response = ui.interact(rect, Id::unique(("trovata", account, &hit.id, hit.ad.is_some())), Sense::click());
        if response.hovered() || response.has_focus() {
            ui.painter().rect_filled(rect.shrink(1.0), 10.0, t.wash(false));
        }
        let circle = Rect::from_min_size(rect.min + vec2(6.0, 8.0), vec2(44.0, 44.0));
        self.portrait(ui, circle, account, &hit.id, &hit.title);
        let left = circle.right() + 11.0;
        let mut right = rect.right() - 8.0;
        let top = rect.top() + 11.0;
        if let Some(ad) = &hit.ad {
            let corner = Rect::from_min_size(pos2(right - 26.0, rect.center().y - 14.0), vec2(28.0, 28.0));
            let mut tools = ui.new_child(egui::UiBuilder::new().max_rect(corner));
            let more = icon_button(&mut tools, icon::DOTS_THREE, t!("Altro sull'annuncio", "More about this ad"));
            egui::Popup::menu(&more).show(|ui| self.ad_menu(ui, account, ad));
            right = corner.left() - 6.0;
            self.ad_seen(ui, account, ad, rect);
        }
        line(ui, &hit.title, pos2(left, top), right, bold_font(14.0), t.ink);
        line(ui, &about(hit), pos2(left, top + 20.0), right, FontId::proportional(13.0), t.soft);
        let name = if hit.ad.is_some() { tf!("{}, sponsorizzato", "{}, sponsored", hit.title) } else { hit.title.clone() };
        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &name));
        if let Some(ad) = hit.ad.as_ref().filter(|ad| ad.reasons.is_some()) {
            egui::Frame::new().inner_margin(egui::Margin::symmetric(14, 6)).show(ui, |ui| self.ad_questions(ui, account, ad));
        }
        response.clicked()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn i_numeri_grandi_si_leggono() {
        let plain = |n| thousands(n).replace([',', '.'], " ");
        assert_eq!((plain(7), plain(950), plain(12_400), plain(1_234_567)), ("7".into(), "950".into(), "12 400".into(), "1 234 567".into()));
    }
}
