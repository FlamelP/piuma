//! Accesso e impostazioni degli account, e stati di WhatsApp.

use eframe::egui::{self, Color32, Frame, Margin, Rect, RichText, ScrollArea, Sense, TextEdit, Ui, vec2};
use egui_phosphor::regular as icon;

use super::theme::{COVERS, Theme, bold, check, primary};
use super::{App, View, day, local};
use crate::actions::Action;
use crate::hub::Status;
use crate::store::{Account, Kind, Network, STATUS_CHAT};
use crate::telegram::Command;
use crate::update::{self, State};

fn page(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
        Frame::new().inner_margin(Margin::symmetric(32, 28)).show(ui, |ui| {
            ui.set_max_width(460.0);
            // I campi si staccano dalla pagina bianca.
            let t = Theme::of(ui);
            ui.visuals_mut().extreme_bg_color = t.incoming;
            ui.spacing_mut().item_spacing.y = 9.0;
            add(ui);
        });
    });
}

fn tab(ui: &mut Ui, name: &str, account: Option<(Color32, Network)>, on: bool) -> bool {
    let t = Theme::of(ui);
    let ink = if on { t.ink } else { t.soft };
    let text = ui.painter().layout_no_wrap(name.into(), egui::FontId::proportional(14.0), ink);
    let badge = if account.is_some() { 26.0 } else { 0.0 };
    let (rect, response) = ui.allocate_exact_size(vec2(text.size().x + badge + 24.0, 34.0), Sense::click());
    if on || response.hovered() {
        ui.painter().rect_filled(rect, 8.0, if on { t.incoming } else { t.incoming.gamma_multiply(0.5) });
    }
    if response.has_focus() {
        ui.painter().rect_stroke(rect, 8.0, egui::Stroke::new(2.0, t.ink), egui::StrokeKind::Inside);
    }
    let left = rect.left_center() + vec2(12.0, 0.0);
    if let Some((cover, network)) = account {
        super::theme::tile(ui.painter(), Rect::from_center_size(left + vec2(9.0, 0.0), vec2(18.0, 18.0)), cover, network);
    }
    ui.painter().galley(left + vec2(badge, -text.size().y / 2.0), text, ink);
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::Tab, true, on, name));
    response.clicked()
}

impl App {
    pub(super) fn account(&mut self, ui: &mut Ui, id: &str) {
        let Some(account) = self.accounts.iter().find(|a| a.id == id).cloned() else {
            self.view = View::Chat;
            return;
        };
        page(ui, |ui| {
            self.tabs(ui);
            match self.hub.status(id) {
                Some(Status::Online | Status::Syncing(_)) => self.preferences(ui, &account),
                status => {
                    self.sign_in(ui, &account, status);
                    ui.add_space(20.0);
                    self.cover_picker(ui, &account);
                    self.removal(ui, &account);
                }
            }
        });
    }

    /// Cambia scheda: quello che era a metà in un'altra non deve finire su questa.
    pub(super) fn settings_tab(&mut self, view: View) {
        if self.view != view {
            self.form.name.clear();
            self.form.search.clear();
            self.form.confirm = None;
        }
        self.view = view;
        self.panel = None;
    }

    /// Una scheda per ciò che vale ovunque, poi una per ogni account.
    fn tabs(&mut self, ui: &mut Ui) {
        ui.label(bold(t!("Impostazioni", "Settings"), 22.0));
        let mut chosen = None;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
            if tab(ui, t!("Generali", "General"), None, self.view == View::General) {
                chosen = Some(View::General);
            }
            for account in &self.accounts {
                let view = View::Account(account.id.clone());
                if tab(ui, &account.label, Some((self.cover(&account.id), account.network)), self.view == view) {
                    chosen = Some(view);
                }
            }
        });
        ui.add_space(10.0);
        if let Some(view) = chosen {
            self.settings_tab(view);
        }
    }

    pub(super) fn general(&mut self, ui: &mut Ui) {
        page(ui, |ui| {
            self.tabs(ui);
            ui.label(bold(t!("Lingua", "Language"), 16.0));
            let choice = self.hub.store.setting(crate::lang::SETTING).unwrap_or_default();
            ui.horizontal(|ui| {
                for (code, name) in [("", t!("Come il Mac", "Same as the Mac")), ("it", "Italiano"), ("en", "English")] {
                    if ui.selectable_label(choice == code, name).clicked() && choice != code {
                        if let Err(e) = self.hub.store.set_setting(crate::lang::SETTING, code) {
                            self.fail(tf!("Scelta non salvata: {e}", "Choice not saved: {e}"));
                        }
                        crate::lang::apply(Some(code));
                        crate::notify::relabel();
                        self.hub.changed();
                    }
                }
            });
            self.updates(ui);
            ui.add_space(14.0);
            ui.label(bold(t!("Sfondo delle chat", "Chat wallpaper"), 16.0));
            self.wall_picker(ui, super::wall::EVERYWHERE);
            ui.weak(t!("Per una sola chat si cambia dalle sue informazioni.", "To change it for a single chat, open that chat's info."));
            self.everywhere(ui);
        });
    }

    fn updates(&mut self, ui: &mut Ui) {
        ui.add_space(14.0);
        ui.label(bold(t!("Aggiornamenti", "Updates"), 16.0));
        let state = self.hub.update.state();
        if !self.update_step(ui, &state) {
            ui.label(match &state {
                State::Checking => t!("Controllo se c'è una versione nuova…", "Checking for a new version…").into(),
                State::Latest => tf!("Hai la {}, l'ultima versione.", "You have {}, the latest version.", update::CURRENT),
                _ => tf!("Hai la versione {}.", "You have version {}.", update::CURRENT),
            });
            if ui.add_enabled(state != State::Checking, egui::Button::new(t!("Cerca adesso", "Check now"))).clicked() {
                update::check(&self.hub, true);
            }
        }
        self.switch(ui, update::SETTING, true, t!("Cerca da sola le versioni nuove", "Check for new versions automatically"), t!("Lo chiede a GitHub due volte al giorno. Prima di installare aspetta il tuo sì.", "It asks GitHub twice a day. It waits for your yes before installing."));
    }

    /// La versione nuova, dal pulsante alla fine dell'installazione. Falso se non c'è niente da mostrare.
    pub(super) fn update_step(&mut self, ui: &mut Ui, state: &State) -> bool {
        let megabytes = |bytes: u64| bytes / 1_000_000;
        match state {
            State::Ready(release) => {
                ui.label(tf!("È uscita Piuma {}.", "Piuma {} is out.", release.version));
                let calling = self.hub.calls.current().is_some();
                if calling {
                    ui.weak(t!("Potrai installarla quando finisce la chiamata.", "You can install it when the call ends."));
                }
                ui.horizontal(|ui| {
                    if release.installable() {
                        let text = tf!("Aggiorna ({} MB)", "Update ({} MB)", megabytes(release.size));
                        if primary(ui, &text, super::COVERS[0].1, !calling) && !self.demo {
                            update::run(&self.hub, release.clone());
                        }
                    } else if ui.button(t!("Scaricala da GitHub", "Download it from GitHub")).clicked() {
                        crate::system::open_url(update::PAGE);
                    }
                    if self.view != View::General && ui.button(t!("Più tardi", "Later")).clicked() {
                        self.update_hidden = Some(release.version.clone());
                    }
                });
            }
            State::Downloading(release, got) => {
                ui.label(tf!("Scarico Piuma {}: {} di {} MB", "Downloading Piuma {}: {} of {} MB", release.version, megabytes(*got), megabytes(release.size)));
                ui.add(egui::ProgressBar::new(*got as f32 / release.size.max(1) as f32).desired_height(6.0));
            }
            State::Installing(release) => {
                ui.label(tf!("Installo Piuma {}. Tra poco si chiude e si riapre da sola.", "Installing Piuma {}. It will close and reopen by itself shortly.", release.version));
            }
            State::Failed(text) => {
                ui.label(RichText::new(tf!("Aggiornamento non riuscito: {text}", "Update failed: {text}")).color(Theme::of(ui).danger));
                ui.horizontal(|ui| {
                    if ui.button(t!("Riprova", "Try again")).clicked() {
                        update::check(&self.hub, true);
                    }
                    if ui.button(t!("Scaricala da GitHub", "Download it from GitHub")).clicked() {
                        crate::system::open_url(update::PAGE);
                    }
                    if self.view != View::General && ui.button(t!("Chiudi", "Close")).clicked() {
                        self.hub.update.set(State::Quiet);
                    }
                });
            }
            _ => return false,
        }
        true
    }

    fn sign_in(&mut self, ui: &mut Ui, account: &Account, status: Option<Status>) {
        let t = Theme::of(ui);
        let cover = self.cover(&account.id);
        match status {
            Some(Status::Qr(code)) => {
                ui.label(bold(tf!("Collega {}", "Connect {}", account.label), 22.0));
                let telegram = account.network == Network::Telegram;
                ui.label(if telegram {
                    t!("Sul telefono apri Telegram, vai in Impostazioni, Dispositivi, Collega dispositivo desktop. Poi inquadra questo codice.", "On your phone open Telegram, go to Settings, Devices, Link Desktop Device. Then scan this code.")
                } else {
                    t!("Sul telefono apri WhatsApp, vai in Impostazioni, Dispositivi collegati, Collega un dispositivo. Poi inquadra questo codice.", "On your phone open WhatsApp, go to Settings, Linked devices, Link a device. Then scan this code.")
                });
                ui.add_space(6.0);
                qr(ui, &code);
                ui.weak(t!("Il codice si rinnova da solo.", "The code renews itself."));
                if telegram
                    && ui.link(t!("Usa il numero di telefono", "Use your phone number")).clicked()
                    && let Some(sender) = self.links.get(&account.id).and_then(|l| l.commands.as_ref())
                {
                    let _ = sender.send(Command::UsePhone);
                }
            }
            Some(Status::NeedPhone) => self.ask(ui, account, t!("Numero di telefono", "Phone number"), t!("Con il prefisso, per esempio +39 333 1234567", "With the country code, for example +39 333 1234567"), false),
            Some(Status::NeedCode) => self.ask(ui, account, t!("Codice ricevuto da Telegram", "Code from Telegram"), t!("Arriva nell'app Telegram o per SMS", "It arrives in the Telegram app or by SMS"), false),
            Some(Status::NeedPassword(hint)) => {
                let hint = if hint.is_empty() { t!("La password della verifica in due passaggi", "Your two-step verification password").into() } else { tf!("Suggerimento: {hint}", "Hint: {hint}") };
                self.ask(ui, account, t!("Password di Telegram", "Telegram password"), &hint, true);
            }
            Some(Status::LoggedOut) => {
                ui.label(bold(tf!("{} è scollegato", "{} is disconnected", account.label), 22.0));
                ui.label(t!("L'hai scollegato dal telefono o da qui. Le chat già scaricate restano sul Mac.", "You disconnected it from your phone or from here. Chats already downloaded stay on this Mac."));
                if primary(ui, t!("Collega di nuovo", "Connect again"), cover, true) {
                    self.relink(account);
                }
            }
            Some(Status::Error(text)) => {
                ui.label(bold(tf!("{} non si collega", "{} can't connect", account.label), 22.0));
                ui.label(RichText::new(text).color(t.danger));
                if primary(ui, t!("Riprova", "Try again"), cover, true) {
                    self.start(account);
                }
                if account.network == Network::Telegram && ui.link(t!("Cambia la chiave di Telegram", "Change the Telegram key")).clicked() {
                    self.view = View::TelegramKeys;
                }
            }
            _ => {
                ui.label(bold(account.label.clone(), 22.0));
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(t!("Mi collego…", "Connecting…"));
                });
            }
        }
    }

    /// Le vecchie chiavi non valgono più: si tolgono e si riparte dal codice QR.
    fn relink(&mut self, account: &Account) {
        if let Some(old) = self.links.remove(&account.id) {
            old.task.abort();
        }
        self.forget_keys(&account.id);
        self.hub.set_status(&account.id, Status::Connecting);
        self.start(account);
    }

    fn forget_keys(&self, id: &str) {
        if self.demo {
            return;
        }
        for suffix in [".db", ".db-wal", ".db-shm", ".session.json"] {
            let _ = std::fs::remove_file(self.hub.dir.join(format!("{id}{suffix}")));
        }
    }

    fn ask(&mut self, ui: &mut Ui, account: &Account, title: &str, hint: &str, secret: bool) {
        ui.label(bold(title, 22.0));
        ui.label(hint);
        let field = ui.add(TextEdit::singleline(&mut self.answer).password(secret).desired_width(280.0));
        let enter = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        if primary(ui, t!("Continua", "Continue"), self.cover(&account.id), !self.answer.trim().is_empty()) || enter {
            let answer = std::mem::take(&mut self.answer);
            if let Some(sender) = self.links.get(&account.id).and_then(|l| l.commands.as_ref()) {
                let _ = sender.send(Command::Input(answer));
            }
        }
    }

    pub(super) fn telegram_keys(&mut self, ui: &mut Ui) {
        page(ui, |ui| {
            ui.label(bold(t!("Collega Telegram", "Connect Telegram"), 22.0));
            ui.label(t!("Piuma usa le API di Telegram e ne fa parte, ma non è un'app ufficiale.", "Piuma uses the Telegram API and is part of the Telegram ecosystem, but it isn't an official app."));
            ui.label(t!("Prima serve una chiave gratuita, solo la prima volta. Subito dopo compare il codice QR da inquadrare con il telefono.", "First you need a free key, just this once. Right after that you get the QR code to scan with your phone."));
            ui.label(t!("Per averla accedi alla pagina di Telegram, apri \"API development tools\", crea un'app con un nome qualsiasi e copia qui i due valori.", "To get it, sign in to Telegram's page, open \"API development tools\", create an app with any name and copy the two values here."));
            if ui.link(t!("Apri my.telegram.org", "Open my.telegram.org")).clicked() {
                self.browse("https://my.telegram.org");
            }
            ui.add(TextEdit::singleline(&mut self.api_id).hint_text("api_id").desired_width(280.0));
            ui.add(TextEdit::singleline(&mut self.api_hash).hint_text("api_hash").password(true).desired_width(280.0));
            let ready = self.api_id.trim().parse::<i32>().is_ok() && self.api_hash.trim().len() == 32;
            if primary(ui, t!("Mostra il codice QR", "Show the QR code"), COVERS[1].1, ready) {
                let saved = self.hub.store.set_setting("tg_api_id", self.api_id.trim());
                match saved.and_then(|()| self.hub.store.set_setting("tg_api_hash", self.api_hash.trim())) {
                    // Una chiave corretta serve all'account che non si collegava, non a uno nuovo.
                    Ok(()) => match self.accounts.iter().find(|a| a.network == Network::Telegram && matches!(self.hub.status(&a.id), Some(Status::Error(_)))).cloned() {
                        Some(account) => {
                            self.start(&account);
                            self.view = View::Account(account.id);
                        }
                        None => self.add(Network::Telegram),
                    },
                    Err(e) => self.fail(tf!("Chiave non salvata: {e}", "Key not saved: {e}")),
                }
            }
        });
    }

    fn cover_picker(&mut self, ui: &mut Ui, account: &Account) {
        let t = Theme::of(ui);
        ui.label(bold(t!("Colore", "Colour"), 14.0));
        let current = self.cover(&account.id);
        ui.horizontal(|ui| {
            for (index, (names, color)) in COVERS.iter().enumerate() {
                let name = t!(names.0, names.1);
                let (rect, response) = ui.allocate_exact_size(vec2(34.0, 42.0), Sense::click());
                let on = *color == current;
                if on || response.has_focus() || response.hovered() {
                    let stroke = egui::Stroke::new(2.0, if on { t.ink } else { t.soft });
                    ui.painter().rect_stroke(rect, 7.0, stroke, egui::StrokeKind::Inside);
                }
                ui.painter().rect_filled(rect.shrink(4.0), 4.0, *color);
                response.widget_info(|| egui::WidgetInfo::selected(egui::Role::RadioButton, true, on, name));
                if response.on_hover_text(name).clicked() {
                    let _ = self.hub.store.set_setting(&format!("cover:{}", account.id), &index.to_string());
                }
            }
        });
    }

    fn switch(&mut self, ui: &mut Ui, key: &str, default: bool, text: &str, note: &str) -> Option<bool> {
        let mut on = self.setting(key, default);
        let changed = check(ui, &mut on, text);
        if !note.is_empty() {
            ui.spacing_mut().interact_size.y = 0.0;
            ui.add_space(-8.0);
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                ui.add_space(super::theme::CHECK_INDENT);
                ui.add(egui::Label::new(RichText::new(note).size(12.5).color(Theme::of(ui).soft)).wrap());
            });
        }
        ui.spacing_mut().interact_size.y = 28.0;
        if !changed {
            return None;
        }
        if let Err(e) = self.hub.store.set_setting(key, if on { "1" } else { "0" }) {
            self.fail(tf!("Scelta non salvata: {e}", "Choice not saved: {e}"));
        }
        Some(on)
    }

    pub(super) fn show_online(&mut self, on: bool) {
        if let Err(e) = self.hub.store.set_setting("show_online", if on { "1" } else { "0" }) {
            return self.fail(tf!("Scelta non salvata: {e}", "Choice not saved: {e}"));
        }
        for account in self.accounts.clone().iter().filter(|a| a.network == Network::WhatsApp) {
            self.act(&account.id, Action::ShowOnline { on });
        }
    }

    fn preferences(&mut self, ui: &mut Ui, account: &Account) {
        if let Some(Status::Syncing(text)) = self.hub.status(&account.id) {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(text);
            });
        }
        ui.horizontal(|ui| {
            ui.label(t!("Nome in Piuma", "Name in Piuma"));
            if let Some(own) = self.accounts.iter_mut().find(|a| a.id == account.id)
                && ui.add(TextEdit::singleline(&mut own.label).char_limit(30).desired_width(200.0)).changed()
                && !own.label.trim().is_empty()
            {
                let _ = self.hub.store.rename_account(&account.id, own.label.trim());
            }
        });
        self.cover_picker(ui, account);

        if account.network == Network::WhatsApp {
            ui.add_space(14.0);
            ui.label(bold(t!("Il tuo profilo", "Your profile"), 16.0));
            let cover = self.cover(&account.id);
            ui.horizontal(|ui| {
                ui.add(TextEdit::singleline(&mut self.form.name).hint_text(t!("Nuovo nome", "New name")).char_limit(25).desired_width(260.0));
                if primary(ui, t!("Salva il nome", "Save name"), cover, !self.form.name.trim().is_empty()) {
                    let name = std::mem::take(&mut self.form.name).trim().to_string();
                    self.act(&account.id, Action::ProfileName { name });
                }
            });
            ui.horizontal(|ui| {
                ui.add(TextEdit::singleline(&mut self.form.search).hint_text(t!("Nuova frase info", "New about text")).char_limit(139).desired_width(260.0));
                if primary(ui, t!("Salva la frase", "Save about text"), cover, !self.form.search.trim().is_empty()) {
                    let text = std::mem::take(&mut self.form.search).trim().to_string();
                    self.act(&account.id, Action::ProfileAbout { text });
                }
            });
            if ui.button(t!("Cambia la foto del profilo", "Change profile photo")).clicked()
                && let Some(path) = rfd::FileDialog::new().add_filter(t!("Foto", "Photo"), &["jpg", "jpeg", "png", "webp"]).pick_file()
            {
                self.act(&account.id, Action::ProfilePhoto { path });
            }
        }

        self.removal(ui, account);
    }

    /// Ciò che vale per tutti gli account.
    fn everywhere(&mut self, ui: &mut Ui) {
        ui.add_space(14.0);
        ui.label(bold(t!("Privacy", "Privacy"), 16.0));
        self.switch(ui, "read_receipts", true, t!("Manda le conferme di lettura su WhatsApp", "Send read receipts on WhatsApp"), t!("Se le togli, sul telefono le chat restano da leggere.", "If you turn them off, chats stay unread on your phone."));
        let online = self.switch(ui, "show_online", false, t!("Mostrami in linea su WhatsApp mentre Piuma è aperta", "Show me online on WhatsApp while Piuma is open"), t!("Serve anche per vedere quando gli altri sono in linea e il loro ultimo accesso.", "Also needed to see when others are online and when they were last seen."));
        ui.weak(t!("Telegram non permette alle app di nasconderle: lì decidi chi ti vede in linea dalle sue impostazioni di privacy.", "Telegram doesn't let apps hide these: choose who sees you online in its privacy settings."));
        if let Some(on) = online {
            self.show_online(on);
        }
        self.switch(ui, "link_previews", true, t!("Mostra l'anteprima dei link", "Show link previews"), t!("Titolo e immagine si chiedono al sito del link.", "Title and image are requested from the link's site."));
        if self.setting("link_previews", true) {
            self.switch(ui, "link_previews_received", true, t!("Anche dei link che ricevi", "Also for links you receive"), t!("Il sito vede il tuo indirizzo di rete anche se non apri il link. Se la togli, resta solo per YouTube e Vimeo.", "The site sees your network address even if you don't open the link. If you turn this off, only YouTube and Vimeo keep it."));
        }
        ui.add_space(14.0);
        ui.label(bold(t!("Avvisi", "Alerts"), 16.0));
        self.switch(ui, "notifications", true, t!("Avvisami dei messaggi nuovi", "Alert me to new messages"), t!("Le chat silenziate e archiviate non avvisano mai.", "Muted and archived chats never alert you."));
        if self.setting("notifications", true) {
            if crate::notify::denied() {
                ui.label(t!("Il Mac blocca gli avvisi di Piuma: vanno consentiti nelle Impostazioni di Sistema.", "The Mac is blocking Piuma's alerts: allow them in System Settings."));
                if ui.button(t!("Apri le Impostazioni", "Open System Settings")).clicked() {
                    crate::notify::open_settings();
                }
            }
            self.switch(ui, "notify_reactions", true, t!("Avvisa anche delle reazioni ai miei messaggi", "Also alert me about reactions to my messages"), "");
            self.switch(ui, "notify_text", true, t!("Mostra il testo negli avvisi", "Show the text in alerts"), "");
            self.switch(ui, "notify_sound", true, t!("Fai un suono", "Play a sound"), "");
        }
        self.switch(ui, "dock_badge", true, t!("Mostra sull'icona quanti messaggi ho da leggere", "Show the number of unread messages on the icon"), "");
        ui.add_space(14.0);
        self.device_menus(ui);
        ui.add_space(14.0);
        ui.label(bold(t!("Foto e vocali", "Photos and voice messages"), 16.0));
        self.switch(ui, "auto_download", true, t!("Scarica da sole foto e vocali", "Download photos and voice messages automatically"), "");
        self.voice_and_ai(ui);
    }

    fn voice_and_ai(&mut self, ui: &mut Ui) {
        ui.add_space(14.0);
        ui.label(bold(t!("Trascrizione", "Transcription"), 16.0));
        if !crate::scribe::installed() {
            ui.label(t!("In questa copia di Piuma manca il programma whisper-cli. Le versioni scaricate da GitHub lo contengono già.", "This copy of Piuma is missing the whisper-cli program. The versions downloaded from GitHub already include it."));
        } else if crate::scribe::ready(&self.hub.dir) {
            ui.label(t!("Attiva. I vocali si trascrivono su questo computer e non escono da qui.", "On. Voice messages are transcribed on this computer and never leave it."));
        } else if let Some(done) = self.hub.scribe.downloading() {
            ui.label(tf!("Preparo la trascrizione: {done}%", "Setting up transcription: {done}%"));
            ui.add(egui::ProgressBar::new(done as f32 / 100.0).desired_width(260.0).desired_height(6.0));
        } else {
            ui.label(crate::scribe::pitch());
            if ui.button(t!("Attiva la trascrizione", "Turn on transcription")).clicked() {
                crate::scribe::fetch(self.hub.clone());
            }
        }
        ui.add_space(14.0);
        ui.label(bold(t!("Collegamento alle AI", "AI connection"), 16.0));
        self.switch(
            ui,
            crate::mcp::ENABLED,
            false,
            t!("Permetti a un'AI di leggere le chat WhatsApp e preparare bozze", "Let an AI read your WhatsApp chats and prepare drafts"),
            t!("Ciò che l'AI legge arriva al suo fornitore. Le bozze restano nel campo finché non le invii tu.", "What the AI reads reaches its provider. Drafts stay in the message field until you send them."),
        );
        if self.setting(crate::mcp::ENABLED, false) {
            self.switch(
                ui,
                crate::mcp::WRITES,
                false,
                t!("Permettile anche di inviare messaggi", "Also let it send messages"),
                t!("Può scrivere, reagire, modificare i tuoi messaggi e segnare le chat come lette. Un messaggio che ricevi può provare a ingannarla: fai in modo che ti chieda conferma prima di ogni invio.", "It can write, react, edit your messages and mark chats as read. A message you receive may try to trick it: have it ask you before every send."),
            );
        }
        if self.setting(crate::mcp::ENABLED, false)
            && let Ok(program) = std::env::current_exe()
        {
            ui.label(t!("Per Claude Code, copia il comando e incollalo nel Terminale. Per le altre app il programma da avviare è lo stesso, con --mcp.", "For Claude Code, copy the command and paste it into the Terminal. Other apps start the same program, with --mcp."));
            if ui.button(t!("Copia il comando", "Copy the command")).clicked() {
                ui.ctx().copy_text(format!("claude mcp add --scope user piuma -- '{}' --mcp", program.display()));
            }
        }
        self.programs(ui);
    }

    /// L'API locale: l'interruttore, la chiave e gli indirizzi richiamati a ogni evento.
    fn programs(&mut self, ui: &mut Ui) {
        use crate::api;
        let t = Theme::of(ui);
        ui.add_space(14.0);
        ui.label(bold(t!("API per altri programmi", "API for other programs"), 16.0));
        self.switch(
            ui,
            api::ENABLED,
            false,
            t!("Permetti ad altri programmi di leggere e inviare messaggi", "Let other programs read and send messages"),
            t!("Vale per tutti gli account. Risponde solo a questo computer e a chi ha la chiave.", "It covers every account. It only answers this computer, and only programs that have the key."),
        );
        if !self.setting(api::ENABLED, false) {
            return;
        }
        let store = self.hub.store.clone();
        let mut port = api::port(&store);
        ui.horizontal(|ui| {
            let name = ui.label(t!("Porta", "Port"));
            let field = ui.add(egui::DragValue::new(&mut port).range(1024..=65535).speed(0.2).update_while_editing(false)).labelled_by(name.id);
            if field.changed()
                && let Err(e) = api::set_port(&store, port)
            {
                self.fail(tf!("Scelta non salvata: {e}", "Choice not saved: {e}"));
            }
            ui.label(RichText::new(format!("http://127.0.0.1:{port}/v1")).color(t.soft));
        });
        if let Some(problem) = api::problem() {
            ui.label(RichText::new(problem).color(t.danger));
        }
        ui.horizontal(|ui| {
            if ui.button(t!("Copia la chiave", "Copy the key")).clicked() {
                match api::token(&store) {
                    Ok(key) => ui.ctx().copy_text(key),
                    Err(e) => self.fail(tf!("Chiave non creata: {e}", "Key not created: {e}")),
                }
            }
            if ui.button(t!("Cambia la chiave", "Change the key")).on_hover_text(t!("Quella di prima smette subito di valere", "The old one stops working right away")).clicked()
                && let Err(e) = api::new_token(&store)
            {
                self.fail(tf!("Chiave non creata: {e}", "Key not created: {e}"));
            }
            if ui.button(t!("Apri la guida", "Open the guide")).clicked() {
                self.browse("https://github.com/FlamelP/piuma/blob/main/docs/api.md");
            }
        });
        ui.label(t!("Indirizzi da chiamare quando succede qualcosa", "Addresses to call when something happens"));
        for hook in api::hooks(&store) {
            ui.horizontal_wrapped(|ui| {
                ui.label(hook.url.as_str());
                if ui.button(t!("Copia il segreto", "Copy the secret")).on_hover_text(t!("Serve a chi riceve per controllare la firma", "The receiver uses it to check the signature")).clicked() {
                    ui.ctx().copy_text(hook.secret.clone());
                }
                if ui.button(t!("Togli", "Remove")).clicked()
                    && let Err(e) = api::remove_hook(&store, &hook.id)
                {
                    self.fail(e.1);
                }
            });
            if !hook.error.is_empty() {
                ui.label(RichText::new(tf!("Non risponde, riprovo da sola: {}", "It isn't answering, Piuma will retry: {}", hook.error)).size(12.5).color(t.danger));
            }
        }
        ui.horizontal(|ui| {
            ui.add(TextEdit::singleline(&mut self.form.hook).hint_text("https://").desired_width(300.0));
            let ready = !self.form.hook.trim().is_empty();
            if ui.add_enabled(ready, egui::Button::new(t!("Aggiungi", "Add"))).clicked() {
                match api::add_hook(&store, &self.form.hook, &[]) {
                    Ok(_) => self.form.hook.clear(),
                    Err(e) => self.fail(e.1),
                }
            }
        });
        if self.shot.is_some() {
            ui.scroll_to_cursor(Some(egui::Align::BOTTOM));
        }
    }

    fn removal(&mut self, ui: &mut Ui, account: &Account) {
        let t = Theme::of(ui);
        ui.add_space(18.0);
        const ASK: &str = "togli account";
        if self.form.confirm != Some(ASK) {
            if ui.add(egui::Button::new(RichText::new(t!("Togli questo account", "Remove this account")).color(t.danger)).frame(false)).clicked() {
                self.form.confirm = Some(ASK);
            }
            return;
        }
        ui.label(tf!("Tolgo {} e cancello da questo computer le sue chat e i suoi file. Sul telefono non cambia nulla.", "This removes {} and deletes its chats and files from this computer. Nothing changes on your phone.", account.label));
        ui.horizontal(|ui| {
            let button = egui::Button::new(bold(t!("Togli l'account", "Remove account"), 13.0).color(Color32::WHITE)).fill(Color32::from_rgb(0xB4, 0x23, 0x18));
            if ui.add(button).clicked() {
                self.form.confirm = None;
                self.remove(account);
            }
            if ui.button(t!("Annulla", "Cancel")).clicked() {
                self.form.confirm = None;
            }
        });
    }

    fn remove(&mut self, account: &Account) {
        if !self.demo
            && let Some(link) = self.links.remove(&account.id)
        {
            if let Some(sender) = &link.actions {
                let _ = sender.send(Action::Logout);
            }
            // Lascia il tempo di avvisare WhatsApp prima di cancellare le chiavi.
            let (dir, id) = (self.hub.dir.clone(), account.id.clone());
            let media = self.hub.media_dir(&account.id).ok();
            self.runtime.spawn(async move {
                tokio::time::sleep(std::time::Duration::from_secs(4)).await;
                link.task.abort();
                for suffix in [".db", ".db-wal", ".db-shm", ".session.json"] {
                    let _ = std::fs::remove_file(dir.join(format!("{id}{suffix}")));
                }
                if let Some(media) = media {
                    let _ = std::fs::remove_dir_all(media);
                }
            });
        }
        if let Err(e) = self.hub.store.remove_account(&account.id) {
            self.fail(tf!("Account non tolto: {e}", "Account not removed: {e}"));
            return;
        }
        self.accounts.retain(|a| a.id != account.id);
        if self.open.as_ref().is_some_and(|c| c.account == account.id) {
            self.open = None;
            self.input.clear();
        }
        if self.filter.as_deref() == Some(&account.id) {
            self.filter = None;
        }
        self.view = View::Chat;
        self.hub.changed();
    }

    pub(super) fn statuses(&mut self, ui: &mut Ui, id: &str) {
        let t = Theme::of(ui);
        let id = id.to_string();
        let now = jiff::Timestamp::now().as_second();
        let statuses = self.hub.store.statuses(&id, now).unwrap_or_default();
        page(ui, |ui| {
            let cover = self.cover(&id);
            ui.label(bold(tf!("Stati su {}", "Status on {}", self.label(&id)), 22.0));
            ui.horizontal(|ui| {
                ui.add(TextEdit::singleline(&mut self.form.name).hint_text(t!("Scrivi uno stato", "Write a status")).char_limit(700).desired_width(240.0));
                if primary(ui, t!("Pubblica", "Post"), cover, !self.form.name.trim().is_empty()) {
                    let text = std::mem::take(&mut self.form.name).trim().to_string();
                    self.act(&id, Action::StatusText { text });
                }
                if ui.button(t!("Foto o video", "Photo or video")).clicked()
                    && let Some(path) =
                        rfd::FileDialog::new().add_filter(t!("Foto e video", "Photos and videos"), &["jpg", "jpeg", "png", "webp", "mp4", "mov"]).pick_file()
                {
                    let caption = std::mem::take(&mut self.form.name);
                    self.act(&id, Action::StatusFile { path, caption });
                }
            });
            ui.weak(t!("Lo vedono i tuoi contatti per 24 ore.", "Your contacts see it for 24 hours."));
            ui.add_space(12.0);
            if statuses.is_empty() {
                ui.label(t!("Nessuno stato nelle ultime 24 ore.", "No status updates in the last 24 hours."));
            }
            for msg in &statuses {
                ui.horizontal_top(|ui| {
                    let (rect, _) = ui.allocate_exact_size(vec2(36.0, 36.0), Sense::hover());
                    let name = if msg.from_me { t!("Tu", "You") } else { &msg.sender_name };
                    self.face(ui, rect, &id, &msg.sender, name);
                    ui.vertical(|ui| {
                        ui.horizontal(|ui| {
                            ui.label(bold(name, 14.0));
                            ui.label(RichText::new(format!("{} {}", day(msg.ts), local(msg.ts, "%H:%M"))).size(12.0).color(t.soft));
                        });
                        if !msg.text.is_empty() {
                            ui.add(egui::Label::new(&msg.text).wrap());
                        }
                        if msg.kind == Kind::Text {
                            return;
                        }
                        if msg.file.is_empty() {
                            if ui.button(tf!("{}  Scarica: {}", "{}  Download: {}", icon::DOWNLOAD_SIMPLE, msg.kind.label().to_lowercase())).clicked() {
                                self.act(&id, Action::Download { chat: STATUS_CHAT.into(), id: msg.id.clone(), auto: false });
                            }
                        } else if msg.kind != Kind::Image {
                            if ui.button(t!("Apri", "Open")).clicked() {
                                super::open_file(std::path::Path::new(&msg.file));
                            }
                        } else if let Ok(Some(texture)) = self.pictures.get(ui.ctx(), &msg.file, 720) {
                            let image = egui::Image::new(&texture).max_size(vec2(320.0, 320.0)).corner_radius(4).sense(Sense::click());
                            if ui.add(image).clicked() {
                                self.photo = Some(msg.file.clone());
                            }
                        }
                    });
                });
                ui.add_space(8.0);
            }
        });
    }
}

/// Sempre nero su bianco, altrimenti in tema scuro il telefono fatica a leggerlo.
fn qr(ui: &mut Ui, code: &str) {
    let Ok(code) = qrcode::QrCode::new(code.as_bytes()) else {
        ui.label(t!("Codice non leggibile: attendi il prossimo.", "Couldn't read the code: wait for the next one."));
        return;
    };
    let side = code.width();
    let cell = (280.0 / side as f32).floor().max(3.0);
    let (rect, _) = ui.allocate_exact_size(vec2(1.0, 1.0) * (cell * side as f32 + 32.0), Sense::hover());
    ui.painter().rect_filled(rect, 8.0, Color32::WHITE);
    for (index, color) in code.to_colors().into_iter().enumerate() {
        if color == qrcode::Color::Dark {
            let at = vec2((index % side) as f32, (index / side) as f32) * cell + vec2(16.0, 16.0);
            ui.painter().rect_filled(Rect::from_min_size(rect.min + at, vec2(cell, cell)), 0.0, Color32::BLACK);
        }
    }
}
