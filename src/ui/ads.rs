//! I messaggi sponsorizzati ufficiali di Telegram: chi mostra i suoi canali deve mostrarli, con le sue regole.
//! https://core.telegram.org/api/sponsored-messages

use eframe::egui::{self, Align, Color32, FontId, Frame, Layout, Margin, Rect, RichText, Sense, Ui, pos2, vec2};
use egui_phosphor::regular as icon;

use super::theme::{Theme, bold, bold_font, icon_button};
use super::{App, chat::paint_cropped};
use crate::actions::Action;
use crate::hub::Ad;
use crate::store::ChatRow;

/// I link di Telegram si aprono subito; per gli altri si chiede conferma.
pub(super) fn trusted(url: &str) -> bool {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#', '\\']).next().unwrap_or_default();
    let host = authority.rsplit('@').next().unwrap_or_default().split(':').next().unwrap_or_default().to_ascii_lowercase();
    ["telegram.org", "telegram.me", "telegram.dog", "t.me", "telegra.ph", "te.legra.ph", "graph.org", "fragment.com", "telesco.pe"]
        .iter()
        .any(|known| host == *known || host.strip_suffix(known).is_some_and(|start| start.ends_with('.')))
}

/// I sette colori con cui Telegram distingue chi scrive, leggibili sui due sfondi.
fn tone(t: &Theme, color: Option<i32>) -> Color32 {
    const LIGHT: [u32; 7] = [0xB3261E, 0x8F4500, 0x7A3DB8, 0x2B661D, 0x00626F, 0x1A5FB4, 0xA8256B];
    const DARK: [u32; 7] = [0xFF8A80, 0xFFB068, 0xC9A0FF, 0x8FD07F, 0x6FD3E0, 0x8AB8FF, 0xFF93C4];
    let table = if t.dark { DARK } else { LIGHT };
    color.and_then(|c| table.get(usize::try_from(c).ok()?)).map_or(t.ink, |c| Color32::from_rgb((c >> 16) as u8, (c >> 8) as u8, *c as u8))
}

fn label(ad: &Ad) -> &'static str {
    if ad.recommended { t!("Consigliato", "Recommended") } else { t!("Sponsorizzato", "Sponsored") }
}

impl App {
    fn follow_ad(&mut self, chat: &ChatRow, ad: &Ad, media: bool) {
        self.act(&chat.account, Action::AdClick { id: ad.id.clone(), media });
        if trusted(&ad.url) {
            self.browse(&ad.url);
        } else {
            self.ad_ask = true;
        }
    }

    fn ad_menu(&mut self, ui: &mut Ui, chat: &ChatRow, ad: &Ad) {
        ui.set_max_width(280.0);
        if !ad.info.is_empty() {
            ui.menu_button(t!("Chi è lo sponsor", "Sponsor info"), |ui| {
                ui.set_max_width(280.0);
                ui.add(egui::Label::new(&ad.info).wrap().selectable(true));
            });
        }
        if ad.can_report && ui.button(t!("Segnala l'annuncio", "Report ad")).clicked() {
            self.act(&chat.account, Action::AdReport { chat: chat.id.clone(), id: ad.id.clone(), option: Vec::new() });
            ui.close();
        }
        if ad.info.is_empty() && !ad.can_report {
            ui.weak(t!("Annuncio scelto da Telegram, non da Piuma", "Ad chosen by Telegram, not by Piuma"));
        }
    }

    /// Conferma prima di uscire da Telegram, oppure il motivo di una segnalazione.
    fn ad_questions(&mut self, ui: &mut Ui, chat: &ChatRow, ad: &Ad) {
        if self.ad_ask {
            ui.add_space(4.0);
            ui.add(egui::Label::new(tf!("Aprire {} nel browser?", "Open {} in the browser?", ad.url)).wrap());
            ui.horizontal(|ui| {
                if ui.button(t!("Apri", "Open")).clicked() {
                    self.browse(&ad.url);
                    self.ad_ask = false;
                }
                if ui.button(t!("Annulla", "Cancel")).clicked() {
                    self.ad_ask = false;
                }
            });
        }
        if let Some((title, options)) = &ad.reasons {
            ui.add_space(4.0);
            ui.add(egui::Label::new(bold(title, 13.0)).wrap());
            for (text, option) in options {
                if ui.button(text).clicked() {
                    self.act(&chat.account, Action::AdReport { chat: chat.id.clone(), id: ad.id.clone(), option: option.clone() });
                }
            }
            if ui.button(t!("Annulla", "Cancel")).clicked() {
                self.hub.update_live(&chat.account, &chat.id, |live| live.ads.iter_mut().for_each(|a| a.reasons = None));
            }
        }
    }

    /// Conta la visualizzazione solo quando tutto il testo è sullo schermo, una volta per annuncio.
    fn ad_seen(&mut self, ui: &Ui, chat: &ChatRow, ad: &Ad, text: Rect) {
        if ui.clip_rect().contains_rect(text) && self.ads_seen.insert(ad.id.clone()) {
            self.act(&chat.account, Action::AdView { id: ad.id.clone() });
        }
    }

    /// Nei canali: sotto l'ultimo messaggio.
    pub(super) fn channel_ad(&mut self, ui: &mut Ui, chat: &ChatRow, ad: &Ad) {
        let t = Theme::of(ui);
        let width = (ui.available_width() - 90.0).clamp(180.0, 420.0);
        ui.add_space(18.0);
        ui.horizontal_top(|ui| {
            ui.add_space(8.0);
            if let Some(path) = &ad.portrait {
                let (rect, response) = ui.allocate_exact_size(vec2(30.0, 30.0), Sense::click());
                if let Ok(Some(texture)) = self.pictures.get(ui.ctx(), path, 120) {
                    paint_cropped(ui, &texture, rect, 15);
                }
                response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &ad.title));
                if response.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    self.follow_ad(chat, ad, false);
                }
            }
            let frame = Frame::new().fill(t.incoming).corner_radius(18).inner_margin(Margin::symmetric(13, 10));
            let response = frame.show(ui, |ui| {
                ui.set_width(width);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 5.0;
                    let top = ui.horizontal(|ui| {
                        ui.label(RichText::new(label(ad)).size(12.5).color(t.soft));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let more = icon_button(ui, icon::DOTS_THREE, t!("Altro sull'annuncio", "More about this ad"));
                            egui::Popup::menu(&more).show(|ui| self.ad_menu(ui, chat, ad));
                        });
                    });
                    let title = egui::Label::new(bold(&ad.title, 14.5).color(tone(&t, ad.color))).wrap().sense(Sense::click());
                    if ui.add(title).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        self.follow_ad(chat, ad, false);
                    }
                    let text = ui.add(egui::Label::new(RichText::new(&ad.text).size(14.5).color(t.ink)).wrap());
                    self.ad_seen(ui, chat, ad, top.response.rect.union(text.rect));
                    if let Some(path) = &ad.picture
                        && let Ok(Some(texture)) = self.pictures.get(ui.ctx(), path, 720)
                    {
                        let size = texture.resolution_vec2();
                        let (rect, response) = ui.allocate_exact_size(vec2(width, (width * size.y / size.x.max(1.0)).min(320.0)), Sense::click());
                        paint_cropped(ui, &texture, rect, 10);
                        if ad.video {
                            super::chat::badge(ui, rect, &response, icon::PLAY);
                        }
                        let name = if ad.video { t!("Guarda il video dell'annuncio", "Watch the ad's video") } else { ad.button.as_str() };
                        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, name));
                        if response.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                            if ad.video {
                                self.act(&chat.account, Action::AdClick { id: ad.id.clone(), media: true });
                                self.photo = Some(path.clone());
                            } else {
                                self.follow_ad(chat, ad, true);
                            }
                        }
                    }
                    let button = egui::Button::new(bold(&ad.button, 13.5)).corner_radius(10).min_size(vec2(width, 34.0));
                    if ui.add(button).clicked() {
                        self.follow_ad(chat, ad, false);
                    }
                    self.ad_questions(ui, chat, ad);
                });
            });
            response.response.context_menu(|ui| self.ad_menu(ui, chat, ad));
        });
        ui.add_space(12.0);
    }

    /// Nei bot: una barra sopra la conversazione.
    pub(super) fn bot_ad(&mut self, ui: &mut Ui, chat: &ChatRow, ad: &Ad) {
        let t = Theme::of(ui);
        Frame::new().inner_margin(Margin { left: 12, right: 12, top: 2, bottom: 6 }).show(ui, |ui| {
            Frame::new().fill(t.side).corner_radius(14).inner_margin(Margin::symmetric(12, 8)).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let more = icon_button(ui, icon::DOTS_THREE, t!("Altro sull'annuncio", "More about this ad"));
                        egui::Popup::menu(&more).show(|ui| self.ad_menu(ui, chat, ad));
                        if let Some(path) = &ad.portrait
                            && let Ok(Some(texture)) = self.pictures.get(ui.ctx(), path, 120)
                        {
                            let (rect, _) = ui.allocate_exact_size(vec2(36.0, 36.0), Sense::hover());
                            paint_cropped(ui, &texture, rect, 8);
                        }
                        let width = ui.available_width();
                        let mut job = egui::text::LayoutJob::default();
                        job.wrap.max_width = width;
                        let part = |font: FontId, color| egui::TextFormat { font_id: font, color, ..Default::default() };
                        let prefix = if ad.recommended { t!("Consigliato", "Recommended") } else { t!("Annuncio", "Ad") };
                        job.append(prefix, 0.0, part(bold_font(13.0), tone(&t, Some(5))));
                        job.append(&ad.title, 7.0, part(bold_font(13.0), tone(&t, ad.color)));
                        job.append(&format!("\n{}", ad.text), 0.0, part(FontId::proportional(13.0), t.ink));
                        let galley = ui.painter().layout_job(job);
                        let (rect, response) = ui.allocate_exact_size(vec2(width, galley.size().y), Sense::click());
                        ui.painter().galley(pos2(rect.left(), rect.top()), galley, t.ink);
                        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, format!("{prefix}: {} {}", ad.title, ad.text)));
                        self.ad_seen(ui, chat, ad, rect);
                        if response.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                            self.follow_ad(chat, ad, false);
                        }
                    });
                });
                self.ad_questions(ui, chat, ad);
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn solo_i_link_di_telegram_si_aprono_senza_conferma() {
        for url in ["https://t.me/canale", "t.me/x?start=1", "https://www.telegram.org/", "https://TELEGRA.PH/a", "https://te.legra.ph", "https://fragment.com:443/"] {
            assert!(trusted(url), "{url}");
        }
        for url in ["https://example.com/t.me", "https://not.me", "https://faket.me/x", "https://t.me@example.com/", "https://t.me.example.com", "https://example.com\\@t.me/", ""] {
            assert!(!trusted(url), "{url}");
        }
    }
}
