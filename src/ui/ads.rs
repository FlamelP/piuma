//! I messaggi sponsorizzati ufficiali di Telegram: chi mostra i suoi canali deve mostrarli, con le sue regole.
//! https://core.telegram.org/api/sponsored-messages

use std::time::Instant;

use eframe::egui::{self, Align, Color32, FontId, Frame, Layout, Margin, Rect, RichText, Sense, Ui, pos2, vec2};
use egui_phosphor::regular as icon;

use super::theme::{Theme, bold, bold_font, icon_button};
use super::{App, chat::paint_cropped};
use crate::actions::Action;
use crate::hub::{Ad, FilmAds};
use crate::store::{ChatRow, Network};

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

/// A che punto sono gli annunci sopra un video. Il tempo scorre solo mentre il video va.
#[derive(Default)]
pub(super) struct Turn {
    index: usize,
    clock: f64,
    /// Quello a schermo ora.
    shown: Option<Vec<u8>>,
    /// Il primo aspetta un tempo suo.
    started: bool,
    last: Option<Instant>,
}

impl Turn {
    fn advance<'a>(&mut self, step: f64, film: &'a FilmAds) -> Option<&'a Ad> {
        self.clock += step;
        let ad = film.ads.get(self.index);
        if let Some(id) = &self.shown {
            match ad {
                Some(ad) if &ad.id == id && (ad.lasts.1 <= 0.0 || self.clock < ad.lasts.1) => return Some(ad),
                Some(ad) if &ad.id == id => self.hide(),
                // Segnalato: al suo posto c'è già il successivo, che aspetta il suo turno.
                _ => (self.shown, self.clock) = (None, 0.0),
            }
            return None;
        }
        let wait = if self.started { film.between } else { film.start };
        let ad = ad.filter(|_| self.clock >= wait)?;
        (self.shown, self.started, self.clock) = (Some(ad.id.clone()), true, 0.0);
        Some(ad)
    }

    fn hide(&mut self) {
        self.index += 1;
        (self.shown, self.clock) = (None, 0.0);
    }
}

impl App {
    /// Un video di un canale aperto a tutta finestra: si chiedono i suoi annunci.
    pub(super) fn film_opened(&mut self, path: &str) {
        (self.turn, self.film_chat, self.ad_ask) = (Turn::default(), None, false);
        let Some(chat) = self.open.as_ref().filter(|c| c.network == Network::Telegram && c.is_channel() && self.once.is_none()) else { return };
        let (account, chat) = (chat.account.clone(), chat.id.clone());
        let Some(id) = self.messages.iter().chain(self.shelves.values().flat_map(|s| &s.2)).find(|m| m.file == path).map(|m| m.id.clone()) else { return };
        self.hub.update_live(&account, &chat, |live| live.film = FilmAds::default());
        self.film_chat = Some((account.clone(), chat.clone()));
        self.act(&account, Action::FilmAds { chat, id });
    }

    /// Il riquadro sopra il video. Si chiude a mano dopo i secondi decisi da Telegram, o sparisce da solo.
    pub(super) fn film_ad(&mut self, ui: &mut Ui) {
        let Some((account, chat)) = self.film_chat.clone() else { return };
        let playing = self.film.as_ref().is_some_and(|f| f.playing);
        let now = Instant::now();
        // Se la finestra era nascosta l'annuncio non si vedeva: quel tempo non conta.
        let step = self.turn.last.replace(now).filter(|_| playing).map_or(0.0, |last| (now - last).as_secs_f64().min(0.5));
        let film = self.hub.live(&account, &chat).film;
        let Some(ad) = self.turn.advance(step, &film) else { return };
        let left = (ad.lasts.0 - self.turn.clock).ceil();
        let mut hide = false;
        let mut follow = false;
        let area = egui::Area::new(egui::Id::unique("annuncio-video")).order(egui::Order::Foreground).anchor(egui::Align2::LEFT_BOTTOM, [24.0, -76.0]);
        let shown = area.show(ui.ctx(), |ui| {
            let t = Theme::of(ui);
            Frame::new().fill(t.incoming).corner_radius(12).inner_margin(Margin::symmetric(14, 10)).show(ui, |ui| {
                ui.set_width((ui.ctx().content_rect().width() - 76.0).clamp(200.0, 340.0));
                ui.spacing_mut().item_spacing.y = 4.0;
                ui.horizontal(|ui| {
                    ui.label(RichText::new(label(ad)).size(12.5).color(t.soft));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if left > 0.0 {
                            let wait = tf!("Puoi chiuderlo tra {left}", "You can close it in {left}");
                            ui.label(RichText::new(wait).size(12.5).color(t.soft));
                        } else {
                            hide = icon_button(ui, icon::X, t!("Chiudi l'annuncio", "Close ad")).clicked();
                        }
                        let more = icon_button(ui, icon::DOTS_THREE, t!("Altro sull'annuncio", "More about this ad"));
                        egui::Popup::menu(&more).show(|ui| self.ad_menu(ui, &account, ad));
                    });
                });
                let title = egui::Label::new(bold(&ad.title, 14.5).color(tone(&t, ad.color))).wrap().sense(Sense::click());
                let title = ui.add(title).on_hover_cursor(egui::CursorIcon::PointingHand);
                let text = ui.add(egui::Label::new(RichText::new(&ad.text).size(14.0).color(t.ink)).wrap());
                if !ad.button.is_empty() {
                    ui.add_space(2.0);
                    follow = ui.button(&ad.button).clicked();
                }
                follow |= title.clicked();
                self.ad_seen(ui, &account, ad, title.rect.union(text.rect));
                self.ad_questions(ui, &account, ad);
            });
        });
        // Un clic sul video lo porterebbe davanti al riquadro.
        ui.ctx().move_to_top(shown.response.layer_id);
        if follow {
            // Il video si ferma, e con lui il tempo dell'annuncio.
            if let Some(film) = self.film.as_mut().filter(|f| f.playing) {
                film.toggle();
            }
            self.follow_ad(&account, ad, false);
        }
        if hide {
            self.ad_ask = false;
            self.turn.hide();
        }
    }

    fn follow_ad(&mut self, account: &str, ad: &Ad, media: bool) {
        self.act(account, Action::AdClick { id: ad.id.clone(), media });
        if trusted(&ad.url) {
            self.browse(&ad.url);
        } else {
            self.ad_ask = true;
        }
    }

    pub(super) fn ad_menu(&mut self, ui: &mut Ui, account: &str, ad: &Ad) {
        ui.set_max_width(280.0);
        if !ad.info.is_empty() {
            ui.menu_button(t!("Chi è lo sponsor", "Sponsor info"), |ui| {
                ui.set_max_width(280.0);
                ui.add(egui::Label::new(&ad.info).wrap().selectable(true));
            });
        }
        if ad.can_report && ui.button(t!("Segnala l'annuncio", "Report ad")).clicked() {
            self.act(account, Action::AdReport { id: ad.id.clone(), option: Vec::new() });
            ui.close();
        }
        if ad.info.is_empty() && !ad.can_report {
            ui.weak(t!("Annuncio scelto da Telegram, non da Piuma", "Ad chosen by Telegram, not by Piuma"));
        }
    }

    /// Conferma prima di uscire da Telegram, oppure il motivo di una segnalazione.
    pub(super) fn ad_questions(&mut self, ui: &mut Ui, account: &str, ad: &Ad) {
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
                    self.act(account, Action::AdReport { id: ad.id.clone(), option: option.clone() });
                }
            }
            if ui.button(t!("Annulla", "Cancel")).clicked() {
                self.hub.each_ad(account, |a| {
                    a.reasons = None;
                    true
                });
            }
        }
    }

    /// Conta la visualizzazione solo quando tutto il testo è sullo schermo, una volta per annuncio.
    pub(super) fn ad_seen(&mut self, ui: &Ui, account: &str, ad: &Ad, text: Rect) {
        if ui.clip_rect().contains_rect(text) && self.ads_seen.insert(ad.id.clone()) {
            self.act(account, Action::AdView { id: ad.id.clone() });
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
                    self.follow_ad(&chat.account, ad, false);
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
                            egui::Popup::menu(&more).show(|ui| self.ad_menu(ui, &chat.account, ad));
                        });
                    });
                    let title = egui::Label::new(bold(&ad.title, 14.5).color(tone(&t, ad.color))).wrap().sense(Sense::click());
                    if ui.add(title).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        self.follow_ad(&chat.account, ad, false);
                    }
                    let text = ui.add(egui::Label::new(RichText::new(&ad.text).size(14.5).color(t.ink)).wrap());
                    self.ad_seen(ui, &chat.account, ad, top.response.rect.union(text.rect));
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
                                self.follow_ad(&chat.account, ad, true);
                            }
                        }
                    }
                    let button = egui::Button::new(bold(&ad.button, 13.5)).corner_radius(10).min_size(vec2(width, 34.0));
                    if ui.add(button).clicked() {
                        self.follow_ad(&chat.account, ad, false);
                    }
                    self.ad_questions(ui, &chat.account, ad);
                });
            });
            response.response.context_menu(|ui| self.ad_menu(ui, &chat.account, ad));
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
                        egui::Popup::menu(&more).show(|ui| self.ad_menu(ui, &chat.account, ad));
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
                        self.ad_seen(ui, &chat.account, ad, rect);
                        if response.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                            self.follow_ad(&chat.account, ad, false);
                        }
                    });
                });
                self.ad_questions(ui, &chat.account, ad);
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// L'esempio della documentazione di Telegram: 5 secondi prima del primo, 10 tra uno e l'altro.
    #[test]
    fn gli_annunci_sui_video_rispettano_i_tempi() {
        let ad = |id| Ad { id: vec![id], lasts: (5.0, 10.0), ..Default::default() };
        let film = FilmAds { start: 5.0, between: 10.0, ads: vec![ad(1), ad(2)] };
        let mut turn = Turn::default();
        let mut run = |seconds: i32, film: &FilmAds| (0..seconds).map(|_| turn.advance(1.0, film).map_or(0, |ad| ad.id[0])).collect::<Vec<_>>();
        assert_eq!(run(4, &film), [0; 4]);
        assert_eq!(run(10, &film), [1; 10]);
        assert_eq!(run(10, &film), [0; 10]);
        assert_eq!(run(10, &film), [2; 10]);
        assert_eq!(run(30, &film), [0; 30]);
    }

    #[test]
    fn un_annuncio_segnalato_sparisce_e_il_prossimo_aspetta() {
        let ad = |id| Ad { id: vec![id], lasts: (5.0, 10.0), ..Default::default() };
        let mut film = FilmAds { start: 0.0, between: 3.0, ads: vec![ad(1), ad(2)] };
        let mut turn = Turn::default();
        assert!(turn.advance(1.0, &film).is_some());
        film.ads.remove(0);
        let after: Vec<_> = (0..5).map(|_| turn.advance(1.0, &film).map_or(0, |ad| ad.id[0])).collect();
        assert_eq!(after, [0, 0, 0, 2, 2]);
    }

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
