//! La scelta di microfono, altoparlanti e fotocamera, e il permesso di usarli.

use std::time::{Duration, Instant};

use eframe::egui::{self, RichText, Ui};

use super::App;
use super::theme::{Theme, bold};
use crate::actions::Action;
use crate::devices::{self, Device, Kind};
use crate::permission::{self, Blocked, State};

fn system() -> &'static str {
    t!("Quello del sistema", "Same as the system")
}

/// Le voci da mostrare: quelle collegate, più quella scelta se in questo momento manca.
fn options(kind: Kind) -> Vec<(Option<Device>, String)> {
    let mut out = vec![(None, system().to_string())];
    let found = devices::found(kind);
    let gone = devices::chosen(kind).filter(|c| !found.iter().any(|d| d.id == c.id));
    out.extend(found.into_iter().map(|d| (Some(d.clone()), d.name)));
    if let Some(gone) = gone {
        let name = tf!("{} (non collegato)", "{} (not connected)", gone.name);
        out.push((Some(gone), name));
    }
    out
}

fn same(a: &Option<Device>, b: &Option<Device>) -> bool {
    a.as_ref().map(|d| &d.id) == b.as_ref().map(|d| &d.id)
}

impl App {
    /// Aggiorna l'elenco mentre lo si guarda, così ciò che si collega compare.
    fn look_for_devices(&mut self, ui: &Ui) {
        const EVERY: Duration = Duration::from_secs(4);
        if self.demo {
            return;
        }
        if self.devices_seen.is_none_or(|seen| seen.elapsed() > EVERY) {
            self.devices_seen = Some(Instant::now());
            let ctx = ui.ctx().clone();
            devices::refresh(move || ctx.request_repaint());
        }
        ui.ctx().request_repaint_after(EVERY);
    }

    fn pick_device(&mut self, kind: Kind, device: Option<Device>) {
        if let Err(e) = devices::choose(&self.hub.store, kind, device) {
            return self.fail(tf!("Scelta non salvata: {e:#}", "Choice not saved: {e:#}"));
        }
        let Some(call) = self.hub.calls.current() else { return };
        if kind != Kind::Camera {
            self.hub.calls.retune();
        } else if call.camera {
            self.act(&call.account, Action::OtherCamera);
        }
    }

    /// Nelle impostazioni: un menu per ciascuno.
    pub(super) fn device_menus(&mut self, ui: &mut Ui) {
        self.look_for_devices(ui);
        ui.label(bold(t!("Dispositivi", "Devices"), 15.0));
        for kind in Kind::ALL {
            let now = devices::chosen(kind);
            let options = options(kind);
            let shown = options.iter().find(|(d, _)| same(d, &now)).map_or(system(), |(_, name)| name);
            let mut picked = None;
            ui.horizontal(|ui| {
                let left = egui::Layout::left_to_right(egui::Align::Center);
                let label = ui.allocate_ui_with_layout(egui::vec2(110.0, 28.0), left, |ui| {
                    ui.set_min_width(110.0);
                    ui.label(kind.title())
                });
                let label = label.inner;
                let menu = egui::ComboBox::from_id_salt(kind.title()).width((ui.available_width() - 8.0).min(300.0)).truncate().selected_text(shown).show_ui(ui, |ui| {
                    for (device, name) in &options {
                        if ui.selectable_label(same(device, &now), name).clicked() {
                            picked = Some(device.clone());
                        }
                    }
                });
                menu.response.labelled_by(label.id);
            });
            if let Some(device) = picked.filter(|d| !same(d, &now)) {
                self.pick_device(kind, device);
            }
        }
        ui.weak(t!("Valgono per chiamate, vocali e dettato. Durante una chiamata si cambiano anche dalla sua finestra.", "Used for calls, voice messages and dictation. During a call you can also change them from its window."));
    }

    /// Nella finestra della chiamata: elenchi già aperti, perché un menu uscirebbe dai suoi bordi.
    pub(super) fn device_lists(&mut self, ui: &mut Ui, video: bool) {
        self.look_for_devices(ui);
        let t = Theme::of(ui);
        // La finestra prende la misura da quel che contiene: senza un minimo l'elenco resterebbe schiacciato.
        egui::ScrollArea::vertical().max_height(320.0).min_scrolled_height(320.0).show(ui, |ui| {
            ui.set_width(ui.available_width());
            for kind in Kind::ALL.into_iter().filter(|k| video || *k != Kind::Camera) {
                ui.add_space(6.0);
                ui.label(RichText::new(kind.title()).size(13.0).color(t.soft));
                let now = devices::chosen(kind);
                for (device, name) in options(kind) {
                    let on = same(&device, &now);
                    if ui.add(egui::Button::selectable(on, name).truncate()).clicked() && !on {
                        self.pick_device(kind, device);
                    }
                }
            }
        });
    }

    /// Vero se si può registrare subito. Altrimenti chiede il permesso, e la registrazione parte alla risposta.
    pub(super) fn microphone_allowed(&mut self) -> bool {
        match permission::state(Kind::Microphone) {
            State::Allowed => return true,
            State::Blocked => self.blocked = Some(Blocked(Kind::Microphone)),
            State::Unknown => self.asked_microphone = Some(permission::request(Kind::Microphone)),
        }
        false
    }

    /// La risposta alla domanda sul microfono, quando arriva.
    pub(super) fn microphone_answer(&mut self, ui: &Ui) {
        let Some(answer) = &self.asked_microphone else { return };
        match answer.try_recv() {
            Err(async_channel::TryRecvError::Empty) => return ui.ctx().request_repaint_after(Duration::from_millis(200)),
            // Dopo il sì a Piuma il sistema può ancora dire di no.
            _ if permission::state(Kind::Microphone) == State::Blocked => self.blocked = Some(Blocked(Kind::Microphone)),
            Ok(true) if self.open.is_some() => self.record(),
            Ok(true) => {}
            _ => self.fail(permission::refused(Kind::Microphone).into()),
        }
        self.asked_microphone = None;
    }

    /// La domanda di Piuma, dove il sistema non ne fa una sua.
    pub(super) fn question_card(&mut self, ui: &mut Ui) {
        let Some(kind) = permission::question() else { return };
        let camera = kind == Kind::Camera;
        let mut answer = None;
        let modal = egui::Modal::new(egui::Id::unique("domanda")).frame(super::theme::sheet(ui)).show(ui.ctx(), |ui| {
            ui.set_width(340.0);
            ui.label(bold(if camera { t!("Piuma può usare la fotocamera?", "Can Piuma use the camera?") } else { t!("Piuma può usare il microfono?", "Can Piuma use the microphone?") }, 16.0));
            ui.add_space(6.0);
            ui.label(if camera {
                t!("Serve per farti vedere nelle videochiamate. Si accende solo durante una videochiamata.", "It's needed so others can see you in video calls. It only turns on during a video call.")
            } else {
                t!("Serve per le chiamate, i vocali e la dettatura. Si accende solo mentre li usi.", "It's needed for calls, voice messages and dictation. It only turns on while you use them.")
            });
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                if super::theme::primary(ui, t!("Consenti", "Allow"), super::theme::COVERS[0].1, true) {
                    answer = Some(true);
                }
                if ui.button(t!("Non ora", "Not now")).clicked() {
                    answer = Some(false);
                }
            });
        });
        if let Some(yes) = answer.or(modal.should_close().then_some(false)) {
            permission::reply(yes);
        }
    }

    pub(super) fn blocked_card(&mut self, ui: &mut Ui) {
        let Some(blocked) = self.blocked else { return };
        let mut close = false;
        let modal = egui::Modal::new(egui::Id::unique("permesso")).frame(super::theme::sheet(ui)).show(ui.ctx(), |ui| {
            ui.set_width(340.0);
            ui.label(bold(&blocked.to_string(), 16.0));
            ui.add_space(6.0);
            ui.label(blocked.advice());
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                if Blocked::has_settings() && ui.button(t!("Apri le impostazioni", "Open settings")).clicked() {
                    blocked.open_settings();
                    close = true;
                }
                close |= ui.button(t!("Chiudi", "Close")).clicked();
            });
        });
        if close || modal.should_close() {
            self.blocked = None;
        }
    }
}
