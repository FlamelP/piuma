//! Chat inventate per provare la finestra e misurare la memoria senza account veri.

use anyhow::Result;

use crate::actions::Action;
use crate::hub::{GroupInfo, Hub, Live, Member, Notice, Subgroup};
use crate::store::{self, Kind, Msg, Network, PollOption, STATUS_CHAT, Store, delivery, once, role};

const NAMES: [&str; 8] = [
    "Anna Rossi", "Calcetto del giovedì", "Marco Bianchi", "Famiglia", "Studio Verdi", "Giulia Conti", "Condominio", "Luca Neri",
];
const LINES: [&str; 6] = [
    "Ciao! Ci vediamo domani?",
    "Ho mandato il preventivo, dimmi se va bene così o se preferisci cambiare qualcosa prima di confermare.",
    "Guarda qui: https://example.com/orari",
    "Perfetto, *grazie*",
    "Arrivo tra dieci minuti",
    "Qualcuno porta il pallone?",
];

/// I dispari sono gruppi, come nell'elenco dei nomi.
fn id(n: usize) -> String {
    if n % 8 == 1 || n % 8 == 3 || n % 8 == 6 { format!("demo-{n}@g.us") } else { format!("39333{n:07}@s.whatsapp.net") }
}

pub fn fill(store: &Store) -> Result<()> {
    let accounts = [
        store.add_account(Network::WhatsApp)?,
        store.add_account(Network::WhatsApp)?,
        store.add_account(Network::Telegram)?,
    ];
    store.rename_account(&accounts[0].id, "Personale")?;
    store.rename_account(&accounts[1].id, "Lavoro")?;
    let now = jiff::Timestamp::now().as_second();
    let picture = std::env::temp_dir().join("piuma-demo.jpg");
    let photo = image::RgbImage::from_fn(900, 600, |x, y| {
        let hill = 380.0 + 60.0 * (x as f32 / 140.0).sin();
        if y as f32 > hill { image::Rgb([64, 106, 72]) } else { image::Rgb([150 + (y / 8) as u8, 190, 222]) }
    });
    photo.save(&picture)?;
    store.batch(|c| {
        for n in 0..300usize {
            let account = &accounts[n % 3].id;
            let chat = id(n);
            let title = match NAMES.get(n) {
                Some(name) => name.to_string(),
                None => format!("{} {n}", NAMES[n % 8]),
            };
            if !chat.ends_with("@g.us") {
                store::put_name(c, account, &chat, &title, 1)?;
            }
            let end = now - (n * n * 97) as i64 - 60;
            store::put_chat(c, account, &chat, Some(&title), 0, None)?;
            for i in 0..80usize {
                let from_me = i % 3 == 1;
                let msg = Msg {
                    id: format!("{i:010}"),
                    ts: end - ((79 - i) * 1900) as i64,
                    from_me,
                    sender: if from_me { String::new() } else { NAMES[[0, 2, 5, 7][i % 4]].into() },
                    text: LINES[(n + i) % 6].into(),
                    status: if i == 79 { delivery::DELIVERED } else { delivery::READ },
                    ..Default::default()
                };
                store::put_message(c, account, &chat, &msg, n % 5 == 2 && i > 77)?;
            }
        }
        Ok(())
    })?;

    // Una conversazione con un po' di tutto.
    let (account, chat) = (&accounts[0].id, id(0));
    let put = |n: i64, msg: Msg| {
        let msg = Msg { id: format!("vario-{n}"), ts: now - 60 * (12 - n), status: msg.status.max(delivery::READ), ..msg };
        store.put_message(account, &chat, &msg, false)
    };
    let text = |text: &str| Msg { text: text.into(), sender: "Anna Rossi".into(), ..Default::default() };
    let mine = |text: &str| Msg { text: text.into(), from_me: true, ..Default::default() };
    put(1, Msg { kind: Kind::Image, file: picture.to_string_lossy().into(), ..text("Il sentiero di domenica") })?;
    put(2, Msg { quote_id: "vario-1".into(), quote_sender: "Anna Rossi".into(), quote_text: "Foto".into(), ..mine("Bellissimo, ci torno volentieri") })?;
    let folder = picture.parent().unwrap_or(std::path::Path::new("/tmp"));
    let (voice, gif) = (folder.join("piuma-demo-vocale.ogg"), folder.join("gif-piuma-demo.mp4"));
    // Prima con un nome proprio, poi al loro posto: più dimostrazioni possono partire insieme.
    static TURN: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let turn = TURN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let own = folder.join(format!("piuma-demo-{}-{turn}", std::process::id()));
    crate::audio::demo_voice(&own.with_extension("ogg"))?;
    std::fs::rename(own.with_extension("ogg"), &voice)?;
    // Fuori dal Mac serve ffmpeg: senza, la dimostrazione parte lo stesso.
    if let Err(e) = crate::video::demo_gif(&own.with_extension("gif"), &own.with_extension("mp4")).and_then(|()| Ok(std::fs::rename(own.with_extension("mp4"), &gif)?)) {
        eprintln!("gif: {e:#}");
    }
    let _ = std::fs::remove_file(own.with_extension("gif"));
    let (raw, sound) = crate::whatsapp::demo_sticker();
    let sticker = folder.join("piuma-demo-adesivo.webp");
    if !sticker.exists() {
        crate::audio::demo_beeps(&own.with_extension("ogg"))?;
        std::fs::rename(own.with_extension("ogg"), folder.join(crate::actions::sound_file(&sound)))?;
        std::fs::write(own.with_extension("webp"), crate::sticker::demo()?)?;
        std::fs::rename(own.with_extension("webp"), &sticker)?;
    }
    put(0, Msg { kind: Kind::Sticker, file: sticker.to_string_lossy().into(), raw, ..text("") })?;
    put(3, Msg { kind: Kind::Voice, file: voice.to_string_lossy().into(), ..text("0:14") })?;
    put(4, Msg { kind: Kind::Document, ..text("Preventivo cucina.pdf") })?;
    put(5, Msg { kind: Kind::Image, once: once::SEALED, ..text("") })?;
    put(6, Msg { edited: true, ..mine("Alle otto da me? Porto io il dolce") })?;
    // Un collegamento e un video con le loro anteprime, come arrivano da WhatsApp.
    let mut small = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(photo).thumbnail(300, 200).write_to(&mut small, image::ImageFormat::Jpeg)?;
    let small = small.into_inner();
    let address = "https://www.youtube.com/watch?v=sentiero";
    put(9, Msg { raw: crate::whatsapp::demo_link(address, "Il sentiero degli dei, tappa per tappa", &small), ..text(address) })?;
    put(10, Msg { kind: Kind::Video, raw: crate::whatsapp::demo_video(&small), ..text("") })?;
    put(8, Msg { kind: Kind::Gif, file: gif.to_string_lossy().into(), ..text("") })?;
    put(7, text("Sì! ❤️ Avviso anche gli altri 👨‍👩‍👧🇮🇹"))?;
    store.edit(account, &chat, "vario-6", "Alle otto da me? Porto io il dolce 🎂")?;
    store.react(account, &chat, "vario-6", "Anna Rossi", "👍")?;
    store.put_message(account, &id(3), &poll(now), false)?;
    for (voter, answer) in [("Anna Rossi", 0), ("Marco Bianchi", 0), ("Giulia Conti", 2), ("Luca Neri", 1), (store::ME, 0)] {
        let answer = ["Da nonna", "Al ristorante", "Da noi"][answer].to_string();
        store.vote(account, &id(3), "sondaggio", voter, &[answer])?;
    }
    let mine = Msg { id: "mio".into(), ts: now - 200, from_me: true, text: "Io porto il vino".into(), status: delivery::DELIVERED, ..Default::default() };
    store.put_message(account, &id(3), &mine, false)?;
    for (name, emoji) in [("Anna Rossi", "❤"), ("Marco Bianchi", "❤"), ("Giulia Conti", "❤"), ("Luca Neri", "😂"), (store::ME, "❤")] {
        store.react(account, &id(3), "mio", name, emoji)?;
    }
    store.batch(|c| {
        ["Luca Neri", "Nonna Pina", "Paolo Greco", "Sara Riva"].iter().enumerate().try_for_each(|(n, name)| {
            store::put_name(c, account, &format!("{name}@s.whatsapp.net"), name, 1)?;
            store::put_receipt(c, account, &id(3), "mio", &format!("{name}@s.whatsapp.net"), now - 190 + n as i64)
        })
    })?;
    let community = "demo-community@g.us";
    store.put_name(account, community, "Via Garibaldi 12", 2)?;
    store.set_role(account, &id(6), role::PLAIN, community)?;
    for n in 0..11i64 {
        let msg = Msg { id: format!("foto-{n}"), ts: now - 90_000 * (n + 3), sender: "Anna Rossi".into(), ..Default::default() };
        let msg = match n {
            0..=6 => Msg { kind: if n == 3 { Kind::Video } else { Kind::Image }, file: if n == 3 { String::new() } else { picture.to_string_lossy().into() }, ..msg },
            7 | 8 => Msg { kind: Kind::Document, text: ["Verbale assemblea.pdf", "Turni nonna.xlsx"][n as usize - 7].into(), ..msg },
            _ => Msg { text: "Ecco il menu: https://example.com/menu-natale".into(), ..msg },
        };
        store.batch(|c| store::put_loose(c, account, &id(3), &msg))?;
    }
    for (n, what) in [(1usize, role::TELEGRAM_GROUP), (5, role::TELEGRAM_CHANNEL)] {
        store.set_role(&accounts[2].id, &id(3 * n + 2), what, "")?;
        let title = if what == role::TELEGRAM_GROUP { "Torneo di padel" } else { "Notizie dal quartiere" };
        store.batch(|c| store::put_chat(c, &accounts[2].id, &id(3 * n + 2), Some(title), 0, None))?;
    }
    store.set_pinned(account, &id(3), true)?;
    store.set_muted(&accounts[1].id, &id(1), -1)?;
    store.set_draft(&accounts[1].id, &id(4), "Buongiorno, le mando i documenti")?;
    let status = Msg { id: "stato".into(), ts: now - 3600, kind: Kind::Image, file: picture.to_string_lossy().into(), ..text("Domenica") };
    store.put_message(account, STATUS_CHAT, &status, false)?;
    Ok(())
}

fn poll(now: i64) -> Msg {
    let option = |name: &str, votes, mine| PollOption { name: name.into(), votes, mine, who: Vec::new() };
    Msg {
        id: "sondaggio".into(),
        ts: now - 240,
        sender: "Giulia Conti".into(),
        text: "Pranzo di Natale: dove?".into(),
        kind: Kind::Poll,
        poll: vec![option("Da nonna", 4, true), option("Al ristorante", 1, false), option("Da noi", 2, false)],
        ..Default::default()
    }
}

/// Presenze e gruppi, che non stanno nell'archivio.
pub fn animate(hub: &Hub) {
    let Ok(accounts) = hub.store.accounts() else { return };
    let now = jiff::Timestamp::now().as_second();
    hub.update_live(&accounts[0].id, &id(0), |l: &mut Live| {
        l.online = true;
        l.about = "In montagna quando posso".into();
    });
    hub.update_live(&accounts[2].id, &id(2), |l| l.typing = Some((String::new(), false, now)));
    let member = |name: &str, admin, me| Member { id: format!("{name}@s.whatsapp.net"), name: name.into(), admin, me, online: ["Giulia Conti", "Luca Neri"].contains(&name), address: String::new() };
    let people = |mine| {
        let mut all = vec![member("Tu", mine, true), member("Anna Rossi", true, false)];
        all.extend(["Giulia Conti", "Luca Neri", "Marco Bianchi", "Nonna Pina", "Paolo Greco", "Sara Riva"].map(|n| member(n, false, false)));
        all
    };
    let group = GroupInfo {
        description: "Pranzi, compleanni e turni per la nonna. Chi non può venire lo scrive entro il giovedì, così sappiamo quanti piatti mettere in tavola e chi passa a prenderla.".into(),
        members: people(true),
        total: 8,
        i_am_admin: true,
        ..Default::default()
    };
    let sub = |n: &str, name: &str, people, joined, announcements| Subgroup { id: n.into(), name: name.into(), people: Some(people), joined, announcements };
    let block = GroupInfo {
        description: "Avvisi e lavori della scala B.".into(),
        members: people(false),
        total: 8,
        only_admins_edit: true,
        subgroups: vec![
            sub("demo-annunci@g.us", "Via Garibaldi 12", 46, true, true),
            sub(&id(6), "Condominio", 8, true, false),
            sub("demo-bici@g.us", "Deposito bici", 12, false, false),
            sub("demo-orto@g.us", "Orto sul tetto", 9, false, false),
        ],
        ..Default::default()
    };
    hub.update_live(&accounts[0].id, &id(6), |l| l.group = Some(block));
    let telegram = GroupInfo { description: "Organizzazione delle partite.".into(), members: people(true), total: 214, i_am_admin: true, only_admins_edit: true, ..Default::default() };
    hub.update_live(&accounts[2].id, &id(5), |l| l.group = Some(telegram));
    hub.update_live(&accounts[0].id, &id(3), |l| l.group = Some(group));
}

/// Nella demo le azioni semplici cambiano l'archivio in memoria; nulla esce dal Mac.
pub fn simulate(hub: &Hub, account: &str, action: Action) {
    let store = &hub.store;
    let now = jiff::Timestamp::now();
    let result = match action {
        Action::Text { chat, text, .. } => {
            let msg = Msg { id: format!("io-{}", now.as_millisecond()), ts: now.as_second(), from_me: true, text, status: delivery::SENT, ..Default::default() };
            store.put_message(account, &chat, &msg, false)
        }
        Action::Retry { chat, id } => store.advance_status(account, &chat, &id, delivery::SENT),
        Action::Edit { chat, id, text } => store.edit(account, &chat, &id, &text),
        Action::Revoke { chat, id } => store.mark_deleted(account, &chat, &id),
        Action::DeleteForMe { chat, id } => store.forget_message(account, &chat, &id),
        Action::React { chat, id, emoji } => store.react(account, &chat, &id, store::ME, &emoji),
        Action::Star { chat, id, on } => store.set_starred(account, &chat, &id, on),
        Action::Archive { chat, on } => store.set_archived(account, &chat, on),
        Action::SaveContact { chat, first, last } => {
            let full = format!("{first} {last}").trim().to_string();
            store.put_name(account, &chat, &full, 2).and_then(|()| store.batch(|c| store::put_chat(c, account, &chat, Some(&full), 0, None)))
        }
        Action::PinChat { chat, on } => store.set_pinned(account, &chat, on),
        Action::Mute { chat, hours } => store.set_muted(account, &chat, if hours == Some(0) { 0 } else { -1 }),
        Action::Read { chat } => store.set_unread(account, &chat, 0),
        Action::MarkUnread { chat } => store.set_unread(account, &chat, -1),
        Action::AdView { .. } | Action::Open { .. } | Action::Picture { .. } | Action::Info { .. } | Action::Typing { .. } | Action::Channels | Action::Gallery { .. } | Action::Download { .. } => return,
        Action::FilmAds { chat, .. } => {
            hub.update_live(account, &chat, |live| {
            live.film.ads = vec![crate::hub::Ad {
                id: vec![2],
                can_report: true,
                title: "Libreria del Porto".into(),
                text: "Ogni venerdì un libro consigliato da chi li vende.".into(),
                url: "https://example.com/libri".into(),
                button: "Apri il sito".into(),
                info: "Libreria del Porto, esempio inventato".into(),
                color: Some(4),
                lasts: (5.0, 60.0),
                ..Default::default()
            }];
            });
            Ok(())
        }
        Action::Find { text } => {
            use crate::hub::{Ad, Found, Hit};
            let hit = |id: &str, title: &str, handle: &str, people, role| Hit { id: id.into(), title: title.into(), handle: handle.into(), people, role, ad: None };
            let ad = Ad { id: vec![3], can_report: true, title: "Libreria del Porto".into(), info: "Libreria del Porto, esempio inventato".into(), ..Default::default() };
            let hits = vec![
                Hit { ad: Some(ad), ..hit("-1003", "Libreria del Porto", "libreriadelporto", Some(12_400), crate::store::role::TELEGRAM_CHANNEL) },
                hit("-1001", "Libri usati", "libriusati", Some(3_180), crate::store::role::TELEGRAM_CHANNEL),
                hit("-1002", "Libri, scambi e consigli tra chi legge in treno", "scambiolibri", Some(847), crate::store::role::TELEGRAM_GROUP),
                hit("1004", "Cerca libri", "cercalibribot", None, crate::store::role::TELEGRAM_BOT),
            ];
            hub.answer(account, Found { query: text, hits, done: true, error: None });
            Ok(())
        }
        _ => {
            hub.notify(Notice::Done("Nella demo questa azione non parte".into()));
            Ok(())
        }
    };
    hub.save(account, result);
}
