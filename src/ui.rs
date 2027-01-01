//! La finestra. Rilegge l'archivio solo quando cambia qualcosa.

mod ads;
mod call;
mod chat;
mod devices;
mod emoji;
mod format;
mod guide;
#[cfg_attr(target_os = "macos", path = "ui/emoji_mac.rs")]
#[cfg_attr(not(target_os = "macos"), path = "ui/emoji_altrove.rs")]
mod emoji_draw;
mod info;
mod list;
mod panel;
mod pictures;
mod settings;
pub mod text;
pub mod theme;
mod wall;
mod wide;

pub use chat::{address, editable};

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use egui_phosphor::regular as icon;
use eframe::egui::{self, Align2, Color32, CornerRadius, Frame, Key, KeyboardShortcut, Modifiers, Ui};
use jiff::{Timestamp, tz::TimeZone};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::actions::{self, Action};
use crate::giphy::Giphy;
use crate::audio::{self, Player, Recorder, Waves};
use crate::demo;
use crate::hub::{Hub, Live, Notice, Status, Vague};
use crate::store::{Account, ChatRow, Kind, Msg, Network, Reader, Section, Shelf};
use crate::telegram::{self, Command};
use crate::update;
use crate::film::Film;
use crate::scribe::Work;
use crate::permission::Blocked;
use crate::preview::Previews;
use crate::clip::Clip;
use crate::whatsapp::{self, LinkCard, Sticker};
use pictures::Pictures;
use theme::{COVERS, Theme};

const PAGE: usize = 80;

#[derive(Clone, Debug, Default, PartialEq)]
enum View {
    #[default]
    Chat,
    /// Stati di un account.
    Statuses(String),
    /// Impostazioni che valgono per tutti gli account.
    General,
    /// Impostazioni, scheda di un account: accesso, nome, profilo.
    Account(String),
    TelegramKeys,
}

#[derive(Clone, Debug, PartialEq)]
enum Panel {
    Info,
    Search,
    Starred,
    Forward(String),
    AddMembers,
    NewChat,
    NewGroup,
    Poll,
    Contact,
    Shelf(Shelf),
    Emoji,
    Gifs,
    Stickers,
}

impl Panel {
    /// Le tre schede dello stesso menù.
    fn is_picker(&self) -> bool {
        matches!(self, Panel::Emoji | Panel::Stickers | Panel::Gifs)
    }
}

/// Il suono di un adesivo da creare.
#[derive(Clone, PartialEq)]
enum Noise {
    Silent,
    /// Quello del video da cui nasce.
    Own,
    File(PathBuf),
}

/// Campi dei moduli nel pannello laterale: si azzerano a ogni apertura.
#[derive(Default)]
struct Form {
    search: String,
    name: String,
    options: Vec<String>,
    multiple: bool,
    chosen: Vec<String>,
    editing: Option<(&'static str, String)>,
    /// Nome e cognome del contatto da salvare.
    contact: Option<(String, String)>,
    confirm: Option<&'static str>,
    /// L'adesivo che si sta creando.
    sticker: Option<(PathBuf, Noise)>,
    /// L'indirizzo da aggiungere ai richiami dell'API.
    hook: String,
    /// Il programma AI da collegare.
    client: crate::mcp::Client,
    /// La documentazione delle API è aperta.
    guide: bool,
    /// Sezioni aperte per intero nelle informazioni.
    wide: Vec<&'static str>,
}

struct Toast {
    text: String,
    failed: bool,
    since: Instant,
}

struct Link {
    actions: Option<mpsc::UnboundedSender<Action>>,
    commands: Option<mpsc::UnboundedSender<Command>>,
    task: JoinHandle<()>,
}

pub struct App {
    hub: Arc<Hub>,
    runtime: tokio::runtime::Handle,
    demo: bool,
    /// Nelle schermate di prova: mostra chi ha reagito come se il puntatore fosse lì.
    showing_who: bool,
    accounts: Vec<Account>,
    links: HashMap<String, Link>,
    seen: u64,
    chats: Vec<ChatRow>,
    /// Messaggi da leggere per account, senza le chat silenziate.
    unread: HashMap<String, i64>,
    messages: Vec<Msg>,
    /// I messaggi fissati nella chat aperta, dal più recente, e quello mostrato in cima.
    pins: Vec<String>,
    pin: usize,
    /// Chi ha letto, sotto l'ultimo messaggio letto da ciascuno.
    readers: HashMap<String, Vec<Reader>>,
    /// Chat fissata che si sta trascinando.
    held: Option<(String, String)>,
    giphy: Giphy,
    /// Adesivi già letti, con la revisione dell'archivio e l'account.
    stickers: (u64, String, Rc<Vec<Sticker>>),
    shown: usize,
    filter: Option<String>,
    section: Section,
    search: String,
    searching: bool,
    open: Option<ChatRow>,
    view: View,
    /// L'argomento aperto nelle impostazioni generali.
    topic: settings::Topic,
    panel: Option<Panel>,
    form: Form,
    toast: Option<Toast>,
    /// Versione nuova rimandata: non si ripropone fino al prossimo avvio.
    update_hidden: Option<String>,
    emoji_search: String,
    /// Il video aperto a tutta finestra.
    film: Option<Film>,
    /// Di chi è la foto del profilo aperta a tutta finestra: account, chat e nome.
    likeness: Option<(String, String, String)>,
    /// Quanto è ingrandita la foto aperta, e di quanto è spostata dal centro.
    zoom: (f32, egui::Vec2),
    /// Nell'elenco solo le chat con messaggi da leggere.
    only_unread: bool,
    /// Si è chiesta una trascrizione senza il modello: si propone di scaricarlo. `None` dentro vuol dire un dettato.
    offer_whisper: Option<Option<Work>>,
    /// Il permesso che manca, da spiegare.
    blocked: Option<Blocked>,
    asked_microphone: Option<async_channel::Receiver<bool>>,
    devices_seen: Option<Instant>,
    /// Nella finestra della chiamata si stanno scegliendo i dispositivi.
    call_devices: bool,
    /// Il video, o il suono di un adesivo, che si sta scaricando per aprirlo.
    awaited: Option<String>,
    previews: Previews,
    /// Il link nel campo, da quando è lì e se se ne vuole l'anteprima.
    typed_link: Option<(String, Instant, bool)>,
    /// Dove sta la finestra della chiamata, e quanto è alta.
    call_place: Option<egui::Pos2>,
    call_height: f32,
    /// La videochiamata sta in un riquadro piccolo, per continuare a scrivere.
    call_small: bool,
    /// Le immagini della videochiamata in corso.
    live: HashMap<String, egui::TextureHandle>,
    /// I vocali già trascritti della chat aperta.
    transcripts: HashMap<String, String>,
    /// L'ultima scheda usata tra emoji, sticker e GIF.
    picker: Panel,
    pictures: Pictures,
    /// Scaricamenti già chiesti, per non ripeterli a ogni disegno.
    requested: HashSet<String>,
    player: Option<Player>,
    /// Velocità di ascolto, ricordata tra un vocale e l'altro.
    speed: f32,
    waves: Waves,
    /// Anteprime dei collegamenti già lette, per messaggio.
    cards: HashMap<String, Option<Rc<LinkCard>>>,
    /// I suoni degli adesivi già guardati.
    sounds: HashMap<String, Option<PathBuf>>,
    /// GIF che si stanno muovendo a schermo, per file.
    clips: HashMap<String, Clip>,
    /// Messaggi da salvare appena finiti di scaricare: account, chat, messaggio e nome.
    saving: Vec<(String, String, String, String)>,
    recorder: Option<Recorder>,
    /// Contenuto da vedere una volta, aperto ora.
    once: Option<(PathBuf, Kind)>,
    photo: Option<String>,
    /// Persone taggate nel testo che si sta scrivendo: nome mostrato e indirizzo.
    mentions: Vec<(String, String)>,
    mention_index: usize,
    emoji_index: usize,
    /// Ciò che si è scritto dopo i due punti, e le emoji trovate.
    emoji_guess: (String, Vec<&'static emojis::Emoji>),
    /// Dove comincia la parola per cui l'elenco è aperto, e quella per cui è stato chiuso con Esc.
    emoji_list: Option<usize>,
    emoji_closed: Option<usize>,
    /// Media, documenti e link già letti, con la revisione dell'archivio e la chat.
    shelves: HashMap<Shelf, (u64, String, Vec<Msg>)>,

    // Scrittura
    input: String,
    focus_input: bool,
    reply: Option<Msg>,
    editing: Option<String>,
    attachments: Vec<(PathBuf, bool)>,
    once_mode: bool,
    /// Ci sono solo foto e video, che si possono far vedere una volta.
    once_allowed: bool,
    typing_sent: Option<Instant>,
    scroll_to: Option<String>,
    /// Ora dell'ultimo messaggio visto in fondo: i successivi si contano sul pulsante per scendere.
    read_to: i64,
    /// L'annuncio del canale aperto è stato raggiunto scorrendo.
    ad_open: bool,
    ad_ask: bool,
    ads_seen: HashSet<Vec<u8>>,
    /// Gli annunci sul video aperto, e il canale da cui viene.
    turn: ads::Turn,
    film_chat: Option<(String, String)>,
    /// Si cerca anche in tutto Telegram: il testo scritto, e da quando.
    wide: Option<(String, Instant)>,
    /// Da quando si è detto a Telegram che si è in linea.
    present: Option<(Instant, usize)>,
    /// La chat aperta ha uno sfondo: ciò che di solito sta sul foglio nudo prende un fondo suo.
    walled: bool,

    // Accesso
    answer: String,
    api_id: String,
    api_hash: String,
    shot: Option<Shot>,
}

/// Cattura della finestra su file, per controllare l'aspetto senza account veri.
pub struct Shot {
    pub path: PathBuf,
    pub frames: u32,
}

impl App {
    pub fn new(ctx: &egui::Context, hub: Arc<Hub>, runtime: tokio::runtime::Handle, demo: bool) -> Self {
        let speed = hub.store.setting("voice_speed").and_then(|v| v.parse().ok()).filter(|v| [1.0, 1.5, 2.0].contains(v)).unwrap_or(1.0);
        theme::install(ctx);
        emoji::install(ctx);
        let accounts = hub.store.accounts().unwrap_or_default();
        let mut app = Self {
            hub,
            runtime,
            demo,
            showing_who: false,
            accounts: accounts.clone(),
            links: HashMap::new(),
            seen: 0,
            chats: Vec::new(),
            unread: HashMap::new(),
            messages: Vec::new(),
            pins: Vec::new(),
            pin: 0,
            readers: HashMap::new(),
            held: None,
            giphy: Giphy::default(),
            stickers: Default::default(),
            shown: PAGE,
            filter: None,
            section: Section::Chats,
            search: String::new(),
            searching: false,
            open: None,
            view: View::Chat,
            topic: Default::default(),
            panel: None,
            form: Form::default(),
            toast: None,
            update_hidden: None,
            transcripts: HashMap::new(),
            live: HashMap::new(),
            emoji_search: String::new(),
            film: None,
            likeness: None,
            zoom: NO_ZOOM,
            only_unread: false,
            offer_whisper: None,
            blocked: None,
            asked_microphone: None,
            devices_seen: None,
            call_devices: false,
            awaited: None,
            previews: Previews::default(),
            typed_link: None,
            call_place: None,
            call_height: 0.0,
            call_small: false,
            picker: Panel::Emoji,
            pictures: Pictures::default(),
            requested: HashSet::new(),
            player: None,
            speed,
            waves: Waves::new({
                let ctx = ctx.clone();
                move || ctx.request_repaint()
            }),
            clips: HashMap::new(),
            cards: HashMap::new(),
            sounds: HashMap::new(),
            saving: Vec::new(),
            recorder: None,
            once: None,
            photo: None,
            mentions: Vec::new(),
            mention_index: 0,
            emoji_index: 0,
            emoji_guess: Default::default(),
            emoji_list: None,
            emoji_closed: None,
            shelves: HashMap::new(),
            input: String::new(),
            focus_input: false,
            reply: None,
            editing: None,
            attachments: Vec::new(),
            once_mode: false,
            once_allowed: false,
            typing_sent: None,
            scroll_to: None,
            read_to: 0,
            ad_open: false,
            ad_ask: false,
            ads_seen: HashSet::new(),
            turn: Default::default(),
            film_chat: None,
            wide: None,
            present: None,
            walled: false,
            answer: String::new(),
            api_id: String::new(),
            api_hash: String::new(),
            shot: None,
        };
        for account in &accounts {
            app.start(account);
        }
        app
    }

    /// Prepara una schermata precisa della demo.
    pub fn stage(&mut self, scene: &str, shot: Option<Shot>) {
        self.shot = shot;
        self.reload();
        if let Some(chat) = self.chats.first().cloned() {
            self.open_chat(chat);
        }
        let wa = self.accounts.first().map(|a| a.id.clone()).unwrap_or_default();
        match scene {
            "info" => self.show_panel(Panel::Info),
            "gruppo" => {
                if let Some(chat) = self.chats.iter().find(|c| c.is_group()).cloned() {
                    self.open_chat(chat);
                }
                self.show_panel(Panel::Info);
            }
            "vario" => {
                if let Some(chat) = self.chats.iter().find(|c| c.title == "Anna Rossi").cloned() {
                    self.open_chat(chat);
                }
            }
            "reazioni" => {
                self.showing_who = true;
                if let Some(chat) = self.chats.iter().find(|c| c.is_group()).cloned() {
                    self.open_chat(chat);
                }
            }
            "ritratto" | "da-leggere" | "whisper" => {
                if let Some(chat) = self.chats.iter().find(|c| c.title == "Anna Rossi").cloned() {
                    if let Ok(path) = actions::picture_path(&self.hub, &chat.account, &chat.id) {
                        let _ = std::fs::copy(std::env::temp_dir().join("piuma-demo.jpg"), &path);
                        if scene == "ritratto" {
                            self.photo = Some(path.to_string_lossy().into_owned());
                            self.likeness = Some((chat.account.clone(), chat.id.clone(), chat.title.clone()));
                        }
                    }
                    self.open_chat(chat);
                }
                if scene == "whisper" {
                    self.offer_whisper = Some(None);
                }
                self.only_unread = scene == "da-leggere";
                self.reload();
            }
            "film" => {
                let folder = std::env::temp_dir();
                let own = folder.join("piuma-demo-film.mp4");
                let path = if own.exists() { own } else { folder.join("gif-piuma-demo.mp4") };
                self.photo = Some(path.to_string_lossy().into_owned());
            }
            "contatto" => {
                if let Some(chat) = self.chats.iter().find(|c| c.title == "Anna Rossi").cloned() {
                    self.open_chat(chat);
                    self.show_panel(Panel::Info);
                    self.form.contact = Some(("Anna".into(), "Rossi".into()));
                }
            }
            "formati" => {
                if let Some(chat) = self.chats.iter().find(|c| c.title == "Anna Rossi").cloned() {
                    let text = "*Per sabato*\n- pane e _focaccia_\n- ~vino~ ci pensa Luca\n1. si parte alle 9\n2. pranzo al rifugio\n> Portate le giacche\nIl codice è `4821`.";
                    let ts = Timestamp::now().as_second();
                    for (id, from_me) in [("formati-1", false), ("formati-2", true)] {
                        let msg = Msg { id: id.into(), ts: ts + i64::from(from_me), from_me, status: crate::store::delivery::SENT, text: text.into(), ..Default::default() };
                        let _ = self.hub.store.put_message(&chat.account, &chat.id, &msg, false);
                    }
                    let field = chat::field_id(&chat);
                    self.open_chat(chat);
                    self.input = "Porto io la torta".into();
                    let mut state = egui::text_edit::TextEditState::default();
                    let at = |n| egui::text::CCursor::new(n);
                    state.cursor.set_char_range(Some(egui::text::CCursorRange::two(at(12), at(17))));
                    self.focus_input = false;
                    state.store(&self.hub.ctx, field);
                    self.hub.ctx.memory_mut(|m| m.request_focus(field));
                }
            }
            // Mio ultimo messaggio già letto, con l'ultimo accesso; "nascosto" quando WhatsApp non lo dice.
            "letto" | "letto-nascosto" | "accesso-spento" => {
                if let Some(chat) = self.chats.iter().find(|c| c.title == "Anna Rossi").cloned() {
                    let now = Timestamp::now().as_second();
                    let mine = Msg { id: "letto-demo".into(), ts: now + 1, from_me: true, text: "Allora a dopo!".into(), status: crate::store::delivery::READ, ..Default::default() };
                    let _ = self.hub.store.put_message(&chat.account, &chat.id, &mine, false);
                    let _ = self.hub.store.batch(|c| crate::store::put_receipt(c, &chat.account, &chat.id, &mine.id, &chat.id, now - 600));
                    self.hub.update_live(&chat.account, &chat.id, |live| {
                        live.online = false;
                        live.last_seen = (scene == "letto").then_some(now - 540);
                    });
                    self.open_chat(chat);
                    if scene != "accesso-spento" {
                        self.show_panel(Panel::Info);
                    }
                }
            }
            "dispositivi" => {
                (self.view, self.topic) = (View::General, settings::Topic::Media);
                self.offer_devices();
            }
            "permesso" => {
                let _ = crate::permission::pose(crate::devices::Kind::Camera);
            }
            "bloccato" => self.blocked = Some(Blocked(crate::devices::Kind::Microphone)),
            "video-due" | "video-gruppo" | "video-piccolo" | "video-dispositivi" => {
                self.call_devices = scene == "video-dispositivi";
                self.offer_devices();
                let group = scene == "video-gruppo";
                self.call_small = matches!(scene, "video-piccolo" | "video-dispositivi");
                let title = if group { "Famiglia" } else { "Anna Rossi" };
                if let Some(chat) = self.chats.iter().find(|c| c.title == title).cloned()
                    && let Some(number) = self.hub.calls.open(&chat.account, &chat.id, title, crate::calls::Stage::Talking, "demo", true)
                {
                    self.hub.calls.pose(number, if group { 4 } else { 0 });
                    let scene = |tint: [u8; 3]| {
                        let pixel = |i: usize| {
                            let (x, y) = ((i % 160) as f32 - 80.0, (i / 160) as f32);
                            let body = (x * x + (y - 46.0).powi(2) < 500.0) || (x * x / 2.2 + (y - 120.0).powi(2) < 1900.0);
                            let k = if body { 1.0 } else { 0.45 + y / 500.0 };
                            Color32::from_rgb((f32::from(tint[0]) * k) as u8, (f32::from(tint[1]) * k) as u8, (f32::from(tint[2]) * k) as u8)
                        };
                        Some(egui::ColorImage::new([160, 120], (0..160 * 120).map(pixel).collect()))
                    };
                    let others: Vec<String> = if group {
                        self.hub.store.people(&chat.account, "", 3).unwrap_or_default().into_iter().map(|p| p.0).collect()
                    } else {
                        vec![crate::calls::OTHER.into()]
                    };
                    for (who, tint) in others.iter().zip([[196, 150, 120], [120, 160, 190], [170, 180, 120]]) {
                        self.hub.calls.show(number, who, scene(tint));
                    }
                    self.hub.calls.show(number, crate::calls::ME, scene([180, 130, 150]));
                    self.open_chat(chat);
                }
            }
            // Come quando si è chiusa la finestra: la chiamata deve comparire lo stesso.
            "chiamata-ridotta" | "chiamata-nascosta" => {
                if scene == "chiamata-ridotta" {
                    self.hub.ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, egui::ViewportCommand::Minimized(true));
                } else {
                    #[cfg(target_os = "macos")]
                    crate::notify::hide();
                }
                let hub = self.hub.clone();
                let chat = self.chats.iter().find(|c| c.title == "Anna Rossi").cloned();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_secs(4));
                    if let Some(chat) = chat {
                        hub.calls.open(&chat.account, &chat.id, &chat.title, crate::calls::Stage::Incoming, "demo", true);
                        hub.surface();
                    }
                });
            }
            "chiamata-ai" => {
                if let Some(chat) = self.chats.iter().find(|c| c.title == "Anna Rossi").cloned() {
                    let number = self.hub.calls.open(&chat.account, &chat.id, &chat.title, crate::calls::Stage::Talking, "demo", false);
                    self.hub.calls.change(number.unwrap_or_default(), |c| (c.agent, c.since) = (true, Some(Instant::now())));
                    self.open_chat(chat);
                }
            }
            "chiamata" => {
                if let Some(chat) = self.chats.iter().find(|c| c.title == "Anna Rossi").cloned() {
                    self.hub.calls.open(&chat.account, &chat.id, &chat.title, crate::calls::Stage::Incoming, "demo", false);
                    self.open_chat(chat);
                }
            }
            "gif" | "audio" | "adesivi" | "nuovo-adesivo" | "emoji" => {
                if let Some(chat) = self.chats.iter().find(|c| c.title == "Anna Rossi").cloned() {
                    self.open_chat(chat);
                }
                if scene == "emoji" {
                    self.show_panel(Panel::Emoji);
                } else if scene == "adesivi" || scene == "nuovo-adesivo" {
                    self.show_panel(Panel::Stickers);
                    if scene == "nuovo-adesivo" {
                        self.form.sticker = Some((std::env::temp_dir().join("gif-piuma-demo.mp4"), Noise::Own));
                    }
                    self.scroll_to = Some("vario-0".into());
                } else if scene == "gif" {
                    self.show_panel(Panel::Gifs);
                } else if let Some(msg) = self.messages.iter().find(|m| m.kind == Kind::Voice).cloned() {
                    self.speed = 1.5;
                    let from = self.open.as_ref().map(|c| (c.account.clone(), c.id.clone())).unwrap_or_default();
                    // In pausa: la dimostrazione non deve suonare.
                    let player = Player::start(msg.id.clone(), from, "Anna Rossi".into(), PathBuf::from(&msg.file), 0.42, self.speed, || {});
                    player.toggle();
                    self.player = Some(player);
                    self.scroll_to = Some(msg.id);
                }
            }
            "allegato" => {
                let folder = std::env::temp_dir();
                self.attachments = vec![(folder.join("piuma-demo.jpg"), false), (folder.join("gif-piuma-demo.mp4"), false), (folder.join("Preventivo.pdf"), true)];
            }
            "una-volta" => {
                self.attachments = vec![(std::env::temp_dir().join("piuma-demo.jpg"), false)];
                self.once_mode = true;
            }
            "invio" => {
                if let Some(chat) = self.open.clone() {
                    for (index, (text, status)) in [("Arrivo con dieci minuti di ritardo", -1), ("ok", -1), ("Scritto senza rete, parte da solo", 0)].into_iter().enumerate() {
                        let ts = jiff::Timestamp::now().as_second() - 3 + index as i64;
                        let msg = crate::store::Msg { id: format!("fermo-{index}"), ts, from_me: true, sender: crate::store::ME.into(), text: text.into(), status, ..Default::default() };
                        let _ = self.hub.store.put_message(&chat.account, &chat.id, &msg, false);
                    }
                    self.reload_messages();
                }
                self.input = "Che peccato :sad".into();
                self.focus_input = true;
            }
            "risposta" => {
                self.reply = self.messages.iter().rev().find(|m| !m.from_me).cloned();
                self.input = "Sì, alle otto va benissimo".into();
            }
            "annuncio" | "bot" => {
                let channel = scene == "annuncio";
                let Some(mut chat) = self.chats.iter().find(|c| c.network == Network::Telegram && !c.is_group()).cloned() else { return };
                let role = if channel { crate::store::role::TELEGRAM_CHANNEL } else { crate::store::role::TELEGRAM_BOT };
                let _ = self.hub.store.batch(|c| crate::store::put_role(c, &chat.account, &chat.id, role, ""));
                chat.role = role;
                self.hub.update_live(&chat.account, &chat.id, |live| {
                    live.ads = vec![crate::hub::Ad {
                        id: vec![1],
                        can_report: true,
                        title: "Libreria del Porto".into(),
                        text: "Ogni venerdì un libro consigliato da chi li vende, con la prima pagina da leggere.".into(),
                        url: "https://example.com/libri".into(),
                        button: "Apri il sito".into(),
                        info: "Libreria del Porto, esempio inventato".into(),
                        color: Some(4),
                        ..Default::default()
                    }]
                });
                self.open_chat(chat);
                self.ad_open = channel;
            }
            "ovunque" => {
                let Some(account) = self.accounts.iter().find(|a| a.network == Network::Telegram).map(|a| a.id.clone()) else { return };
                (self.searching, self.search) = (true, "libri".into());
                self.wide = Some((self.search.clone(), Instant::now()));
                self.reload();
                self.hub.look_for(&account, "libri");
                self.act(&account, Action::Find { text: "libri".into() });
            }
            "visita" => {
                let Some(account) = self.accounts.iter().find(|a| a.network == Network::Telegram).map(|a| a.id.clone()) else { return };
                let _ = self.hub.store.visit(&account, "-1001", "Libri usati", crate::store::role::TELEGRAM_CHANNEL);
                let msg = Msg { id: "1".into(), ts: Timestamp::now().as_second() - 600, text: "Da oggi trovate anche i fumetti, scaffale in fondo a destra.".into(), ..Default::default() };
                let _ = self.hub.store.put_message(&account, "-1001", &msg, false);
                if let Some(chat) = self.hub.store.chat(&account, "-1001") {
                    self.open_chat(chat);
                }
            }
            "filmannuncio" => {
                let shot = self.shot.take();
                self.stage("visita", shot);
                self.stage_film();
            }
            "community" => {
                if let Some(chat) = self.chats.iter().find(|c| !c.parent.is_empty()).cloned() {
                    self.open_chat(chat);
                }
                self.show_panel(Panel::Info);
            }
            "tggruppo" => {
                if let Some(chat) = self.chats.iter().find(|c| c.role == crate::store::role::TELEGRAM_GROUP).cloned() {
                    self.open_chat(chat);
                }
                self.show_panel(Panel::Info);
            }
            "fondo" => {
                self.show_panel(Panel::Info);
                self.form.wide.push("fondo");
            }
            "media" => {
                if let Some(chat) = self.chats.iter().find(|c| c.is_group()).cloned() {
                    self.open_chat(chat);
                }
                self.show_panel(Panel::Shelf(Shelf::Media));
            }
            "nuovo" => self.show_panel(Panel::NewChat),
            "nuovo-numero" => {
                self.show_panel(Panel::NewChat);
                self.form.search = "+39 333 1234567".into();
                self.form.contact = Some(("Giulia".into(), String::new()));
            }
            "sondaggio" => self.show_panel(Panel::Poll),
            "stati" => self.view = View::Statuses(wa),
            "account" => self.view = View::Account(wa),
            "impostazioni" => self.view = View::General,
            "impostazioni-strette" => {
                (self.view, self.topic) = (View::General, settings::Topic::Privacy);
                self.hub.ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(700.0, 640.0)));
            }
            "privacy" => (self.view, self.topic) = (View::General, settings::Topic::Privacy),
            "avvisi" => (self.view, self.topic) = (View::General, settings::Topic::Alerts),
            "api" => {
                (self.view, self.topic) = (View::General, settings::Topic::Programs);
                for key in [crate::mcp::ENABLED, crate::mcp::WRITES, crate::mcp::FILES, crate::mcp::CALLS, crate::api::ENABLED] {
                    let _ = self.hub.store.set_setting(key, "1");
                }
                let _ = crate::api::add_hook(&self.hub.store, "http://localhost:3000/piuma", &[]);
                let _ = crate::api::add_hook(&self.hub.store, "https://example.com/hooks/piuma", &[]);
                let _ = self.hub.store.run("UPDATE hooks SET error='timeout: global' WHERE url LIKE 'https%'", []);
            }
            "documentazione" => {
                (self.view, self.topic) = (View::General, settings::Topic::Programs);
                self.form.guide = true;
            }
            "ai" => {
                (self.view, self.topic) = (View::General, settings::Topic::Programs);
                self.form.client = crate::mcp::Client::ChatGpt;
                let _ = self.hub.store.set_setting(crate::mcp::ENABLED, "1");
            }
            "aggiornamento" => self.hub.update.set(update::State::Ready(update::Release::sample())),
            "aggiornamento-corso" => {
                self.view = View::General;
                self.hub.update.set(update::State::Downloading(update::Release::sample(), 31_000_000));
            }
            "tinta" => self.set_wall(wall::EVERYWHERE, Some(wall::Wall::Tint(5))),
            "sfondo" => {
                if let Some(file) = std::env::args().skip_while(|a| a != "--foto").nth(1) {
                    self.photo_wall(wall::EVERYWHERE, file.into());
                }
                self.show_panel(Panel::Info);
            }
            "sopra" => self.scroll_to = self.messages.first().map(|m| m.id.clone()),
            "vuoto" => {
                self.open = None;
                self.messages.clear();
            }
            "tacitus-server" | "tacitus-nome" | "tacitus-collega" | "tacitus-codice" | "tacitus-tolto" | "tacitus-id" | "tacitus-richiesta" | "tacitus-attesa" | "tacitus-nuova" | "tacitus-chiamata" | "tacitus-schermo" | "tacitus-note" | "tacitus-foto" | "tacitus-scelta" => {
                let Ok(account) = self.hub.store.add_account(Network::Tacitus) else { return };
                let (id, who) = (account.id.clone(), "7K3QD-M2XVA-9TBRE-4HWNC-P8JZG5");
                self.answer = if scene == "tacitus-server" { crate::tacitus::SERVER.into() } else { String::new() };
                self.hub.set_status(&id, match scene {
                    "tacitus-server" => Status::NeedServer,
                    "tacitus-nome" => Status::NeedName,
                    "tacitus-collega" => Status::NeedId,
                    "tacitus-codice" => Status::Pairing(format!("tacitus-pair://v3/{}", "eyJ2IjozLCJ0YWNpdHVz".repeat(13))),
                    "tacitus-tolto" => Status::LoggedOut,
                    _ => Status::Online,
                });
                let _ = self.hub.store.set_setting(&format!("me {id}"), who);
                let _ = self.hub.store.batch(|c| {
                    crate::store::put_chat(c, &id, who, Some("luca_neri"), jiff::Timestamp::now().as_second(), Some(1))?;
                    c.execute("INSERT INTO tacitus VALUES(?1,'me','',?2)", [&id, r#"{"server":"https://tacitus.example.com","nickname":"","born":"","p256":"","mldsa":"","device":""}"#])?;
                    crate::store::put_role(c, &id, who, crate::store::role::TACITUS_REQUEST, "")
                });
                self.accounts = self.hub.store.accounts().unwrap_or_default();
                self.reload();
                self.view = View::Account(id.clone());
                if scene == "tacitus-richiesta"
                    && let Some(chat) = self.hub.store.chat(&id, who)
                {
                    self.open_chat(chat);
                }
                if scene == "tacitus-attesa" {
                    let waiting = Msg { id: "attesa".into(), ts: jiff::Timestamp::now().as_second() - 60, from_me: true, text: "Ti scrivo da Piuma".into(), status: crate::store::delivery::PENDING, ..Default::default() };
                    let _ = self.hub.store.batch(|c| {
                        crate::store::put_role(c, &id, who, crate::store::role::PLAIN, "")?;
                        crate::store::put_message(c, &id, who, &waiting, false).map(drop)
                    });
                    if let Some(chat) = self.hub.store.chat(&id, who) {
                        self.open_chat(chat);
                    }
                }
                if matches!(scene, "tacitus-chiamata" | "tacitus-schermo") {
                    let _ = self.hub.store.batch(|c| {
                        crate::store::put_chat(c, &id, who, Some("Gita di domenica"), jiff::Timestamp::now().as_second(), Some(0))?;
                        crate::store::put_name(c, &id, "luca", "luca_neri", 2)?;
                        crate::store::put_name(c, &id, "sara", "sara", 2)?;
                        crate::store::put_role(c, &id, who, crate::store::role::TACITUS_GROUP, "")
                    });
                    self.hub.update_live(&id, who, |live| live.in_call = vec!["luca".into(), "sara".into()]);
                    if let Some(chat) = self.hub.store.chat(&id, who) {
                        self.open_chat(chat);
                    }
                }
                if matches!(scene, "tacitus-foto" | "tacitus-scelta") {
                    let ago = |s| jiff::Timestamp::now().as_second() - s;
                    let words = Msg { id: "a".into(), ts: ago(90), sender: who.into(), text: "Guarda che tramonto ieri".into(), status: crate::store::delivery::DELIVERED, ..Default::default() };
                    let photo = Msg { id: "b".into(), ts: ago(60), kind: Kind::Image, text: String::new(), ..words.clone() };
                    let _ = self.hub.store.batch(|c| {
                        crate::store::put_role(c, &id, who, crate::store::role::PLAIN, "")?;
                        crate::store::put_message(c, &id, who, &words, false)?;
                        crate::store::put_message(c, &id, who, &photo, false).map(drop)
                    });
                    if let Some(chat) = self.hub.store.chat(&id, who) {
                        self.open_chat(chat);
                    }
                    if scene == "tacitus-scelta" {
                        self.show_panel(Panel::Info);
                    }
                }
                if scene == "tacitus-note" {
                    let notes = [("Chiavi di casa dalla vicina", 9000), ("Regalo per Sara: il libro sulle mappe", 5000), ("Treno di venerdì alle 17:42, binario 3", 1200)];
                    let _ = self.hub.store.batch(|c| {
                        crate::store::put_chat(c, &id, crate::tacitus::NOTES, Some(t!("Messaggi salvati", "Saved messages")), 0, None)?;
                        crate::store::put_role(c, &id, crate::tacitus::NOTES, crate::store::role::TACITUS_NOTES, "")?;
                        for (n, (text, ago)) in notes.into_iter().enumerate() {
                            let note = Msg { id: n.to_string(), ts: jiff::Timestamp::now().as_second() - ago, from_me: true, text: text.into(), status: crate::store::delivery::SENT, ..Default::default() };
                            crate::store::put_message(c, &id, crate::tacitus::NOTES, &note, false)?;
                        }
                        crate::store::pin_message(c, &id, crate::tacitus::NOTES, "0", Some(1))?;
                        crate::store::pin_message(c, &id, crate::tacitus::NOTES, "2", Some(2))
                    });
                    if let Some(chat) = self.hub.store.chat(&id, crate::tacitus::NOTES) {
                        self.open_chat(chat);
                    }
                }
                // Io mostro il mio schermo, e Luca il suo.
                if scene == "tacitus-schermo" && let Some(number) = self.hub.calls.open(&id, who, "Gita di domenica", crate::calls::Stage::Talking, "demo", true) {
                    self.hub.calls.pose(number, 3);
                    self.hub.calls.change(number, |c| c.sharing = true);
                    let page = |i: usize| if (i / 320) % 12 > 6 && i % 320 > 30 && i % 320 < 90 + (i / 320 / 12 * 37) % 200 { Color32::from_gray(90) } else { Color32::from_gray(240) };
                    self.hub.calls.show(number, "luca/schermo", Some(egui::ColorImage::new([320, 180], (0..320 * 180).map(page).collect())));
                }
                if scene == "tacitus-nuova" {
                    self.filter = Some(id);
                    self.show_panel(Panel::NewChat);
                    self.form.search = who.into();
                }
            }
            "telegram" => {
                if let Some(chat) = self.chats.iter().find(|c| c.network == Network::Telegram).cloned() {
                    self.open_chat(chat);
                }
            }
            _ => {}
        }
    }

    fn stage_film(&mut self) {
        let path = std::env::temp_dir().join("piuma-demo-film.mp4").to_string_lossy().into_owned();
        if let (Some(chat), Some(msg)) = (&self.open, self.messages.first()) {
            let _ = self.hub.store.set_file(&chat.account, &chat.id, &msg.id, &path);
        }
        self.reload_messages();
        self.photo = Some(path);
    }

    fn start(&mut self, account: &Account) {
        if self.demo {
            self.hub.set_status(&account.id, Status::Online);
            return;
        }
        if let Some(old) = self.links.remove(&account.id) {
            old.task.abort();
        }
        let link = match account.network {
            Network::WhatsApp => {
                let (sender, receiver) = mpsc::unbounded_channel();
                self.hub.connect(&account.id, sender.clone());
                let task = self.runtime.spawn(whatsapp::run(self.hub.clone(), account.id.clone(), receiver));
                Link { actions: Some(sender), commands: None, task }
            }
            Network::Telegram | Network::Tacitus => {
                let (sender, receiver) = mpsc::unbounded_channel();
                // Le risposte date da una notifica passano di qui.
                let (quick, mut replies) = mpsc::unbounded_channel();
                self.hub.connect(&account.id, quick);
                let forward: mpsc::UnboundedSender<Command> = sender.clone();
                self.runtime.spawn(async move {
                    while let Some(action) = replies.recv().await {
                        if forward.send(Command::Act(action)).is_err() {
                            break;
                        }
                    }
                });
                let (hub, id) = (self.hub.clone(), account.id.clone());
                let task = if account.network == Network::Tacitus {
                    self.runtime.spawn(crate::tacitus::run(hub, id, receiver))
                } else {
                    self.runtime.spawn(telegram::run(hub, id, receiver))
                };
                Link { actions: None, commands: Some(sender), task }
            }
        };
        self.links.insert(account.id.clone(), link);
    }

    fn add(&mut self, network: Network) {
        match self.hub.store.add_account(network) {
            Ok(account) => {
                self.start(&account);
                self.view = View::Account(account.id.clone());
                self.accounts.push(account);
            }
            Err(e) => self.fail(tf!("Account non aggiunto: {e}", "Couldn't add the account: {e}")),
        }
    }

    fn act(&mut self, account: &str, action: Action) {
        // Segnandola da leggere la si lascia: restando aperta tornerebbe subito letta.
        if let Action::MarkUnread { chat } = &action
            && self.open.as_ref().is_some_and(|o| o.account == account && &o.id == chat)
        {
            self.save_draft();
            self.open = None;
            self.panel = None;
            self.input.clear();
            self.reload_messages();
        }
        if self.demo {
            demo::simulate(&self.hub, account, action);
            return;
        }
        if actions::anticipate(&self.hub.store, account, &action).unwrap_or(false) {
            self.reload();
        }
        // Le chat in alto sono una scelta di Piuma: vale anche senza rete.
        if matches!(action, Action::PinChat { .. }) {
            return;
        }
        let Some(action) = crate::queue::accept(&self.hub, account, action) else { return };
        let Some(link) = self.links.get(account) else { return };
        let sent = match (&link.actions, &link.commands) {
            (Some(sender), _) => sender.send(action).is_ok(),
            (_, Some(sender)) => sender.send(Command::Act(action)).is_ok(),
            _ => return,
        };
        if !sent {
            self.fail(t!("Questo account non è collegato", "This account isn't connected").into());
        }
    }

    fn say(&mut self, text: String) {
        self.toast = Some(Toast { text, failed: false, since: Instant::now() });
    }

    fn fail(&mut self, text: String) {
        self.toast = Some(Toast { text, failed: true, since: Instant::now() });
    }

    fn setting(&self, key: &str, default: bool) -> bool {
        self.hub.store.setting(key).map_or(default, |v| v == "1")
    }

    fn cover(&self, account: &str) -> Color32 {
        let chosen = self.hub.store.setting(&format!("cover:{account}")).and_then(|v| v.parse::<usize>().ok());
        let index = chosen.unwrap_or_else(|| self.accounts.iter().position(|a| a.id == account).unwrap_or(0));
        COVERS[index % COVERS.len()].1
    }

    fn label(&self, account: &str) -> &str {
        self.accounts.iter().find(|a| a.id == account).map_or("", |a| a.label.as_str())
    }

    /// Si risulta in linea con la finestra davanti, come nelle altre app. Su WhatsApp solo se la persona lo vuole;
    /// su Telegram sempre, perché nasconderlo è vietato dalle sue regole: chi può vederlo si sceglie nelle sue impostazioni di privacy.
    fn presence(&mut self, ctx: &egui::Context, on: bool) {
        const AGAIN: Duration = Duration::from_secs(120);
        if self.demo {
            return;
        }
        let ready: Vec<_> = self.accounts.iter().filter(|a| matches!(self.hub.status(&a.id), Some(Status::Online))).map(|a| (a.id.clone(), a.network)).collect();
        // Un account appena collegato non aspetta il giro seguente.
        let due = match self.present {
            Some((at, count)) => !on || at.elapsed() >= AGAIN || ready.len() > count,
            None => on && !ready.is_empty(),
        };
        if !due {
            if let Some((_, count)) = &mut self.present {
                *count = ready.len();
            }
            return;
        }
        let shown = self.setting("show_online", false);
        for (account, network) in &ready {
            if *network == Network::Telegram || shown {
                self.act(account, Action::ShowOnline { on });
            }
        }
        self.present = on.then(|| (Instant::now(), ready.len()));
        if on {
            ctx.request_repaint_after(AGAIN);
        }
    }

    /// Primo account che aspetta qualcosa dall'utente.
    fn waiting_account(&self) -> Option<String> {
        let waiting = |a: &&Account| {
            !matches!(self.hub.status(&a.id), None | Some(Status::Online | Status::Connecting | Status::Syncing(_)))
        };
        self.accounts.iter().find(waiting).map(|a| a.id.clone())
    }

    fn reload(&mut self) {
        let found = if self.only_unread && self.search.trim().is_empty() {
            let open = self.open.as_ref().map(|o| (o.account.as_str(), o.id.as_str()));
            self.hub.store.unread_chats(self.filter.as_deref(), self.section, 1000, open)
        } else {
            self.hub.store.chats(self.filter.as_deref(), self.search.trim(), self.section, 1000)
        };
        match found {
            Ok(chats) => self.chats = chats,
            Err(e) => self.fail(tf!("Archivio non leggibile: {e}", "Couldn't read the archive: {e}")),
        }
        self.unread = self.hub.store.unread_counts().unwrap_or_default();
        if let Some(open) = &self.open
            && let Some(fresh) = self.hub.store.chat(&open.account, &open.id)
        {
            self.open = Some(fresh);
        }
        self.reload_messages();
        self.save_ready();
        self.written_elsewhere();
    }

    /// Testi arrivati senza passare dalla tastiera: il dettato e le bozze preparate da un'AI.
    fn written_elsewhere(&mut self) {
        for (account, chat, text) in self.hub.scribe.take_dictated() {
            if self.open.as_ref().is_some_and(|o| o.account == account && o.id == chat) {
                if !self.input.is_empty() && !self.input.ends_with(char::is_whitespace) {
                    self.input.push(' ');
                }
                self.input.push_str(&text);
                self.focus_input = true;
            } else if let Some(row) = self.hub.store.chat(&account, &chat) {
                let _ = self.hub.store.set_draft(&account, &chat, format!("{} {text}", row.draft).trim());
            }
        }
        let Some(place) = self.hub.store.setting(crate::mcp::DRAFT).filter(|p| !p.is_empty()) else { return };
        let _ = self.hub.store.set_setting(crate::mcp::DRAFT, "");
        let Some(row) = place.split_once('\u{1f}').and_then(|(account, chat)| self.hub.store.chat(account, chat)) else { return };
        // Ciò che si sta scrivendo adesso vale più della bozza.
        if self.open.as_ref().is_some_and(|o| o.account == row.account && o.id == row.id) && self.input.trim().is_empty() {
            self.input = row.draft;
        }
        self.toast = Some(Toast { text: tf!("Un'AI ha preparato una bozza per {}", "An AI prepared a draft for {}", row.title), failed: false, since: Instant::now() });
    }

    /// Whisper è pronto? Se manca solo il modello si propone di scaricarlo, e poi si continua da qui.
    fn can_transcribe(&mut self, work: Option<&Work>) -> bool {
        let installed = crate::scribe::installed();
        let ready = installed && crate::scribe::ready(&self.hub.dir);
        if !ready && self.hub.scribe.downloading().is_some() {
            return true;
        }
        if !ready && installed {
            self.offer_whisper = Some(work.cloned());
        } else if !ready {
            self.settings_topic(settings::Topic::Media);
            self.fail(t!("In questa copia di Piuma manca whisper-cli: guarda qui, sotto Trascrizione", "This copy of Piuma is missing whisper-cli: see Transcription here").into());
        }
        ready
    }

    /// Copia nella cartella Download il file di un messaggio; se manca, prima lo scarica.
    fn save(&mut self, account: &str, chat: &str, title: &str, msg: &Msg) {
        if msg.file.is_empty() {
            self.saving.push((account.into(), chat.into(), msg.id.clone(), title.into()));
            self.act(account, Action::Download { chat: chat.into(), id: msg.id.clone(), auto: false });
            self.toast = Some(Toast { text: t!("Scarico il file, poi lo salvo in Download", "Downloading the file, then saving it to Downloads").into(), failed: false, since: Instant::now() });
        } else {
            self.save_file(PathBuf::from(&msg.file), msg.kind, saved_name(title, msg));
        }
    }

    fn save_ready(&mut self) {
        for (account, chat, id, title) in std::mem::take(&mut self.saving) {
            match self.hub.store.message(&account, &chat, &id) {
                Some(msg) if !msg.file.is_empty() => self.save_file(PathBuf::from(&msg.file), msg.kind, saved_name(&title, &msg)),
                Some(_) => self.saving.push((account, chat, id, title)),
                None => {}
            }
        }
    }

    fn save_file(&mut self, source: PathBuf, kind: Kind, name: String) {
        let hub = self.hub.clone();
        std::thread::spawn(move || {
            let folder = crate::system::downloads();
            hub.notify(match save_in(&folder, &source, kind, &name) {
                Ok(saved) => Notice::Done(tf!("Salvato in Download: {saved}", "Saved to Downloads: {saved}")),
                Err(e) => Notice::Failed(tf!("Non salvato: {e:#}", "Not saved: {e:#}")),
            });
        });
    }

    /// Finito un vocale, parte quello subito dopo, se è della stessa persona.
    fn play_next(&mut self, ctx: &egui::Context) {
        let Some(old) = self.player.take() else { return };
        let here = self.open.as_ref().is_some_and(|c| (&c.account, &c.id) == (&old.from.0, &old.from.1));
        let Some(index) = self.messages.iter().position(|m| here && m.id == old.id) else { return };
        let next = self.messages.get(index + 1).filter(|m| {
            m.kind == Kind::Voice && !m.file.is_empty() && m.once == 0 && !m.deleted && m.sender == self.messages[index].sender
        });
        if let Some(msg) = next.cloned().filter(|_| self.messages[index].kind == Kind::Voice && old.progress() >= 1.0) {
            self.play(ctx, old.from.clone(), old.title.clone(), &msg, 0.0);
        }
    }

    fn play(&mut self, ctx: &egui::Context, from: (String, String), title: String, msg: &Msg, at: f32) {
        let ctx = ctx.clone();
        self.player = Some(Player::start(msg.id.clone(), from, title, PathBuf::from(&msg.file), at, self.speed, move || ctx.request_repaint()));
    }

    fn reload_messages(&mut self) {
        self.messages = match &self.open {
            Some(chat) => self.hub.store.messages(&chat.account, &chat.id, self.shown).unwrap_or_default(),
            None => Vec::new(),
        };
        self.pins = self.open.as_ref().map(|c| self.hub.store.pins(&c.account, &c.id)).unwrap_or_default();
        self.transcripts = self.open.as_ref().map(|c| self.hub.store.transcripts(&c.account, &c.id)).unwrap_or_default();
        for msg in &mut self.messages {
            msg.pinned = self.pins.contains(&msg.id);
        }
        self.readers.clear();
        let Some(chat) = self.open.as_ref().filter(|c| !c.is_channel()) else { return };
        let since = self.messages.iter().map(|m| m.ts).min().unwrap_or_default();
        let mut times = self.hub.store.read_times(&chat.account, &chat.id, since).unwrap_or_default();
        for msg in self.messages.iter_mut().filter(|m| m.from_me) {
            msg.read = times.remove(&msg.id).unwrap_or_default();
        }
        for reader in self.hub.store.readers(&chat.account, &chat.id).unwrap_or_default() {
            // Chi ha scritto dopo ha di sicuro letto: la sua faccina sarebbe di troppo.
            let wrote = |m: &Msg| if chat.is_group() { m.sender == reader.id } else { !m.from_me };
            if !self.messages.iter().any(|m| wrote(m) && m.ts >= reader.sent) {
                self.readers.entry(reader.msg.clone()).or_default().push(reader);
            }
        }
    }

    fn save_draft(&mut self) {
        if let Some(chat) = &self.open
            && self.editing.is_none()
            && chat.draft != self.input
        {
            let _ = self.hub.store.set_draft(&chat.account, &chat.id, &self.input);
            // Le chat con una bozza stanno in cima: l'elenco va rifatto.
            self.hub.changed();
        }
    }

    fn open_chat(&mut self, chat: ChatRow) {
        self.save_draft();
        (self.ad_open, self.ad_ask) = (false, false);
        if let Some(sender) = self.links.get(&chat.account).and_then(|l| l.commands.as_ref()) {
            let _ = sender.send(Command::OpenChat(chat.id.clone()));
        }
        if chat.network == Network::WhatsApp {
            self.act(&chat.account, Action::Open { chat: chat.id.clone() });
        }
        if self.requested.insert(format!("foto {} {}", chat.account, chat.id)) {
            self.act(&chat.account, Action::Picture { chat: chat.id.clone(), large: false });
        }
        self.input = self.hub.store.chat(&chat.account, &chat.id).map(|c| c.draft).unwrap_or_default();
        self.open = Some(chat);
        self.view = View::Chat;
        self.panel = None;
        self.shown = PAGE;
        self.pin = 0;
        self.read_to = 0;
        self.reply = None;
        self.editing = None;
        self.attachments.clear();
        self.once_mode = false;
        self.recorder = None;
        self.focus_input = true;
        self.reload_messages();
    }

    fn show_panel(&mut self, panel: Panel) {
        self.form = Form::default();
        if panel == Panel::Poll {
            self.form.options = vec![String::new(); 2];
        }
        if panel == Panel::Info
            && let Some(chat) = self.open.clone()
        {
            self.act(&chat.account, Action::Info { chat: chat.id });
        }
        if panel.is_picker() {
            self.picker = panel.clone();
        }
        self.panel = Some(panel);
    }

    /// Account su cui agiscono "nuova chat" e "nuovo gruppo".
    fn writing_account(&self) -> Option<Account> {
        let wanted = self.filter.as_deref().or(self.open.as_ref().map(|c| c.account.as_str()));
        // Telegram le chat nuove le trova con la ricerca.
        let able = || self.accounts.iter().filter(|a| a.network != Network::Telegram);
        able().find(|a| Some(a.id.as_str()) == wanted).or_else(|| able().next()).cloned()
    }

    fn notices(&mut self) {
        for notice in self.hub.take_notices() {
            match notice {
                Notice::Done(text) => self.toast = Some(Toast { text, failed: false, since: Instant::now() }),
                Notice::Failed(text) => self.fail(text),
                Notice::Blocked(blocked) => {
                    self.blocked = Some(blocked);
                    // Si può rispondere dalla finestra della chiamata con questa ridotta: la spiegazione deve vedersi.
                    let ctx = &self.hub.ctx;
                    ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, egui::ViewportCommand::Minimized(false));
                    ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, egui::ViewportCommand::Focus);
                }
                Notice::Open { account, chat } => {
                    if let Some(row) = self.hub.store.chat(&account, &chat) {
                        self.open_chat(row);
                    }
                }
                Notice::ShowOnce { path, kind } => {
                    if kind == Kind::Image || crate::film::is_film(&path.to_string_lossy()) {
                        self.once = Some((path, kind));
                    } else {
                        // I vocali si aprono con il lettore del Mac; il file sparisce dopo dieci minuti.
                        open_file(&path);
                        std::thread::spawn(move || {
                            std::thread::sleep(Duration::from_secs(600));
                            let _ = std::fs::remove_file(path);
                        });
                    }
                }
                Notice::Call { from } => self.toast = Some(Toast {
                    text: tf!("{from} ti sta chiamando. Rispondi dal telefono.", "{from} is calling you. Answer on your phone."),
                    failed: false,
                    since: Instant::now(),
                }),
            }
        }
    }

    fn keyboard(&mut self, ui: &mut Ui) {
        let key = |ui: &mut Ui, modifiers, key| ui.input_mut(|i| i.consume_shortcut(&KeyboardShortcut::new(modifiers, key)));
        if let Some(film) = &mut self.film {
            if key(ui, Modifiers::NONE, Key::Space) {
                film.toggle();
            }
            for (arrow, step) in [(Key::ArrowLeft, -5.0), (Key::ArrowRight, 5.0)] {
                if key(ui, Modifiers::NONE, arrow) {
                    film.seek(film.at() + step);
                }
            }
            // I tasti sono per il video, non per il campo che sta sotto.
            ui.input_mut(|i| i.events.retain(|e| !matches!(e, egui::Event::Text(_))));
        }
        if key(ui, Modifiers::COMMAND, Key::F) {
            self.searching = true;
            ui.memory_mut(|m| m.request_focus(list::search_id()));
        }
        if key(ui, Modifiers::COMMAND, Key::N) {
            self.show_panel(Panel::NewChat);
        }
        // Mentre si scrive è il corsivo.
        let writing = self.open.as_ref().is_some_and(|c| ui.memory(|m| m.has_focus(chat::field_id(c)))) && !self.input.is_empty();
        if !writing && key(ui, Modifiers::COMMAND, Key::I) && self.open.is_some() {
            self.show_panel(Panel::Info);
        }
        let step = if key(ui, Modifiers::COMMAND, Key::ArrowDown) {
            1
        } else if key(ui, Modifiers::COMMAND, Key::ArrowUp) {
            -1
        } else {
            0
        };
        if step != 0 && !self.chats.is_empty() {
            let at = self.open.as_ref().and_then(|o| self.chats.iter().position(|c| c.id == o.id && c.account == o.account));
            let next = at.map_or(0, |at| (at as i64 + step).clamp(0, self.chats.len() as i64 - 1) as usize);
            self.open_chat(self.chats[next].clone());
        }
        if key(ui, Modifiers::NONE, Key::Escape) {
            if self.blocked.take().is_some() {
                // Basta averlo letto.
            } else if self.offer_whisper.take().is_some() {
                // Si è cambiata idea: la registrazione resta com'è.
            } else if self.once.is_some() || self.photo.is_some() {
                self.close_viewer();
            } else if let Some(start) = self.emoji_list.take() {
                self.emoji_closed = Some(start);
                // Esc toglie il cursore dal campo: lo si rimette, perché si sta ancora scrivendo.
                if let Some(chat) = &self.open {
                    ui.memory_mut(|m| m.request_focus(chat::field_id(chat)));
                }
            } else if self.editing.take().is_some() {
                self.input.clear();
            } else if self.reply.take().is_none() && self.panel.take().is_none() {
                self.recorder = None;
            }
        }
    }

    /// Un clic solo: scarica il modello e poi fa quello che si era chiesto.
    /// Dispositivi inventati, per la dimostrazione.
    fn offer_devices(&self) {
        let list = |names: &[&str]| names.iter().map(|n| crate::devices::Device { id: format!("demo:{n}"), name: (*n).into() }).collect();
        crate::devices::pretend([
            list(&["Microfono del MacBook", "Cuffie USB"]),
            list(&["Altoparlanti del MacBook", "Cuffie USB", "Schermo"]),
            list(&["Fotocamera del MacBook", "Webcam"]),
        ]);
    }

    fn whisper_offer(&mut self, ui: &mut Ui) {
        let Some(work) = self.offer_whisper.clone() else { return };
        let mut answer = None;
        let modal = egui::Modal::new(egui::Id::unique("offerta-whisper")).frame(theme::sheet(ui)).show(ui.ctx(), |ui| {
            ui.set_width(340.0);
            ui.label(theme::bold(t!("Attivare la trascrizione?", "Turn on transcription?"), 16.0));
            ui.add_space(6.0);
            ui.label(crate::scribe::pitch());
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                let go = if work.is_some() { t!("Scarica e trascrivi", "Download and transcribe") } else { t!("Scarica e scrivi il dettato", "Download and write it down") };
                if ui.button(go).clicked() {
                    answer = Some(true);
                }
                if ui.button(t!("Non ora", "Not now")).clicked() {
                    answer = Some(false);
                }
            });
        });
        if answer.is_none() && modal.should_close() {
            answer = Some(false);
        }
        let Some(yes) = answer else { return };
        self.offer_whisper = None;
        if yes {
            crate::scribe::fetch(self.hub.clone());
            match (work, self.open.clone()) {
                (Some(work), _) => crate::scribe::start(self.hub.clone(), work),
                (None, Some(chat)) => self.dictated(&chat),
                _ => {}
            }
        }
    }

    /// La chiusura cancella il file da vedere una volta.
    fn close_viewer(&mut self) {
        self.photo = None;
        self.likeness = None;
        self.zoom = NO_ZOOM;
        self.film = None;
        self.film_chat = None;
        if let Some((path, _)) = self.once.take() {
            let _ = std::fs::remove_file(path);
        }
    }

    fn copy_image(&mut self, ctx: &egui::Context, path: &str) {
        match pictures::decode(path, 4096) {
            Some(image) => {
                ctx.copy_image(image);
                self.toast = Some(Toast { text: t!("Immagine copiata", "Image copied").into(), failed: false, since: Instant::now() });
            }
            None => self.fail(t!("Immagine non leggibile", "Couldn't read the image").into()),
        }
    }

    /// Le foto del profilo tengono lo stesso nome quando cambiano: conta anche quando sono state scritte.
    fn look(&mut self, ctx: &egui::Context, path: &str, changing: bool) -> Option<egui::TextureHandle> {
        if !changing {
            return self.pictures.get(ctx, path, 1600).ok().flatten();
        }
        let written = std::fs::metadata(path).and_then(|m| m.modified()).ok()?;
        let file = path.to_string();
        self.pictures.load(ctx, format!("{written:?} {path}"), move || pictures::decode(&file, 1600)).ok().flatten()
    }

    fn viewer(&mut self, ui: &mut Ui) {
        let path = match (&self.once, &self.photo) {
            (Some((path, _)), _) => path.to_string_lossy().into_owned(),
            (None, Some(path)) => path.clone(),
            _ => return,
        };
        if crate::film::is_film(&path) {
            self.cinema(ui, &path);
            return;
        }
        // Di un profilo si vede subito la foto piccola, poi quella grande appena arriva.
        let likeness = self.likeness.clone().filter(|_| self.once.is_none());
        let large = likeness.as_ref().and_then(|(account, id, _)| crate::actions::portrait_path(&self.hub, account, id).ok()).filter(|p| p.exists());
        let small = path.clone();
        let path = large.map_or(path, |p| p.to_string_lossy().into_owned());
        let screen = ui.ctx().content_rect();
        let response = egui::Area::new(egui::Id::unique("viewer")).order(egui::Order::Foreground).fixed_pos(screen.min).show(ui.ctx(), |ui| {
            let response = ui.allocate_rect(screen, egui::Sense::click_and_drag());
            ui.painter().rect_filled(screen, 0.0, Color32::from_black_alpha(225));
            let mut inside = false;
            let mut texture = self.look(ui.ctx(), &path, likeness.is_some());
            // Da vicino serve l'immagine intera, non quella ridotta per lo schermo.
            if self.zoom.0 > 1.1
                && likeness.is_none()
                && let Ok(Some(whole)) = self.pictures.get(ui.ctx(), &path, 4096)
            {
                texture = Some(whole);
            }
            if texture.is_none() && likeness.is_some() {
                texture = self.look(ui.ctx(), &small, true);
            }
            if let Some(texture) = texture {
                let room = screen.shrink(48.0).size();
                let size = texture.resolution_vec2();
                // La foto piccola si allarga fin dove arriverà quella grande, così non salta.
                let most = if likeness.is_some() { 640.0 / size.x.max(size.y) } else { 1.0 };
                // Conta la grandezza a cui si vede ferma: l'immagine intera non deve cambiare misura.
                let whole = if likeness.is_none() { (1600.0 / size.x.max(size.y)).min(1.0) } else { 1.0 };
                let scale = (room.x / size.x).min(room.y / size.y).min(most).min(whole);
                let still = size * scale;
                let pointer = ui.input(|i| i.pointer.hover_pos());
                inside = pointer.is_some_and(|p| egui::Rect::from_center_size(screen.center() + self.zoom.1, still * self.zoom.0).contains(p));
                let at = pointer.unwrap_or(screen.center()) - screen.center();
                let (pinch, wheel) = ui.input(|i| (i.zoom_delta(), i.smooth_scroll_delta().y));
                let by = pinch * if pinch == 1.0 { (wheel * 0.004).exp() } else { 1.0 };
                if response.contains_pointer() && by != 1.0 {
                    self.zoom = closer(self.zoom, by, at);
                }
                if response.clicked() && inside {
                    self.zoom = if self.zoom.0 > 1.01 { NO_ZOOM } else { closer(self.zoom, 2.5, at) };
                }
                if response.dragged() {
                    self.zoom.1 += response.drag_delta();
                }
                // Trascinandola non si perde: un bordo arriva al massimo dove stava lo schermo.
                let spare = ((still * self.zoom.0 - screen.size()) / 2.0).max(egui::Vec2::ZERO);
                self.zoom.1 = self.zoom.1.clamp(-spare, spare);
                if inside {
                    ui.ctx().set_cursor_icon(match self.zoom.0 > 1.01 {
                        true if response.dragged() => egui::CursorIcon::Grabbing,
                        true => egui::CursorIcon::ZoomOut,
                        false => egui::CursorIcon::ZoomIn,
                    });
                }
                let rect = egui::Rect::from_center_size(screen.center() + self.zoom.1, still * self.zoom.0);
                egui::Image::new(&texture).paint_at(ui, rect);
            }
            if let Some((_, _, name)) = &likeness {
                ui.painter().text(screen.center_top() + egui::vec2(0.0, 28.0), Align2::CENTER_CENTER, name, theme::bold_font(16.0), Color32::WHITE);
            }
            let hint = match self.once.is_some() {
                _ if self.zoom.0 > 1.01 => "",
                true => t!("Clic sulla foto per ingrandirla. Se la chiudi non potrai più riaprirla", "Click the photo to zoom in. Once closed, you can't open it again"),
                false => t!("Clic sulla foto per ingrandirla, fuori per chiudere", "Click the photo to zoom in, outside to close"),
            };
            let at = screen.center_bottom() - egui::vec2(0.0, 20.0);
            ui.painter().text(at, Align2::CENTER_CENTER, hint, egui::FontId::proportional(13.0), Color32::WHITE);
            let mut asked = (false, false, false);
            {
                let corner = egui::Rect::from_min_size(screen.right_top() + egui::vec2(-128.0, 12.0), egui::vec2(116.0, 32.0));
                let mut tools = ui.new_child(egui::UiBuilder::new().max_rect(corner).layout(egui::Layout::right_to_left(egui::Align::Center)));
                let shade = Some(Color32::from_white_alpha(40));
                if theme::icon_button_on(&mut tools, icon::X, t!("Chiudi (Esc)", "Close (Esc)"), Color32::WHITE, shade).clicked() {
                    asked.2 = true;
                }
                if self.once.is_some() {
                    return (response.clicked() && !inside, asked);
                }
                asked.0 = theme::icon_button_on(&mut tools, icon::DOWNLOAD_SIMPLE, t!("Salva in Download", "Save to Downloads"), Color32::WHITE, shade).clicked();
                asked.1 = theme::icon_button_on(&mut tools, icon::COPY, t!("Copia l'immagine", "Copy image"), Color32::WHITE, shade).clicked();
            }
            (response.clicked() && !inside, asked)
        });
        let (outside, (save, copy, close)) = response.inner;
        if save {
            let known = self.messages.iter().chain(self.shelves.values().flat_map(|s| &s.2)).find(|m| m.file == path);
            let title = likeness.as_ref().map(|l| &*l.2).or(self.open.as_ref().map(|c| &*c.title)).unwrap_or(t!("Foto", "Photo"));
            let name = known.map_or_else(|| tf!("Foto {}", "Photo {}", local(Timestamp::now().as_second(), "%Y-%m-%d %H.%M")), |m| saved_name(title, m));
            self.save_file(PathBuf::from(&path), Kind::Image, name);
        }
        if copy {
            self.copy_image(ui.ctx(), &path);
        }
        if outside || close {
            self.close_viewer();
        }
    }

    /// Il video a tutta finestra, con i suoi comandi.
    fn cinema(&mut self, ui: &mut Ui, path: &str) {
        if self.film.as_ref().is_none_or(|f| f.path != path) {
            // Un vocale in ascolto lascia il posto al video.
            if let Some(player) = self.player.as_ref().filter(|p| !p.paused()) {
                player.toggle();
            }
            self.film_opened(path);
            self.film = Film::open(path).inspect_err(|e| eprintln!("video: {e:#}")).ok();
        }
        let frame = self.film.as_mut().map(|f| f.frame(ui.ctx()));
        let (Some(film), Some(Ok(texture))) = (&mut self.film, frame) else {
            if self.once.is_some() {
                self.fail(t!("Questo video non si può leggere", "This video can't be read").into());
            } else {
                self.fail(t!("Piuma non sa leggere questo video: lo apro con il lettore del Mac", "Piuma can't read this video: opening it with the Mac's player").into());
                open_file(std::path::Path::new(path));
            }
            self.close_viewer();
            return;
        };
        if film.playing || texture.is_none() {
            ui.ctx().request_repaint_after(Duration::from_millis(16));
        }
        let screen = ui.ctx().content_rect();
        let once = self.once.is_some();
        let (mut close, mut save, mut other) = (false, false, false);
        egui::Area::new(egui::Id::unique("cinema")).order(egui::Order::Foreground).fixed_pos(screen.min).show(ui.ctx(), |ui| {
            let back = ui.allocate_rect(screen, egui::Sense::click());
            ui.painter().rect_filled(screen, 0.0, Color32::from_black_alpha(248));
            let room = egui::Rect::from_min_max(screen.min + egui::vec2(24.0, 52.0), screen.max - egui::vec2(24.0, 72.0));
            match &texture {
                Some(texture) => {
                    let size = texture.resolution_vec2();
                    let scale = (room.width() / size.x).min(room.height() / size.y);
                    egui::Image::new(texture).paint_at(ui, egui::Rect::from_center_size(room.center(), size * scale));
                }
                None => drop(ui.put(egui::Rect::from_center_size(room.center(), egui::vec2(28.0, 28.0)), egui::Spinner::new().color(Color32::WHITE))),
            }
            if back.clicked() {
                film.toggle();
            }
            let shade = Some(Color32::from_white_alpha(40));
            let corner = egui::Rect::from_min_size(screen.right_top() + egui::vec2(-128.0, 12.0), egui::vec2(116.0, 32.0));
            let mut tools = ui.new_child(egui::UiBuilder::new().max_rect(corner).layout(egui::Layout::right_to_left(egui::Align::Center)));
            close = theme::icon_button_on(&mut tools, icon::X, t!("Chiudi (Esc)", "Close (Esc)"), Color32::WHITE, shade).clicked();
            if !once {
                save = theme::icon_button_on(&mut tools, icon::DOWNLOAD_SIMPLE, t!("Salva in Download", "Save to Downloads"), Color32::WHITE, shade).clicked();
                other = theme::icon_button_on(&mut tools, icon::ARROW_SQUARE_OUT, t!("Apri con il lettore del Mac", "Open with the Mac's player"), Color32::WHITE, shade).clicked();
            }
            let bar = egui::Rect::from_min_max(egui::pos2(screen.left() + 24.0, screen.bottom() - 56.0), egui::pos2(screen.right() - 24.0, screen.bottom() - 16.0));
            let mut row = ui.new_child(egui::UiBuilder::new().max_rect(bar).layout(egui::Layout::left_to_right(egui::Align::Center)));
            let (glyph, name) = if film.playing { (icon::PAUSE, t!("Pausa (Spazio)", "Pause (Space)")) } else { (icon::PLAY, t!("Riproduci (Spazio)", "Play (Space)")) };
            if theme::icon_button_on(&mut row, glyph, name, Color32::WHITE, shade).clicked() {
                film.toggle();
            }
            let (glyph, name) = if film.muted { (icon::SPEAKER_SLASH, t!("Riattiva l'audio", "Unmute")) } else { (icon::SPEAKER_HIGH, t!("Togli l'audio", "Mute")) };
            if theme::icon_button_on(&mut row, glyph, name, Color32::WHITE, shade).clicked() {
                film.mute();
            }
            let (at, length) = (film.at(), film.length());
            let time = |s: f64| format!("{}:{:02}", s as u64 / 60, s as u64 % 60);
            let label = |ui: &mut Ui, text: String| ui.add(egui::Label::new(egui::RichText::new(text).size(13.0).color(Color32::WHITE)).selectable(false));
            label(&mut row, time(at));
            let (track, seek) = row.allocate_exact_size(egui::vec2((row.available_width() - 56.0).max(40.0), 24.0), egui::Sense::click_and_drag());
            let done = if length > 0.0 { (at / length).clamp(0.0, 1.0) as f32 } else { 0.0 };
            let line = egui::Rect::from_center_size(track.center(), egui::vec2(track.width(), 4.0));
            let head = egui::pos2(line.left() + line.width() * done, line.center().y);
            row.painter().rect_filled(line, 2.0, Color32::from_white_alpha(70));
            row.painter().rect_filled(egui::Rect::from_min_max(line.min, egui::pos2(head.x, line.bottom())), 2.0, Color32::WHITE);
            row.painter().circle_filled(head, if seek.hovered() || seek.dragged() { 8.0 } else { 6.0 }, Color32::WHITE);
            seek.widget_info(|| egui::WidgetInfo::slider(true, at, t!("Posizione nel video", "Position in the video")));
            if (seek.clicked() || seek.dragged())
                && let Some(pointer) = seek.interact_pointer_pos()
            {
                film.seek(f64::from(((pointer.x - line.left()) / line.width()).clamp(0.0, 1.0)) * length);
                ui.ctx().request_repaint_after(Duration::from_millis(30));
            }
            label(&mut row, time(length));
        });
        if save {
            let known = self.messages.iter().chain(self.shelves.values().flat_map(|s| &s.2)).find(|m| m.file == path);
            let title = self.open.as_ref().map_or(t!("Video", "Video"), |c| &c.title);
            let name = known.map_or_else(|| tf!("Video {}", "Video {}", local(Timestamp::now().as_second(), "%Y-%m-%d %H.%M")), |m| saved_name(title, m));
            self.save_file(PathBuf::from(path), Kind::Video, name);
        }
        if other {
            open_file(std::path::Path::new(path));
        }
        if close || other {
            self.close_viewer();
        }
        self.film_ad(ui);
    }

    /// Apre un indirizzo con il browser del Mac.
    fn browse(&mut self, url: &str) {
        let lower = url.to_ascii_lowercase();
        let url = if lower.starts_with("https://") || lower.starts_with("http://") { url.to_string() } else { format!("https://{url}") };
        if self.demo {
            self.toast = Some(Toast { text: tf!("Apro {url}", "Opening {url}"), failed: false, since: Instant::now() });
        } else if !crate::system::open_url(&url) {
            self.fail(t!("Il Mac non è riuscito ad aprire il link", "The Mac couldn't open the link").into());
        }
    }

    fn toast(&mut self, ui: &mut Ui) {
        let Some(toast) = &self.toast else { return };
        let life = Duration::from_secs(if toast.failed { 8 } else { 4 });
        let Some(left) = life.checked_sub(toast.since.elapsed()) else {
            self.toast = None;
            return;
        };
        ui.ctx().request_repaint_after(left);
        let t = Theme::of(ui);
        let fill = if toast.failed { Color32::from_rgb(0x8E, 0x1B, 0x12) } else if t.dark { Color32::from_rgb(0x42, 0x4E, 0x5B) } else { t.ink };
        let text = toast.text.clone();
        let area = egui::Area::new(egui::Id::unique("toast")).order(egui::Order::Foreground).anchor(Align2::CENTER_TOP, [0.0, 14.0]);
        let clicked = area
            .show(ui.ctx(), |ui| {
                Frame::new().fill(fill).corner_radius(CornerRadius::same(6)).inner_margin(egui::Margin::symmetric(14, 9)).show(ui, |ui| {
                    ui.set_max_width(420.0);
                    ui.label(egui::RichText::new(text).color(Color32::WHITE));
                });
            })
            .response
            .interact(egui::Sense::click())
            .clicked();
        if clicked {
            self.toast = None;
        }
    }

    fn capture(&mut self, ctx: &egui::Context) {
        let Some(shot) = &mut self.shot else { return };
        ctx.request_repaint();
        // L'immagine prende una finestra sola: la chiamata va disegnata dentro.
        ctx.set_embed_viewports(true);
        shot.frames += 1;
        if shot.frames != 30 {
            return;
        }
        let (path, close) = (shot.path.clone(), ctx.clone());
        ctx.request_screenshot(move |image| {
            let [w, h] = image.resolution();
            let bytes: Vec<u8> = image.pixels().iter().flat_map(|p| p.to_array()).collect();
            if let Err(e) = image::save_buffer(&path, &bytes, w as u32, h as u32, image::ColorType::Rgba8) {
                eprintln!("cattura non salvata: {e}");
            }
            close.send_viewport_cmd(egui::ViewportCommand::Close);
        });
    }
}

impl App {
    fn updated(&self) -> bool {
        matches!(self.hub.update.state(), update::State::Done(_))
    }

    fn draw(&mut self, ui: &mut Ui) {
        let focused = ui.input(|i| i.focused);
        #[cfg(not(target_os = "macos"))]
        crate::notify::set_active(focused);
        // Sul Mac il pulsante rosso nasconde la finestra: i messaggi continuano ad arrivare. Per uscire c'è Cmd Q.
        #[cfg(target_os = "macos")]
        if !self.demo && !self.updated() && ui.input(|i| i.viewport().close_requested()) {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.save_draft();
            if self.hub.calls.current().is_some() {
                // Nascondere Piuma nasconderebbe anche la chiamata.
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Minimized(true));
            } else {
                crate::notify::hide();
            }
        }
        // La versione nuova è al suo posto: si chiude questa, e riparte quella.
        if self.updated() && !self.demo {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
        }
        for path in self.hub.take_redrawn() {
            self.pictures.forget(&path);
        }
        self.pictures.collect(ui.ctx());
        if let Some((account, chat, file)) = self.giphy.collect() {
            match file {
                Ok(path) if self.open.as_ref().is_some_and(|o| o.account == account && o.id == chat) => {
                    self.attachments.push((path, false));
                    self.focus_input = true;
                }
                Ok(_) => {}
                Err(e) => self.fail(format!("{e:#}")),
            }
        }
        self.notices();
        let revision = self.hub.revision();
        if revision != self.seen {
            self.seen = revision;
            self.reload();
            if self.view == View::Chat && self.open.is_none() {
                self.view = self.waiting_account().map_or(View::Chat, View::Account);
            }
        }
        if let Some(id) = &self.awaited
            && let Some(msg) = self.messages.iter().find(|m| m.id == *id).cloned()
        {
            if msg.kind == Kind::Sticker {
                if self.open.clone().is_some_and(|chat| self.play_sticker(ui.ctx(), &chat, &msg)) {
                    self.awaited = None;
                }
            } else if !msg.file.is_empty() && crate::film::is_film(&msg.file) {
                self.photo = Some(msg.file.clone());
                self.awaited = None;
            }
        } else {
            self.awaited = None;
        }
        if self.player.as_ref().is_some_and(Player::finished) {
            self.play_next(ui.ctx());
        }
        // Le GIF non più a schermo si fermano e liberano la memoria.
        self.clips.retain(|_, clip| std::mem::take(&mut clip.used));
        self.keyboard(ui);
        self.presence(ui.ctx(), focused);
        let viewing = self.open.as_ref().filter(|_| focused && self.view == View::Chat).map(|c| (c.account.as_str(), c.id.as_str()));
        self.hub.set_viewing(viewing);
        // Leggere vuol dire averla davanti: con la finestra in secondo piano resta da leggere.
        if focused
            && self.view == View::Chat
            && let Some(chat) = self.open.clone()
            && chat.unread != 0
        {
            if self.hub.store.sends_receipts(chat.network) {
                self.act(&chat.account, Action::Read { chat: chat.id.clone() });
            } else {
                let _ = self.hub.store.set_unread(&chat.account, &chat.id, 0);
            }
            if let Some(open) = &mut self.open {
                open.unread = 0;
            }
            for row in self.chats.iter_mut().filter(|c| c.id == chat.id && c.account == chat.account) {
                row.unread = 0;
            }
        }

        let t = Theme::of(ui);
        egui::Panel::left("barra").exact_size(60.0).resizable(false).frame(Frame::new().fill(t.side)).show(ui, |ui| self.rail(ui));
        egui::Panel::left("elenco")
            .default_size(300.0)
            .size_range(232.0..=420.0)
            .show_separator_line(false)
            .frame(Frame::new().fill(t.side))
            .show(ui, |ui| self.sidebar(ui));
        if self.panel.is_some() {
            egui::Panel::right("pannello")
                .default_size(300.0)
                .size_range(260.0..=380.0)
                .show_separator_line(false)
                .frame(Frame::new().fill(t.side))
                .show(ui, |ui| self.side_panel(ui));
        }
        egui::CentralPanel::default().frame(Frame::new().fill(t.side).inner_margin(6)).show(ui, |ui| {
            // La conversazione sta in un riquadro staccato dai bordi.
            ui.painter().rect(ui.max_rect(), 12.0, t.page, egui::Stroke::new(1.0, t.line), egui::StrokeKind::Inside);
            match self.view.clone() {
                View::Chat => self.conversation(ui),
                View::Statuses(account) => self.statuses(ui, &account),
                View::General => self.general(ui),
                View::Account(account) => self.account(ui, &account),
                View::TelegramKeys => self.telegram_keys(ui),
            }
        });
        self.viewer(ui);
        self.whisper_offer(ui);
        self.microphone_answer(ui);
        self.guide_card(ui);
        self.question_card(ui);
        self.blocked_card(ui);
        self.call_card(ui);
        self.toast(ui);
        self.capture(&ui.ctx().clone());
    }
}

/// Quanto è ingrandita una foto appena aperta: per niente, e al centro.
const NO_ZOOM: (f32, egui::Vec2) = (1.0, egui::Vec2::ZERO);

/// Ingrandisce tenendo fermo il punto sotto il puntatore. `at` è la sua distanza dal centro dello schermo.
fn closer((zoom, shift): (f32, egui::Vec2), by: f32, at: egui::Vec2) -> (f32, egui::Vec2) {
    let new = (zoom * by).clamp(1.0, 8.0);
    (new, at - (at - shift) * (new / zoom))
}

impl eframe::App for App {
    /// Con Piuma ridotta o nascosta non si disegna niente: durante una chiamata sì, perché ha una finestra sua.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let hidden = ctx.input(|i| i.viewport().visible() == Some(false));
        if hidden && self.hub.calls.current().is_some() {
            ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, egui::ViewportCommand::RequestPaintWhileHidden);
        }
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        self.draw(ui);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.save_draft();
        self.close_viewer();
        crate::update::relaunch(&self.hub);
    }
}

/// Apre con l'app predefinita del Mac. Il percorso è sempre assoluto, quindi non può sembrare un'opzione.
/// Un nome leggibile: quello del documento, oppure chat e momento.
fn saved_name(title: &str, msg: &Msg) -> String {
    let own = msg.text.lines().next().unwrap_or_default();
    let stem = if msg.kind == Kind::Document && !own.is_empty() {
        PathBuf::from(clean(own)).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
    } else {
        format!("{} {}", clean(title), local(msg.ts, "%Y-%m-%d %H.%M"))
    };
    if stem.trim().is_empty() { msg.kind.label().into() } else { stem }
}

/// Il nome arriva da altri: niente cartelle, file nascosti o caratteri di controllo.
fn clean(name: &str) -> String {
    let name: String = name.chars().map(|c| if c.is_control() || "/\\:<>\"|?*".contains(c) { ' ' } else { c }).take(100).collect();
    name.trim_start_matches(|c: char| c == '.' || c.is_whitespace()).trim_end_matches(|c: char| c == '.' || c.is_whitespace()).into()
}

/// Salva senza mai sovrascrivere; restituisce il nome usato.
fn save_in(folder: &std::path::Path, source: &std::path::Path, kind: Kind, stem: &str) -> anyhow::Result<String> {
    let extension = source.extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_else(|| "bin".into());
    let voice = matches!(kind, Kind::Voice | Kind::Audio) && matches!(extension.as_str(), "ogg" | "opus" | "oga")
        // Senza ffmpeg, fuori dal Mac, il vocale si salva com'è.
        && (crate::system::MAC || crate::system::find("ffmpeg").is_some());
    let extension = if voice { "m4a".into() } else { extension };
    let name = (1..).map(|n| if n == 1 { format!("{stem}.{extension}") } else { format!("{stem} {n}.{extension}") });
    let name = name.into_iter().find(|n| !folder.join(n).exists()).unwrap_or_default();
    let target = folder.join(&name);
    if voice {
        audio::voice_to_m4a(source, &target)?;
    } else {
        std::fs::copy(source, &target)?;
    }
    quarantine(&target);
    Ok(name)
}

use crate::system::{open_file, quarantine};

fn local(ts: i64, format: &str) -> String {
    if ts <= 0 {
        return String::new();
    }
    Timestamp::from_second(ts).map(|t| t.to_zoned(TimeZone::system()).strftime(format).to_string()).unwrap_or_default()
}

/// "Oggi", "Ieri", "Lunedì" o la data.
fn day(ts: i64) -> String {
    let Ok(then) = Timestamp::from_second(ts) else { return String::new() };
    let (then, today) = (then.to_zoned(TimeZone::system()).date(), Timestamp::now().to_zoned(TimeZone::system()).date());
    let days = (today - then).get_days();
    const WEEK: [(&str, &str); 7] = [
        ("Lunedì", "Monday"), ("Martedì", "Tuesday"), ("Mercoledì", "Wednesday"), ("Giovedì", "Thursday"),
        ("Venerdì", "Friday"), ("Sabato", "Saturday"), ("Domenica", "Sunday"),
    ];
    const MONTHS: [(&str, &str); 12] = [
        ("gennaio", "January"), ("febbraio", "February"), ("marzo", "March"), ("aprile", "April"), ("maggio", "May"),
        ("giugno", "June"), ("luglio", "July"), ("agosto", "August"), ("settembre", "September"), ("ottobre", "October"),
        ("novembre", "November"), ("dicembre", "December"),
    ];
    match days {
        0 => t!("Oggi", "Today").into(),
        1 => t!("Ieri", "Yesterday").into(),
        2..=6 => {
            let (it, en) = WEEK[then.weekday().to_monday_zero_offset() as usize];
            t!(it, en).into()
        }
        _ => {
            let (it, en) = MONTHS[then.month() as usize - 1];
            format!("{} {} {}", then.day(), t!(it, en), then.year())
        }
    }
}

/// Il giorno dentro una frase: in inglese i giorni della settimana restano maiuscoli.
fn day_inside(ts: i64) -> String {
    match day(ts) {
        name if !crate::lang::english() || matches!(name.as_str(), "Today" | "Yesterday") => name.to_lowercase(),
        name => name,
    }
}

/// "In linea" o l'ultimo accesso; `whole` se non c'è già un titolo che lo dice. Vuoto se non si sa.
fn presence(live: &Live, whole: bool) -> String {
    if live.here() {
        return t!("In linea", "Online").into();
    }
    if let Some(seen) = live.online.then_some(live.expires).or(live.last_seen) {
        let time = local(seen, "%H:%M");
        return if whole { tf!("Ultimo accesso {} alle {time}", "Last seen {} at {time}", day_inside(seen)) } else { tf!("{} alle {time}", "{} at {time}", day(seen)) };
    }
    match live.vague {
        Some(Vague::Recently) if whole => t!("Ultimo accesso di recente", "Last seen recently").into(),
        Some(Vague::Week) if whole => t!("Ultimo accesso in settimana", "Last seen within a week").into(),
        Some(Vague::Month) if whole => t!("Ultimo accesso nell'ultimo mese", "Last seen within a month").into(),
        Some(Vague::Recently) => t!("Di recente", "Recently").into(),
        Some(Vague::Week) => t!("In settimana", "Within a week").into(),
        Some(Vague::Month) => t!("Nell'ultimo mese", "Within a month").into(),
        None => String::new(),
    }
}

/// Ora per oggi, giorno per questa settimana, data altrimenti.
fn short_time(ts: i64) -> String {
    match day(ts).as_str() {
        "" => String::new(),
        "Oggi" | "Today" => local(ts, "%H:%M"),
        name if !name.contains(' ') => day_inside(ts),
        _ => local(ts, "%d/%m/%y"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;
    use eframe::egui::{Event, PointerButton, Pos2, RawInput, Rect, pos2, vec2};

    struct Bench {
        ctx: egui::Context,
        app: App,
        time: f64,
        _runtime: tokio::runtime::Runtime,
    }

    impl Bench {
        fn new() -> Self {
            let store = Store::in_memory().unwrap();
            demo::fill(&store).unwrap();
            let ctx = egui::Context::default();
            let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
            let hub = Hub::new(store, std::env::temp_dir(), ctx.clone());
            demo::animate(&hub);
            let mut app = App::new(&ctx, hub, runtime.handle().clone(), true);
            app.stage("vario", None);
            let mut bench = Self { ctx, app, time: 0.0, _runtime: runtime };
            bench.frames(4);
            bench
        }

        fn send(&mut self, mut events: Vec<Event>, modifiers: Modifiers) -> Duration {
            self.time += 0.05;
            if !events.is_empty() {
                events.insert(0, Event::ModifiersChanged(modifiers));
            }
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1080.0, 720.0))),
                time: Some(self.time),
                focused: true,
                events,
                ..Default::default()
            };
            let mut output = self.ctx.clone().run_ui(input, |ui| self.app.draw(ui));
            output.textures_delta.clear();
            output.viewport_output[&egui::ViewportId::ROOT].repaint_delay
        }

        fn frames(&mut self, count: usize) -> Duration {
            (0..count).map(|_| self.send(Vec::new(), Modifiers::NONE)).last().unwrap()
        }

        fn key(&mut self, key: Key, modifiers: Modifiers) {
            for pressed in [true, false] {
                self.send(vec![Event::Key { key, physical_key: None, pressed, repeat: false, modifiers }], modifiers);
            }
            self.frames(2);
        }

        fn text(&mut self, text: &str) {
            self.send(vec![Event::Text(text.into())], Modifiers::NONE);
        }

        fn click(&mut self, pos: Pos2) {
            self.send(vec![Event::PointerMoved(pos)], Modifiers::NONE);
            for pressed in [true, false] {
                let event = Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
                self.send(vec![event], Modifiers::NONE);
            }
            self.frames(3);
        }

        fn last(&self) -> &Msg {
            self.app.messages.last().unwrap()
        }
    }

    #[test]
    fn i_due_punti_scelgono_un_emoji_e_invio_non_spedisce() {
        let mut bench = Bench::new();
        bench.app.input.clear();
        bench.app.focus_input = true;
        bench.frames(3);
        let before = bench.app.messages.len();
        bench.text("uffa :sad");
        bench.frames(2);
        assert!(bench.app.emoji_list.is_some());
        bench.key(Key::Enter, Modifiers::NONE);
        assert_eq!(bench.app.input, "uffa 😢 ");
        assert_eq!(bench.app.messages.len(), before, "Invio sceglie, non spedisce");
        // Si continua a scrivere dopo l'emoji, e con i due punti finali si mette da sola.
        bench.text("e :pizza:");
        bench.frames(2);
        assert_eq!(bench.app.input, "uffa 😢 e 🍕 ");
        // Con Esc l'elenco si chiude, e Invio torna a spedire.
        bench.text(":sad");
        bench.frames(2);
        bench.key(Key::Escape, Modifiers::NONE);
        assert!(bench.app.emoji_list.is_none());
        bench.key(Key::Enter, Modifiers::NONE);
        bench.frames(3);
        assert_eq!(bench.app.input, "", "ora Invio spedisce");
        assert!(bench.app.messages.iter().any(|m| m.text == "uffa 😢 e 🍕 :sad"));
    }

    #[test]
    fn un_tocco_fa_suonare_lo_sticker_e_un_altro_lo_ferma() {
        let mut bench = Bench::new();
        // Una cartella propria: il suono all'inizio manca, poi arriva, ed è muto per non disturbare.
        let folder = std::env::temp_dir().join(format!("piuma-suona-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("a.webp"), crate::sticker::demo().unwrap()).unwrap();
        let silence = folder.join("zitto.wav");
        std::fs::write(&silence, crate::audio::wav(&vec![0; 48_000 * 9], 48_000)).unwrap();
        let chat = bench.app.open.clone().unwrap();
        let (raw, name) = crate::whatsapp::demo_sticker();
        let msg = |id: &str, raw| Msg { id: id.into(), ts: jiff::Timestamp::now().as_second(), kind: Kind::Sticker, file: folder.join("a.webp").to_string_lossy().into(), raw, sender: "Anna Rossi".into(), ..Default::default() };
        for (id, raw) in [("muto", Vec::new()), ("suona", raw)] {
            bench.app.hub.store.put_message(&chat.account, &chat.id, &msg(id, raw), false).unwrap();
        }
        bench.app.hub.changed();
        bench.frames(2);
        let place = |b: &mut Bench, id: &str| {
            b.app.scroll_to = Some(id.into());
            // L'immagine si legge in un altro filo.
            for _ in 0..20 {
                b.frames(3);
                std::thread::sleep(Duration::from_millis(20));
            }
            b.ctx.read_response(egui::Id::unique(("adesivo in chat", &id.to_string()))).map(|r| r.rect.center()).unwrap()
        };
        let at = place(&mut bench, "suona");
        bench.click(at);
        bench.frames(2);
        assert!(bench.app.player.is_none(), "il suono non c'è ancora");
        assert_eq!(bench.app.awaited.as_deref(), Some("suona"));
        crate::audio::to_clip(&silence, &folder.join(crate::actions::sound_file(&name)), 9.9).unwrap();
        bench.frames(2);
        assert!(bench.app.awaited.is_none());
        // Senza un'uscita audio il suono finisce appena parte: non c'è niente da fermare.
        if crate::devices::speaker().is_ok() {
            assert_eq!(bench.app.player.as_ref().map(|p| p.id.as_str()), Some("suona"), "appena arriva parte da solo");
            bench.click(at);
            bench.frames(2);
            assert!(bench.app.player.is_none(), "un altro tocco lo ferma");
        }
        let at = place(&mut bench, "muto");
        bench.click(at);
        bench.frames(2);
        assert!(bench.app.player.is_none() && bench.app.awaited.is_none(), "uno sticker senza suono resta com'era");
        let _ = std::fs::remove_dir_all(folder);
    }

    #[test]
    fn doppio_clic_sulla_riga_risponde() {
        let mut bench = Bench::new();
        bench.app.stage("sopra", None);
        bench.frames(40);
        // Lo spazio vuoto a destra di un messaggio ricevuto.
        let empty = pos2(980.0, 212.0);
        bench.click(empty);
        assert!(bench.app.reply.is_none(), "un clic solo non basta");
        bench.frames(20);
        for _ in 0..2 {
            for pressed in [true, false] {
                bench.send(vec![Event::PointerButton { pos: empty, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE }], Modifiers::NONE);
            }
        }
        bench.frames(2);
        assert!(bench.app.reply.is_some());
    }

    #[test]
    fn il_pulsante_riporta_all_ultimo_messaggio() {
        let mut bench = Bench::new();
        bench.app.stage("sopra", None);
        bench.frames(40);
        let end = bench.app.read_to;
        // Un messaggio arrivato mentre si legge più su non conta come visto.
        bench.app.read_to = 1;
        bench.frames(3);
        assert_eq!(bench.app.read_to, 1, "si è ancora in alto");
        let button = pos2(1080.0 - 6.0 - 40.0, 624.0);
        bench.click(button);
        bench.frames(60);
        assert_eq!(bench.app.read_to, bench.last().ts, "il clic porta in fondo");
        assert!(end <= bench.last().ts);
    }

    #[test]
    fn le_impostazioni_hanno_una_scheda_per_account() {
        let mut bench = Bench::new();
        bench.click(pos2(30.0, 692.0));
        assert_eq!(bench.app.view, View::General);
        bench.app.form.name = "a metà".into();
        // Gli argomenti stanno in alto nel menu, gli account sotto.
        bench.click(pos2(470.0, 316.0));
        assert_eq!(bench.app.view, View::Account(bench.app.accounts[0].id.clone()));
        assert!(bench.app.form.name.is_empty());
        bench.app.form.name = "a metà".into();
        bench.click(pos2(470.0, 164.0));
        assert_eq!((&bench.app.view, bench.app.topic), (&View::General, settings::Topic::Alerts));
        assert!(bench.app.form.name.is_empty());
        // L'ingranaggio riporta all'inizio.
        bench.click(pos2(30.0, 692.0));
        assert_eq!(bench.app.topic, settings::Topic::General);
    }

    #[test]
    fn la_chiocciola_propone_tutti_e_le_persone() {
        let mut b = Bench::new();
        let group = b.app.chats.iter().find(|c| c.is_group()).cloned().unwrap();
        b.app.open_chat(group);
        b.frames(4);
        b.text("Ciao @");
        b.frames(2);
        // La prima proposta è tutto il gruppo.
        b.key(Key::Enter, Modifiers::NONE);
        assert_eq!(b.app.input, "Ciao @all ");
        b.text("@mar");
        b.frames(2);
        b.key(Key::Enter, Modifiers::NONE);
        assert!(b.app.input.starts_with("Ciao @all @Marco Bianchi"), "{}", b.app.input);
    }

    #[test]
    fn emoji_sticker_e_gif_stanno_in_un_menu() {
        let mut b = Bench::new();
        let chat = |b: &Bench, network| b.app.chats.iter().find(|c| c.network == network).cloned().unwrap();
        let whatsapp = chat(&b, Network::WhatsApp);
        b.app.open_chat(whatsapp);
        b.app.show_panel(Panel::Stickers);
        b.frames(3);
        assert_eq!(b.app.panel, Some(Panel::Stickers));
        // Lo sticker da creare si vede con le sue scelte, e chiudendo il pannello si azzera.
        b.app.form.sticker = Some((std::env::temp_dir().join("gif-piuma-demo.mp4"), Noise::Own));
        b.frames(3);
        assert!(b.app.form.sticker.is_some());
        b.app.show_panel(Panel::Stickers);
        assert!(b.app.form.sticker.is_none());
        // Su Telegram gli sticker non ci sono: si torna alle emoji.
        let telegram = chat(&b, Network::Telegram);
        b.app.open_chat(telegram);
        b.app.show_panel(Panel::Stickers);
        b.frames(3);
        assert_eq!(b.app.panel, Some(Panel::Emoji));
    }

    #[test]
    fn una_chiamata_in_arrivo_non_blocca_la_finestra() {
        let mut b = Bench::new();
        b.app.stage("chiamata", None);
        b.frames(4);
        assert!(b.app.hub.calls.current().is_some());
        b.text("ciao");
        b.frames(2);
        assert_eq!(b.app.input, "ciao", "si continua a scrivere mentre squilla");
    }

    #[test]
    fn un_link_si_apre_dal_testo_e_dalla_sua_anteprima() {
        let mut b = Bench::new();
        let chat = b.app.open.clone().unwrap();
        let msg = Msg { id: "link".into(), ts: Timestamp::now().as_second() + 5, text: "www.esempio.it/pagina".into(), sender: "Anna Rossi".into(), ..Default::default() };
        b.app.hub.store.put_message(&chat.account, &chat.id, &msg, false).unwrap();
        b.app.hub.changed();
        b.frames(6);
        // L'ultima bolla sta sopra al campo: si prova a salire finché si trova il link.
        for y in 0..60 {
            b.click(pos2(430.0, 660.0 - 4.0 * y as f32));
            if b.app.toast.is_some() {
                break;
            }
        }
        assert_eq!(b.app.toast.as_ref().map(|t| t.text.as_str()), Some("Apro https://www.esempio.it/pagina"));
    }

    #[test]
    fn la_finestrella_della_chiamata_si_sposta() {
        let mut b = Bench::new();
        for scene in ["chiamata", "video-piccolo"] {
            if let Some(call) = b.app.hub.calls.current() {
                b.app.hub.calls.hang(&call);
            }
            b.app.stage(scene, None);
            b.frames(4);
            let place = |b: &Bench| b.ctx.memory(|m| m.area_rect(egui::Id::unique("chiamata"))).unwrap();
            let before = place(&b);
            let button = |pos, pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
            // Si prende dal nome, dove viene naturale.
            let grip = pos2(before.left() + 110.0, before.bottom() - 36.0);
            b.send(vec![Event::PointerMoved(grip)], Modifiers::NONE);
            b.send(vec![button(grip, true)], Modifiers::NONE);
            for step in 1..=4 {
                b.send(vec![Event::PointerMoved(grip + vec2(-30.0, 40.0) * step as f32)], Modifiers::NONE);
            }
            b.send(vec![button(grip + vec2(-120.0, 160.0), false)], Modifiers::NONE);
            b.frames(3);
            let moved = place(&b).min - before.min;
            assert!((moved - vec2(-120.0, 160.0)).length() < 3.0, "{scene}: {moved:?}");
            // Lanciata fuori dal bordo, resta tutta visibile.
            let grip = grip + moved;
            b.send(vec![Event::PointerMoved(grip)], Modifiers::NONE);
            b.send(vec![button(grip, true)], Modifiers::NONE);
            b.send(vec![Event::PointerMoved(grip + vec2(-40.0, 0.0))], Modifiers::NONE);
            b.send(vec![Event::PointerMoved(pos2(-900.0, 60.0))], Modifiers::NONE);
            b.send(vec![button(pos2(-900.0, 60.0), false)], Modifiers::NONE);
            b.frames(3);
            assert!(place(&b).left() >= 0.0 && place(&b).top() >= 0.0, "{scene}: {:?}", place(&b));
            b.ctx.memory_mut(|m| m.reset_areas());
        }
    }

    #[test]
    fn il_tasto_destro_su_una_foto_apre_il_menu() {
        let mut b = Bench::new();
        let account = b.app.open.clone().unwrap().account;
        // Una chat con una foto e basta: se si apre un menu, l'ha aperto la foto.
        let file = std::env::temp_dir().join("piuma-demo.jpg").to_string_lossy().into_owned();
        let photo = Msg { id: "FOTO".into(), ts: 100, sender: "39000@s.whatsapp.net".into(), kind: Kind::Image, file, status: 2, ..Default::default() };
        b.app.hub.store.put_message(&account, "39000@s.whatsapp.net", &photo, false).unwrap();
        let chat = b.app.hub.store.chat(&account, "39000@s.whatsapp.net").unwrap();
        b.app.open_chat(chat);
        for _ in 0..30 {
            // Le immagini si caricano in un altro thread.
            std::thread::sleep(Duration::from_millis(15));
            b.frames(1);
        }
        let screen = b.ctx.content_rect();
        let mut opened = 0;
        for step in 0..14 {
            let pos = pos2(screen.left() + 480.0, screen.bottom() - 90.0 - 40.0 * step as f32);
            let button = |pressed| Event::PointerButton { pos, button: PointerButton::Secondary, pressed, modifiers: Modifiers::NONE };
            b.send(vec![Event::PointerMoved(pos)], Modifiers::NONE);
            b.send(vec![button(true)], Modifiers::NONE);
            b.send(vec![button(false)], Modifiers::NONE);
            b.frames(2);
            opened += i32::from(egui::Popup::is_any_open(&b.ctx));
            egui::Popup::close_all(&b.ctx);
            b.frames(1);
        }
        assert!(opened >= 3, "aperto {opened} volte");
    }

    #[test]
    fn ingrandendo_resta_fermo_il_punto_sotto_il_puntatore() {
        let at = vec2(100.0, -40.0);
        let (zoom, shift) = closer(NO_ZOOM, 2.5, at);
        assert_eq!(zoom, 2.5);
        // Il punto della foto che stava sotto il puntatore ci sta ancora.
        assert!((shift + at * zoom - at).length() < 0.01);
        assert_eq!(closer((2.0, vec2(9.0, 9.0)), 0.01, vec2(0.0, 0.0)).0, 1.0);
        assert_eq!(closer((6.0, vec2(0.0, 0.0)), 9.0, vec2(0.0, 0.0)).0, 8.0);
    }

    #[test]
    fn un_clic_ingrandisce_la_foto_e_uno_fuori_la_chiude() {
        let mut b = Bench::new();
        // Un file suo: quello della dimostrazione lo riscrivono anche le altre prove.
        let file = std::env::temp_dir().join(format!("piuma-zoom-{}.png", std::process::id()));
        image::RgbImage::new(900, 600).save(&file).unwrap();
        let path = file.to_string_lossy().into_owned();
        b.app.photo = Some(path.clone());
        for _ in 0..200 {
            // Le immagini si caricano in un altro thread.
            std::thread::sleep(Duration::from_millis(15));
            b.frames(1);
            if b.app.pictures.get(&b.ctx.clone(), &path, 1600).is_ok_and(|t| t.is_some()) {
                break;
            }
        }
        let click = |b: &mut Bench, pos| {
            let button = |pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
            b.send(vec![Event::PointerMoved(pos)], Modifiers::NONE);
            b.send(vec![button(true)], Modifiers::NONE);
            b.send(vec![button(false)], Modifiers::NONE);
            b.frames(2);
        };
        let middle = b.ctx.content_rect().center();
        click(&mut b, middle);
        assert_eq!(b.app.zoom.0, 2.5);
        click(&mut b, middle);
        assert_eq!(b.app.zoom, NO_ZOOM);
        assert!(b.app.photo.is_some());
        click(&mut b, pos2(4.0, 4.0));
        assert!(b.app.photo.is_none());
        let _ = std::fs::remove_file(file);
    }

    #[test]
    fn segnata_da_leggere_resta_da_leggere() {
        let mut b = Bench::new();
        let chat = b.app.open.clone().unwrap();
        b.app.act(&chat.account, Action::MarkUnread { chat: chat.id.clone() });
        b.frames(6);
        assert_eq!(b.app.hub.store.chat(&chat.account, &chat.id).unwrap().unread, -1);
        assert!(b.app.open.is_none(), "restando aperta tornerebbe letta");
    }

    #[test]
    fn le_chat_fissate_si_riordinano_trascinandole() {
        let mut b = Bench::new();
        let others: Vec<_> = b.app.chats.iter().filter(|c| !c.pinned).take(3).cloned().collect();
        for chat in &others {
            b.app.hub.store.set_pinned(&chat.account, &chat.id, true).unwrap();
        }
        b.app.reload();
        b.frames(3);
        let titles = |b: &Bench| b.app.chats.iter().take(4).map(|c| c.title.clone()).collect::<Vec<_>>();
        let before = titles(&b);
        // Dalla prima casella alla terza.
        let (from, to) = (pos2(110.0, 100.0), pos2(300.0, 100.0));
        b.send(vec![Event::PointerMoved(from)], Modifiers::NONE);
        b.send(vec![Event::PointerButton { pos: from, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }], Modifiers::NONE);
        for step in 1..=5 {
            b.send(vec![Event::PointerMoved(from + (to - from) * (step as f32 / 5.0))], Modifiers::NONE);
        }
        b.send(vec![Event::PointerButton { pos: to, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }], Modifiers::NONE);
        b.frames(3);
        assert_eq!(titles(&b), [&before[1], &before[2], &before[0], &before[3]].map(String::clone));
        // Un messaggio nuovo non le rimescola.
        b.app.reload();
        assert_eq!(titles(&b)[2], before[0]);
    }

    #[test]
    fn salvare_non_sovrascrive_e_non_esce_dalla_cartella() {
        let folder = std::env::temp_dir().join(format!("piuma-salvati-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let source = folder.join("origine.pdf");
        std::fs::write(&source, b"prova").unwrap();
        let msg = Msg { kind: Kind::Document, text: "../../.zshrc.pdf".into(), ..Default::default() };
        let name = saved_name("Anna", &msg);
        assert!(!name.contains('/') && !name.starts_with('.'), "{name}");
        assert_eq!(save_in(&folder, &source, Kind::Document, "Preventivo").unwrap(), "Preventivo.pdf");
        assert_eq!(save_in(&folder, &source, Kind::Document, "Preventivo").unwrap(), "Preventivo 2.pdf");
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn si_scrive_si_invia_e_si_corregge_dalla_tastiera() {
        let mut b = Bench::new();
        b.text("Arrivo");
        b.key(Key::Enter, Modifiers::NONE);
        assert_eq!((b.last().text.as_str(), b.last().from_me), ("Arrivo", true));
        assert_eq!(b.app.input, "", "Invio non deve lasciare una riga vuota");

        b.key(Key::ArrowUp, Modifiers::NONE);
        assert_eq!(b.app.input, "Arrivo");
        b.text(" subito");
        b.key(Key::Enter, Modifiers::NONE);
        assert_eq!((b.last().text.as_str(), b.last().edited), ("Arrivo subito", true));

        let sent = b.app.messages.len();
        b.key(Key::Enter, Modifiers::NONE);
        assert_eq!(b.app.messages.len(), sent, "un campo vuoto non invia nulla");
    }

    #[test]
    fn la_bozza_resta_nella_sua_chat() {
        let mut b = Bench::new();
        let first = b.app.open.clone().unwrap();
        b.text("a metà");
        b.key(Key::ArrowDown, Modifiers::COMMAND);
        let second = b.app.open.clone().unwrap();
        assert_ne!((&first.account, &first.id), (&second.account, &second.id));
        assert_ne!(b.app.input, "a metà");
        b.key(Key::ArrowUp, Modifiers::COMMAND);
        assert_eq!(b.app.open.as_ref().unwrap().id, first.id);
        assert_eq!(b.app.input, "a metà");
    }

    #[test]
    fn un_clic_su_un_account_mostra_solo_le_sue_chat() {
        let mut b = Bench::new();
        assert!(b.app.chats.iter().any(|c| c.account != b.app.chats[0].account));
        // Secondo account nella barra.
        b.click(pos2(30.0, 266.0));
        let wanted = b.app.accounts[1].id.clone();
        assert_eq!(b.app.filter.as_deref(), Some(wanted.as_str()));
        assert!(!b.app.chats.is_empty() && b.app.chats.iter().all(|c| c.account == wanted));
        b.click(pos2(180.0, 160.0));
        assert_eq!(b.app.open.as_ref().unwrap().account, wanted);
    }

    #[test]
    fn ogni_schermata_si_disegna_e_a_riposo_non_si_ridisegna() {
        let mut b = Bench::new();
        for scene in ["", "info", "gruppo", "reazioni", "invio", "risposta", "nuovo", "sondaggio", "stati", "account", "vuoto", "telegram", "community", "tggruppo", "media", "gif", "audio", "allegato"] {
            b.app.stage(scene, None);
            b.time += 5.0;
            let mut delay = b.frames(6);
            // Le immagini si caricano in un altro thread.
            for _ in 0..40 {
                if delay >= Duration::from_millis(200) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
                b.time += 1.0;
                delay = b.frames(1);
            }
            assert!(delay >= Duration::from_millis(200), "{scene}: {delay:?} {:?}", b.ctx.repaint_causes());
        }
        for panel in [Panel::Search, Panel::Starred, Panel::Emoji, Panel::Stickers, Panel::Gifs, Panel::Forward("vario-7".into()), Panel::Shelf(Shelf::Documents), Panel::Shelf(Shelf::Links), Panel::AddMembers, Panel::NewGroup, Panel::Contact, Panel::Gifs] {
            b.app.stage("vario", None);
            b.app.show_panel(panel);
            b.frames(3);
        }
    }

    #[test]
    fn in_chiamata_l_elenco_dei_dispositivi_si_vede_intero() {
        let mut b = Bench::new();
        let height = |b: &Bench| b.ctx.memory(|m| m.area_rect(egui::Id::unique("chiamata"))).unwrap().height();
        b.app.stage("video-dispositivi", None);
        b.app.call_devices = false;
        b.frames(4);
        let closed = height(&b);
        b.app.call_devices = true;
        b.frames(6);
        assert!(height(&b) - closed > 250.0, "{} {closed}", height(&b));
    }

    #[test]
    fn sotto_l_ultimo_letto_c_e_l_ora() {
        let mut b = Bench::new();
        b.app.stage("letto", None);
        b.frames(4);
        assert_eq!(b.app.readers.keys().collect::<Vec<_>>(), ["letto-demo"]);
        assert_eq!(b.app.messages.last().unwrap().read.len(), 1);
        // Se poi risponde, l'ora resta solo nel menu.
        let chat = b.app.open.clone().unwrap();
        let answer = Msg { id: "risposta".into(), ts: Timestamp::now().as_second() + 5, text: "A dopo".into(), ..Default::default() };
        b.app.hub.store.put_message(&chat.account, &chat.id, &answer, false).unwrap();
        b.app.reload_messages();
        assert!(b.app.readers.is_empty());
        assert!(b.app.messages.iter().any(|m| m.read.len() == 1));
    }

    #[test]
    fn in_linea_vale_finche_lo_dice_telegram() {
        let now = Timestamp::now().as_second();
        let live = |online, expires| Live { online, expires, ..Default::default() };
        assert_eq!(presence(&live(true, 0), true), "In linea");
        assert_eq!(presence(&live(true, now + 60), true), "In linea");
        assert!(presence(&live(true, now - 60), true).starts_with("Ultimo accesso"));
        assert_eq!(presence(&live(false, 0), true), "");
        let hub = Hub::new(Store::in_memory().unwrap(), std::env::temp_dir(), Default::default());
        hub.update_live("tg-1", "7", |l| *l = live(true, now + 60));
        let member = |id: &str, online, me| crate::hub::Member { id: id.into(), online, me, ..Default::default() };
        assert!(hub.is_online("tg-1", "7") && !hub.is_online("tg-1", "8") && !hub.is_online("tg-2", "7"));
        assert!(hub.here("tg-1", &member("7", false, false)) && hub.here("tg-1", &member("8", true, false)));
        assert!(!hub.here("tg-1", &member("7", true, true)), "chi guarda non si conta");
        hub.update_live("tg-1", "7", |l| l.expires = now - 1);
        assert!(!hub.is_online("tg-1", "7"));
        assert_eq!(presence(&Live { vague: Some(Vague::Week), ..Default::default() }, false), "In settimana");
    }

    #[test]
    fn chi_ha_una_bozza_sta_in_cima() {
        let mut b = Bench::new();
        // Quante chat senza bozza stanno sopra questa, tra quelle non fissate.
        let above = |b: &Bench, id: &str| b.app.chats.iter().filter(|c| !c.pinned).take_while(|c| c.id != id).filter(|c| c.draft.is_empty()).count();
        let last = b.app.chats.iter().rfind(|c| !c.pinned && c.draft.is_empty() && !c.is_channel()).cloned().unwrap();
        assert!(above(&b, &last.id) > 0);
        b.app.open_chat(last.clone());
        b.frames(4);
        b.text("Volevo dirti");
        b.frames(2);
        b.app.reload();
        assert_eq!(above(&b, &last.id), 0);
        // Senza più niente di scritto torna al suo posto.
        b.app.input.clear();
        b.app.save_draft();
        b.app.reload();
        assert!(above(&b, &last.id) > 0);
    }

    #[test]
    fn i_tasti_dei_formati_mentre_si_scrive() {
        let mut b = Bench::new();
        let chat = b.app.chats[0].clone();
        b.app.open_chat(chat);
        b.frames(4);
        b.key(Key::B, Modifiers::COMMAND);
        b.text("ciao");
        b.frames(2);
        assert_eq!(b.app.input, "*ciao*");
        // Come arrivano ⌘⇧7, 8 e 9 da una tastiera italiana: ⇧7 è "/", gli altri due non hanno un nome.
        for (key, physical, text) in [(Key::Slash, Key::Num7, "1. latte"), (Key::Num8, Key::Num8, "- latte"), (Key::Num9, Key::Num9, "> latte")] {
            b.app.input = "latte".into();
            let modifiers = Modifiers::COMMAND | Modifiers::SHIFT;
            b.send(vec![Event::Key { key, physical_key: Some(physical), pressed: true, repeat: false, modifiers }], modifiers);
            assert_eq!(b.app.input, text);
        }
        b.app.input.clear();
        b.text("- pane");
        b.frames(1);
        b.key(Key::Enter, Modifiers::SHIFT);
        assert_eq!(b.app.input, "- pane\n- ");
        b.text("latte");
        b.frames(1);
        assert_eq!(b.app.input, "- pane\n- latte");
    }

    #[test]
    fn il_testo_di_un_messaggio_si_seleziona() {
        let mut b = Bench::new();
        b.app.stage("formati", None);
        // La chat scorre in fondo un po' alla volta: si comincia quando è ferma.
        let place = |b: &Bench| b.ctx.read_response(egui::Id::unique(("testo", "formati-2"))).map(|r| r.rect);
        let (mut rect, mut still) = (None, 0);
        for _ in 0..200 {
            b.frames(1);
            let now = place(&b);
            still = if now.is_some() && now == rect { still + 1 } else { 0 };
            rect = now;
            if still == 10 {
                break;
            }
        }
        let rect = rect.unwrap();
        let chosen = |b: &Bench| b.ctx.plugin::<egui::text_selection::LabelSelectionState>().lock().has_selection();
        let (from, to) = (rect.left_top() + vec2(4.0, 8.0), rect.left_top() + vec2(60.0, 8.0));
        b.send(vec![Event::PointerMoved(from)], Modifiers::NONE);
        b.send(vec![Event::PointerButton { pos: from, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }], Modifiers::NONE);
        b.send(vec![Event::PointerMoved(to)], Modifiers::NONE);
        b.send(vec![Event::PointerButton { pos: to, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }], Modifiers::NONE);
        b.frames(2);
        assert!(chosen(&b));
        assert!(b.app.reply.is_none());
        // Due clic rispondono, senza lasciare parole scelte.
        for _ in 0..2 {
            for pressed in [true, false] {
                b.send(vec![Event::PointerButton { pos: from, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE }], Modifiers::NONE);
            }
        }
        b.frames(2);
        assert_eq!(b.app.reply.as_ref().map(|m| m.id.as_str()), Some("formati-2"));
        assert!(!chosen(&b));
    }
}
