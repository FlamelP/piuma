use std::future::Future;

use super::*;
use crate::calls::Stage;
use crate::store::Network;

#[test]
fn gli_indirizzi_del_server() {
    let ok = |given: &str| server_address(given);
    assert_eq!(ok(" tacitus.example.com/ ").as_deref(), Some("https://tacitus.example.com"));
    assert_eq!(ok("https://tacitus.example.com:8443/app#x").as_deref(), Some("https://tacitus.example.com:8443"));
    assert_eq!(ok("http://127.0.0.1:3000").as_deref(), Some("http://127.0.0.1:3000"));
    // Fuori da questo computer solo con la cifratura.
    for bad in ["http://tacitus.example.com", "ftp://tacitus.example.com", "tacitus", "", "a b.com", "utente@example.com"] {
        assert_eq!(ok(bad), None, "{bad}");
    }
}

#[test]
fn gli_id_anche_dentro_un_link() {
    let id = wire::format_tacitus_id(&[7; 16]);
    assert_eq!(person_id(&format!(" {id} ")), Some(id.clone()));
    assert_eq!(person_id(&format!("https://tacitus.example.com/#add={id}")), Some(id.clone()));
    assert_eq!(person_id(&id.to_lowercase()), Some(id));
    assert_eq!(person_id("Anna"), None);
    assert_eq!(person_id("+39 333 1234567"), None);
}

/// Una persona con la sua copia di Piuma.
struct Someone {
    hub: Arc<Hub>,
    account: String,
    me: String,
    send: mpsc::UnboundedSender<Command>,
    task: tokio::task::JoinHandle<()>,
}

async fn wait<T>(what: &str, mut ready: impl FnMut() -> Option<T>) -> T {
    let until = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(found) = ready() {
            return found;
        }
        assert!(Instant::now() < until, "non è successo: {what}");
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
}

impl Someone {
    async fn new(name: &str) -> Self {
        let server = std::env::var("PIUMA_TACITUS").expect("PIUMA_TACITUS: l'indirizzo di un server di prova");
        let dir = std::env::temp_dir().join(format!("piuma-tacitus-{name}-{}", uuid().unwrap()));
        let hub = Hub::new(Store::in_memory().unwrap(), dir, Default::default());
        let account = hub.store.add_account(Network::Tacitus).unwrap().id;
        let (send, commands) = mpsc::unbounded_channel();
        let task = tokio::spawn(run(hub.clone(), account.clone(), commands));
        let mut one = Self { hub, account, me: String::new(), send, task };
        wait("chiede il server", || matches!(one.hub.status(&one.account), Some(Status::NeedServer)).then_some(())).await;
        one.send.send(Command::Input(server)).unwrap();
        wait("chiede il nome", || matches!(one.hub.status(&one.account), Some(Status::NeedName)).then_some(())).await;
        one.send.send(Command::Input(name.into())).unwrap();
        one.online().await;
        one.me = one.hub.store.setting(&format!("me {}", one.account)).unwrap();
        one
    }

    /// Un altro computer che chiede di entrare in un'identità che c'è già, fermo sul codice da approvare.
    async fn waiting(id: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("piuma-tacitus-{}", uuid().unwrap()));
        let hub = Hub::new(Store::in_memory().unwrap(), dir, Default::default());
        let account = hub.store.add_account(Network::Tacitus).unwrap().id;
        let (send, commands) = mpsc::unbounded_channel();
        let task = tokio::spawn(run(hub.clone(), account.clone(), commands));
        let one = Self { hub, account, me: String::new(), send, task };
        let shows = |what, like: fn(&Status) -> bool| {
            let one = &one;
            async move { wait(what, || one.hub.status(&one.account).filter(like).map(|_| ())).await }
        };
        shows("chiede il server", |s| matches!(s, Status::NeedServer)).await;
        one.send.send(Command::Input(std::env::var("PIUMA_TACITUS").unwrap())).unwrap();
        shows("chiede il nome", |s| matches!(s, Status::NeedName)).await;
        one.send.send(Command::OtherWay).unwrap();
        shows("chiede l'ID", |s| matches!(s, Status::NeedId)).await;
        one.send.send(Command::Input(id.into())).unwrap();
        shows("mostra il codice", |s| matches!(s, Status::Pairing(_))).await;
        one
    }

    async fn online(&self) {
        wait("in linea", || matches!(self.hub.status(&self.account), Some(Status::Online)).then_some(())).await;
    }

    async fn off(&mut self) {
        self.task.abort();
        let _ = (&mut self.task).await;
        self.hub.set_status(&self.account, Status::Connecting);
        // Il server si accorge di chi se ne va.
        tokio::time::sleep(Duration::from_millis(500)).await;
    }

    async fn on(&mut self) {
        let (send, commands) = mpsc::unbounded_channel();
        self.send = send;
        self.task = tokio::spawn(run(self.hub.clone(), self.account.clone(), commands));
        self.online().await;
    }

    /// Come dall'interfaccia: i messaggi passano dalla coda, il resto va subito.
    fn act(&self, action: Action) {
        if let Some(action) = queue::accept(&self.hub, &self.account, action) {
            self.send.send(Command::Act(action)).unwrap();
        }
    }

    fn write(&self, chat: &str, text: &str) {
        self.act(Action::Text { chat: chat.into(), text: text.into(), quote: None, mentions: Vec::new(), card: None });
    }

    fn role(&self, chat: &str) -> Option<i64> {
        self.hub.store.chat(&self.account, chat).map(|c| c.role)
    }

    async fn becomes(&self, chat: &str, role: i64) {
        wait(&format!("ruolo {role}"), || (self.role(chat) == Some(role)).then_some(())).await;
    }

    async fn pinned(&self, chat: &str, ids: &[&String]) {
        wait("messaggi fissati", || self.hub.store.pins(&self.account, chat).iter().eq(ids.iter().copied()).then_some(())).await;
    }

    fn picture(&self, name: &str) -> std::path::PathBuf {
        let path = self.hub.dir.join(name);
        std::fs::create_dir_all(&self.hub.dir).unwrap();
        image::RgbImage::from_fn(640, 400, |x, y| image::Rgb([(x / 3) as u8, (y / 2) as u8, 90])).save(&path).unwrap();
        path
    }

    async fn finds(&self, chat: &str, what: &str, like: impl Fn(&Msg) -> bool) -> Msg {
        wait(what, || self.hub.store.messages(&self.account, chat, 100).unwrap().into_iter().find(|m| like(m))).await
    }

    async fn reads(&self, chat: &str, text: &str) -> Msg {
        self.finds(chat, text, |m| m.text == text && m.status != delivery::PENDING).await
    }

    /// Scarica un file e ne restituisce il contenuto.
    async fn opens(&self, chat: &str, msg: &Msg) -> Vec<u8> {
        self.act(Action::Download { chat: chat.into(), id: msg.id.clone(), auto: false });
        let got = self.finds(chat, "file scaricato", |m| m.id == msg.id && !m.file.is_empty()).await;
        std::fs::read(got.file).unwrap()
    }
}

impl Drop for Someone {
    fn drop(&mut self) {
        self.task.abort();
        let _ = std::fs::remove_dir_all(&self.hub.dir);
    }
}

async fn befriend(a: &Someone, b: &Someone) {
    a.act(Action::NewChat { phone: b.me.clone() });
    a.becomes(&b.me, role::TACITUS_WAITING).await;
    b.becomes(&a.me, role::TACITUS_REQUEST).await;
    b.act(Action::Respond { chat: a.me.clone(), accept: true });
    a.becomes(&b.me, role::PLAIN).await;
    b.becomes(&a.me, role::PLAIN).await;
}

/// Il numero di un messaggio lo sceglie chi lo manda: riusare quello di un altro non deve cambiarne il testo.
#[test]
fn nessuno_riscrive_i_messaggi_degli_altri() {
    play(async {
        let hub = Hub::new(Store::in_memory().unwrap(), std::env::temp_dir().join(format!("piuma-tacitus-{}", uuid().unwrap())), Default::default());
        let account = hub.store.add_account(Network::Tacitus).unwrap().id;
        let keys = new_identity(String::new(), "anna".into()).unwrap();
        let (out, _kept) = mpsc::unbounded_channel();
        let line = Line::new(&hub, &account, &Arc::new(Me::new(&keys).unwrap()), out).unwrap();
        let says = |who: &str, words: &str| {
            let item = Item::Messages(vec![Msg { text: words.into(), ..Default::default() }]);
            line.store_item("gruppo", who, "stesso-numero", now_ms(), item, false, |_| Ok(())).unwrap();
        };
        says("bruno", "ci vediamo alle otto");
        says("carla", "non vengo");
        let all = hub.store.messages(&account, "gruppo", 10).unwrap();
        assert_eq!(all.iter().map(|m| (m.sender.as_str(), m.text.as_str())).collect::<Vec<_>>(), [("bruno", "ci vediamo alle otto")]);
    });
}

fn play(scene: impl Future<Output = ()>) {
    tokio::runtime::Builder::new_multi_thread().worker_threads(3).enable_all().build().unwrap().block_on(scene);
}

#[test]
#[ignore = "serve un server Tacitus di prova"]
fn richieste_e_messaggi() {
    play(async {
        let (mut anna, mut luca) = (Someone::new("anna").await, Someone::new("luca").await);
        // Un no non lascia tracce.
        anna.act(Action::NewChat { phone: luca.me.clone() });
        luca.becomes(&anna.me, role::TACITUS_REQUEST).await;
        luca.act(Action::Respond { chat: anna.me.clone(), accept: false });
        wait("richiesta tolta", || luca.role(&anna.me).is_none().then_some(())).await;
        anna.act(Action::DeleteChat { chat: luca.me.clone() });
        wait("richiesta annullata", || anna.role(&luca.me).is_none().then_some(())).await;

        befriend(&anna, &luca).await;
        assert_eq!(anna.hub.store.chat(&anna.account, &luca.me).unwrap().title, "luca");

        anna.write(&luca.me, "ciao");
        let got = luca.reads(&anna.me, "ciao").await;
        assert!(!got.from_me);
        anna.finds(&luca.me, "consegnato", |m| m.text == "ciao" && m.status == delivery::DELIVERED).await;
        luca.act(Action::Text { chat: anna.me.clone(), text: "eccomi".into(), quote: Some(got.id.clone()), mentions: Vec::new(), card: None });
        let reply = anna.reads(&luca.me, "eccomi").await;
        assert_eq!((reply.quote_id.as_str(), reply.quote_text.as_str()), (got.id.as_str(), "ciao"));

        luca.act(Action::React { chat: anna.me.clone(), id: got.id.clone(), emoji: "👍".into() });
        anna.finds(&luca.me, "reazione", |m| m.reactions.iter().any(|r| r.emoji == "👍" && !r.mine)).await;
        luca.act(Action::React { chat: anna.me.clone(), id: got.id.clone(), emoji: "👍".into() });
        anna.finds(&luca.me, "reazione tolta", |m| m.id == got.id && m.reactions.is_empty()).await;
        anna.act(Action::Edit { chat: luca.me.clone(), id: got.id.clone(), text: "ciao Luca".into() });
        luca.reads(&anna.me, "ciao Luca").await;

        // Un messaggio fissato da uno lo vede anche l'altro, che può toglierlo.
        luca.act(Action::PinMessage { chat: anna.me.clone(), id: got.id.clone(), on: true });
        anna.pinned(&luca.me, &[&got.id]).await;
        luca.pinned(&anna.me, &[&got.id]).await;
        luca.act(Action::PinMessage { chat: anna.me.clone(), id: reply.id.clone(), on: true });
        anna.pinned(&luca.me, &[&reply.id, &got.id]).await;
        anna.act(Action::PinMessage { chat: luca.me.clone(), id: got.id.clone(), on: false });
        luca.pinned(&anna.me, &[&reply.id]).await;

        // Foto del profilo e nome.
        let picture = anna.picture("profilo.png");
        anna.act(Action::ProfilePhoto { path: Some(picture) });
        let seen = crate::actions::picture_path(&luca.hub, &luca.account, &anna.me).unwrap();
        wait("foto del profilo", || seen.exists().then_some(())).await;
        assert_eq!(image::image_dimensions(&seen).unwrap(), (192, 192));
        anna.act(Action::ProfileName { name: "anna_nuova".into() });
        wait("nome nuovo", || (luca.hub.store.name(&luca.account, &anna.me) == "anna_nuova").then_some(())).await;
        anna.act(Action::ProfilePhoto { path: None });
        wait("foto tolta", || (!seen.exists()).then_some(())).await;

        // Chi è scollegato riceve tutto quando torna, nell'ordine giusto.
        luca.off().await;
        for text in ["uno", "due", "tre"] {
            anna.write(&luca.me, text);
        }
        anna.finds(&luca.me, "sul server", |m| m.text == "tre" && m.status == delivery::SENT).await;
        luca.on().await;
        luca.reads(&anna.me, "tre").await;
        let texts: Vec<String> = luca.hub.store.messages(&luca.account, &anna.me, 3).unwrap().into_iter().map(|m| m.text).collect();
        assert_eq!(texts, ["uno", "due", "tre"]);

        // Ciò che si scrive senza rete parte al ritorno, una volta sola.
        anna.off().await;
        anna.write(&luca.me, "dal treno");
        anna.on().await;
        luca.reads(&anna.me, "dal treno").await;
        luca.write(&anna.me, "arrivi?");
        anna.reads(&luca.me, "arrivi?").await;
        assert_eq!(luca.hub.store.messages(&luca.account, &anna.me, 100).unwrap().iter().filter(|m| m.text == "dal treno").count(), 1);

        // Bloccare vale subito.
        luca.act(Action::Block { chat: anna.me.clone(), on: true });
        wait("bloccata", || luca.hub.live(&luca.account, &anna.me).blocked.then_some(())).await;
        anna.write(&luca.me, "ci sei?");
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert!(luca.hub.store.messages(&luca.account, &anna.me, 100).unwrap().iter().all(|m| m.text != "ci sei?"));
    });
}

#[test]
#[ignore = "serve un server Tacitus di prova"]
fn foto_vocali_e_file() {
    play(async {
        let (anna, luca) = (Someone::new("anna").await, Someone::new("luca").await);
        befriend(&anna, &luca).await;
        let dir = anna.hub.media_dir(&anna.account).unwrap();
        let send = |path: &std::path::Path, caption: &str, as_document| {
            anna.act(Action::File { chat: luca.me.clone(), path: path.into(), caption: caption.into(), as_document, once: false, quote: None, mentions: Vec::new() })
        };

        let photo = dir.join("foto.png");
        image::RgbImage::from_fn(300, 200, |x, y| image::Rgb([x as u8, y as u8, 90])).save(&photo).unwrap();
        send(&photo, "al mare", false);
        let got = luca.reads(&anna.me, "al mare").await;
        assert_eq!(got.kind, Kind::Image);

        // La prima foto aspetta un sì; un rifiuto blocca tutto, e chi l'ha mandata lo viene a sapere.
        let kept = |one: &Someone, id: &str| !one.hub.store.message(&one.account, &anna.me, id).unwrap().file.is_empty();
        let fetch = || luca.act(Action::Download { chat: anna.me.clone(), id: got.id.clone(), auto: false });
        luca.hub.take_notices();
        fetch();
        wait("foto in attesa", || luca.hub.take_notices().iter().any(|n| matches!(n, Notice::Failed(_))).then_some(())).await;
        assert!(!kept(&luca, &got.id));
        anna.hub.take_notices();
        luca.act(Action::AcceptFiles { chat: anna.me.clone(), consent: Consent::Block });
        wait("rifiuto", || anna.hub.take_notices().iter().any(|n| matches!(n, Notice::Failed(t) if t.contains("luca"))).then_some(())).await;
        fetch();
        wait("foto bloccata", || luca.hub.take_notices().iter().any(|n| matches!(n, Notice::Failed(_))).then_some(())).await;
        assert!(!kept(&luca, &got.id));
        // Chiede anche per un'immagine mandata come documento, ma non per gli altri file.
        luca.act(Action::AcceptFiles { chat: anna.me.clone(), consent: Consent::Ask });
        let report = dir.join("conti.pdf");
        std::fs::write(&report, b"%PDF").unwrap();
        send(&report, "", true);
        send(&photo, "", true);
        let scan = luca.finds(&anna.me, "immagine come documento", |m| m.text.contains("foto.png")).await;
        let report = luca.finds(&anna.me, "documento", |m| m.text.contains("conti.pdf")).await;
        let chat = luca.hub.store.chat(&luca.account, &anna.me).unwrap();
        assert_eq!([&scan, &report].map(|m| super::consent(&luca.hub, &chat, m)), [Consent::Ask, Consent::Allow]);
        assert_eq!(luca.opens(&anna.me, &report).await, b"%PDF");
        luca.act(Action::AcceptFiles { chat: anna.me.clone(), consent: Consent::Allow });
        wait("foto accettate", || (luca.hub.live(&luca.account, &anna.me).files == Consent::Allow).then_some(())).await;
        let picture = image::load_from_memory(&luca.opens(&anna.me, &got).await).unwrap();
        assert_eq!((picture.width(), picture.height()), (300, 200));
        // Il numero è lo stesso scritto dentro la foto: chi usa Tacitus nel browser conosce solo quello.
        assert!(content::is_uuid(&got.id));
        luca.act(Action::React { chat: anna.me.clone(), id: got.id.clone(), emoji: "👍".into() });
        anna.finds(&luca.me, "reazione alla foto", |m| m.id == got.id && m.reactions.iter().any(|r| r.emoji == "👍")).await;

        // Più di un blocco, per provare anche i pezzi.
        let big: Vec<u8> = (0..2_500_000_u32).map(|n| ((n * 31) >> 3) as u8).collect();
        let document = dir.join("relazione.pdf");
        std::fs::write(&document, &big).unwrap();
        send(&document, "", true);
        let got = luca.finds(&anna.me, "documento", |m| m.text.contains("relazione.pdf")).await;
        assert!(got.text.contains("relazione.pdf"), "{}", got.text);
        assert!(luca.opens(&anna.me, &got).await == big);

        let voice = dir.join("vocale.ogg");
        std::fs::write(&voice, b"OggS e il resto").unwrap();
        anna.act(Action::Voice { chat: luca.me.clone(), path: voice, seconds: 65, waveform: vec![1, 50, 100] });
        let got = luca.finds(&anna.me, "vocale", |m| m.kind == Kind::Voice).await;
        assert_eq!(got.text, "1:05");
        assert_eq!(luca.opens(&anna.me, &got).await, b"OggS e il resto");
    });
}

#[test]
#[ignore = "serve un server Tacitus di prova"]
fn gruppi() {
    play(async {
        let (anna, mut luca, mut sara) = (Someone::new("anna").await, Someone::new("luca").await, Someone::new("sara").await);
        tokio::join!(befriend(&anna, &luca), befriend(&anna, &sara));
        anna.act(Action::CreateGroup { name: "Gita".into(), people: vec![luca.me.clone(), sara.me.clone()] });
        let group = |one: &Someone, role: i64| {
            let (hub, account) = (one.hub.clone(), one.account.clone());
            async move { wait("gruppo", || hub.store.chats(Some(&account), "", store::Section::Chats, 50).unwrap().into_iter().find(|c| c.title == "Gita" && c.role == role).map(|c| c.id)).await }
        };
        let gid = group(&anna, role::TACITUS_GROUP).await;
        for one in [&luca, &sara] {
            assert_eq!(group(one, role::TACITUS_INVITE).await, gid);
            one.act(Action::Respond { chat: gid.clone(), accept: true });
            one.becomes(&gid, role::TACITUS_GROUP).await;
        }
        let people = |one: &Someone, count: usize| {
            let (hub, account, gid) = (one.hub.clone(), one.account.clone(), gid.clone());
            async move { wait("persone", || hub.live(&account, &gid).group.filter(|g| g.members.len() == count)).await }
        };
        for one in [&anna, &luca, &sara] {
            people(one, 3).await;
        }

        anna.reads(&gid, "sara ora fa parte del gruppo").await;

        // Luca e Sara non si conoscono, ma nel gruppo si leggono.
        for (from, text) in [(&anna, "partiamo alle otto"), (&luca, "io porto il pane"), (&sara, "io il vino")] {
            from.write(&gid, text);
            for one in [&anna, &luca, &sara] {
                one.reads(&gid, text).await;
            }
        }
        let said = luca.reads(&gid, "io il vino").await;
        assert_eq!((said.sender.as_str(), luca.hub.store.name(&luca.account, &said.sender).as_str()), (sara.me.as_str(), "sara"));

        sara.act(Action::Text { chat: gid.clone(), text: "@luca il coltello?".into(), quote: None, mentions: vec![luca.me.clone()], card: None });
        luca.reads(&gid, "@luca il coltello?").await;

        anna.act(Action::Poll { chat: gid.clone(), question: "Dove?".into(), options: vec!["Mare".into(), "Monti".into()], multiple: false });
        let poll = luca.reads(&gid, "Dove?").await;
        luca.act(Action::Vote { chat: gid.clone(), id: poll.id.clone(), options: vec!["Monti".into()] });
        for one in [&anna, &sara] {
            one.finds(&gid, "voto", |m| m.id == poll.id && m.poll.iter().any(|o| o.name == "Monti" && o.votes == 1)).await;
        }

        // La risposta è una sola: cambiando idea la prima sparisce.
        luca.act(Action::Vote { chat: gid.clone(), id: poll.id.clone(), options: vec!["Mare".into(), "Monti".into()] });
        sara.finds(&gid, "voto cambiato", |m| m.id == poll.id && m.poll.iter().map(|o| o.votes).eq([1, 0])).await;

        // Chi si ricollega ritrova il gruppo e continua a leggere e a scrivere.
        luca.off().await;
        luca.on().await;
        luca.write(&gid, "eccomi di nuovo");
        sara.reads(&gid, "eccomi di nuovo").await;
        sara.write(&gid, "bene");
        luca.reads(&gid, "bene").await;

        // Chi non aveva ancora la mia chiave si vede rimandare ciò che si è perso, corretto e una volta sola.
        sara.off().await;
        let keys = |one: &Someone| one.hub.store.run("DELETE FROM tacitus WHERE account=?1 AND kind='group_keys'", rusqlite::params![one.account]).unwrap();
        luca.off().await;
        keys(&luca);
        luca.on().await;
        luca.write(&gid, "chi porta le sedie?");
        let chairs = anna.reads(&gid, "chi porta le sedie?").await;
        wait("Sara non può leggere", || (luca.hub.live(&luca.account, &gid).unreached == ["sara"]).then_some(())).await;
        luca.act(Action::Edit { chat: gid.clone(), id: chairs.id.clone(), text: "chi porta le sedie e il tavolo?".into() });
        anna.reads(&gid, "chi porta le sedie e il tavolo?").await;
        sara.on().await;
        let late = sara.reads(&gid, "chi porta le sedie e il tavolo?").await;
        assert_eq!((late.id, late.ts), (chairs.id.clone(), chairs.ts));
        wait("Sara ha letto", || luca.hub.live(&luca.account, &gid).unreached.is_empty().then_some(())).await;
        assert_eq!(anna.hub.store.messages(&anna.account, &gid, 100).unwrap().iter().filter(|m| m.id == chairs.id).count(), 1);

        // Chi blocca qualcuno non gli dà più la chiave e non ne legge i messaggi; gli altri continuano.
        anna.act(Action::Block { chat: sara.me.clone(), on: true });
        wait("Sara bloccata", || anna.hub.live(&anna.account, &sara.me).blocked.then_some(())).await;
        anna.write(&gid, "solo per Luca");
        luca.reads(&gid, "solo per Luca").await;
        sara.write(&gid, "mi leggi?");
        luca.reads(&gid, "mi leggi?").await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        let has = |one: &Someone, text: &str| one.hub.store.messages(&one.account, &gid, 100).unwrap().iter().any(|m| m.text == text);
        assert!(!has(&sara, "solo per Luca") && !has(&anna, "mi leggi?"));
        anna.act(Action::Block { chat: sara.me.clone(), on: false });
        wait("Sara sbloccata", || (!anna.hub.live(&anna.account, &sara.me).blocked).then_some(())).await;
        anna.write(&gid, "di nuovo tutti");
        sara.reads(&gid, "di nuovo tutti").await;
        sara.write(&gid, "eccomi");
        anna.reads(&gid, "eccomi").await;

        // I ruoli, e chi viene tolto non legge più.
        anna.act(Action::SetAdmin { chat: gid.clone(), id: luca.me.clone(), on: true });
        wait("Luca amministra", || luca.hub.live(&luca.account, &gid).group.filter(|g| g.i_am_admin)).await;
        luca.act(Action::RemoveMember { chat: gid.clone(), id: sara.me.clone() });
        for one in [&anna, &luca] {
            people(one, 2).await;
        }
        wait("Sara è fuori", || sara.hub.live(&sara.account, &gid).group.is_none().then_some(())).await;
        anna.write(&gid, "siamo in due");
        luca.reads(&gid, "siamo in due").await;
        assert!(sara.hub.store.messages(&sara.account, &gid, 100).unwrap().iter().all(|m| m.text != "siamo in due"));

        // E può essere invitata di nuovo.
        anna.act(Action::AddMembers { chat: gid.clone(), people: vec![sara.me.clone()] });
        sara.becomes(&gid, role::TACITUS_INVITE).await;
        sara.act(Action::Respond { chat: gid.clone(), accept: true });
        people(&sara, 3).await;
        anna.write(&gid, "bentornata");
        sara.reads(&gid, "bentornata").await;

        luca.act(Action::Leave { chat: gid.clone() });
        people(&anna, 2).await;
        anna.act(Action::Leave { chat: gid.clone() });
        wait("gruppo chiuso", || sara.hub.live(&sara.account, &gid).group.is_none().then_some(())).await;
    });
}

/// Un suono da mandare: due secondi di una nota sola.
fn note(hz: f32) -> Vec<i16> {
    (0..32_000).map(|n| ((n as f32 * hz * std::f32::consts::TAU / 16_000.0).sin() * 12_000.0) as i16).collect()
}

/// Quanto di quella nota c'è in ciò che si è sentito (Goertzel), da 0 a 1.
fn share_of(heard: &[i16], hz: f32) -> f32 {
    let k = 2.0 * (hz * std::f32::consts::TAU / 16_000.0).cos();
    let (mut a, mut b, mut all) = (0.0f32, 0.0f32, 0.0f32);
    for s in heard {
        let s = f32::from(*s) / 32768.0;
        (a, b) = (s + k * a - b, a);
        all += s * s;
    }
    (a * a + b * b - k * a * b) / (all * heard.len() as f32 / 2.0).max(1e-6)
}

impl Someone {
    fn stage(&self) -> Option<Stage> {
        self.hub.calls.current().map(|c| c.stage)
    }

    async fn at(&self, stage: Option<Stage>) {
        wait(&format!("chiamata {stage:?}"), || (self.stage() == stage).then_some(())).await;
    }

    /// Una voce che parla finché non la si è sentita.
    async fn hears(&self, from: &Someone, hz: f32) {
        let mut start = self.hub.calls.wire.end();
        wait(&format!("si sente {hz}"), || {
            if !from.hub.calls.wire.waiting() {
                from.hub.calls.wire.say(&note(hz));
            }
            let (heard, end) = self.hub.calls.wire.after(start);
            if heard.len() < 8000 {
                return None;
            }
            start = end;
            (share_of(&heard, hz) > 0.3).then_some(())
        })
        .await;
    }

    async fn sees(&self, who: &str) {
        let mut last = Vec::new();
        let found = async {
            wait(&format!("si vede {who}"), || {
                let images = self.hub.calls.take_pictures();
                last = images.keys().cloned().collect();
                images.into_iter().find(|(w, i)| w.starts_with(who) && !w.ends_with("/schermo") && i.is_some()).and_then(|(_, i)| i)
            })
            .await
        };
        let image = found.await;
        let [w, h] = image.resolution();
        let (left, right) = (image.pixels()[h / 2 * w + w / 8], image.pixels()[h / 2 * w + w * 7 / 8]);
        assert!(left.r() > 150 && right.b() > 80 && right.r() < 90, "{left:?} {right:?}");
    }

    /// Lo schermo inventato è verde, e largo il doppio della fotocamera inventata.
    async fn sees_screen(&self, who: &str) {
        let image = wait(&format!("si vede lo schermo di {who}"), || self.hub.calls.take_pictures().into_iter().find(|(w, i)| w.starts_with(who) && w.ends_with("/schermo") && i.is_some()).and_then(|(_, i)| i)).await;
        let [w, h] = image.resolution();
        let spot = image.pixels()[h * 3 / 4 * w + w / 2];
        assert!(w == 1280 && spot.g() > spot.r() && spot.g() > spot.b(), "{w} {spot:?}");
    }

    async fn no_screen(&self, who: &str) {
        wait(&format!("lo schermo di {who} sparisce"), || self.hub.calls.take_pictures().into_iter().any(|(w, i)| w.starts_with(who) && w.ends_with("/schermo") && i.is_none()).then_some(())).await;
    }

    fn call(&self, chat: &str, video: bool) {
        self.act(Action::Call { chat: chat.into(), video, link: false, agent: true });
    }
}

#[test]
#[cfg(target_os = "macos")]
#[ignore = "serve un server Tacitus di prova"]
fn chiamate_a_due() {
    crate::camera::PRETEND.store(true, std::sync::atomic::Ordering::Relaxed);
    crate::share::PRETEND.store(true, std::sync::atomic::Ordering::Relaxed);
    play(async {
        let (anna, luca) = (Someone::new("anna").await, Someone::new("luca").await);
        befriend(&anna, &luca).await;

        // Rifiutata.
        anna.call(&luca.me, false);
        luca.at(Some(Stage::Incoming)).await;
        anna.at(Some(Stage::Ringing)).await;
        luca.act(Action::HangUp);
        tokio::join!(anna.at(None), luca.at(None));

        // A voce, poi con il video di uno, poi di tutti e due.
        anna.call(&luca.me, false);
        luca.at(Some(Stage::Incoming)).await;
        luca.act(Action::Answer { camera: false, agent: true });
        tokio::join!(anna.at(Some(Stage::Talking)), luca.at(Some(Stage::Talking)));
        tokio::join!(anna.hears(&luca, 440.0), luca.hears(&anna, 700.0));
        luca.act(Action::Camera { on: true });
        anna.sees(crate::calls::OTHER).await;
        anna.act(Action::Camera { on: true });
        luca.sees(crate::calls::OTHER).await;
        luca.act(Action::Camera { on: false });
        wait("il video di Luca si spegne", || anna.hub.calls.take_pictures().get(crate::calls::OTHER).is_some_and(Option::is_none).then_some(())).await;
        luca.hears(&anna, 900.0).await;

        // Lo schermo di uno, insieme alla sua fotocamera; poi di tutti e due, e di nuovo dopo aver smesso.
        anna.act(Action::Share { on: true });
        luca.sees_screen(crate::calls::OTHER).await;
        luca.sees(crate::calls::OTHER).await;
        luca.act(Action::Share { on: true });
        tokio::join!(anna.sees_screen(crate::calls::OTHER), luca.sees_screen(crate::calls::OTHER));
        anna.act(Action::Share { on: false });
        luca.no_screen(crate::calls::OTHER).await;
        luca.sees(crate::calls::OTHER).await;
        anna.act(Action::Share { on: true });
        luca.sees_screen(crate::calls::OTHER).await;
        luca.act(Action::Share { on: false });
        anna.no_screen(crate::calls::OTHER).await;
        luca.hears(&anna, 600.0).await;

        // Chi è occupato non squilla.
        let sara = Someone::new("sara").await;
        befriend(&sara, &luca).await;
        sara.call(&luca.me, false);
        // Può chiudersi prima ancora che si veda squillare.
        wait("la chiamata di Sara parte", || sara.stage().map(drop)).await;
        sara.at(None).await;
        assert_eq!(luca.stage(), Some(Stage::Talking));
        anna.act(Action::HangUp);
        tokio::join!(anna.at(None), luca.at(None));

        // In video da subito, e chiude chi ha risposto.
        luca.call(&anna.me, true);
        anna.at(Some(Stage::Incoming)).await;
        anna.act(Action::Answer { camera: true, agent: true });
        tokio::join!(anna.sees(crate::calls::OTHER), luca.sees(crate::calls::OTHER));
        tokio::join!(anna.hears(&luca, 500.0), luca.hears(&anna, 800.0));
        anna.act(Action::HangUp);
        tokio::join!(anna.at(None), luca.at(None));
    });
}

#[test]
#[cfg(target_os = "macos")]
#[ignore = "serve un server Tacitus di prova"]
fn chiamate_di_gruppo() {
    crate::camera::PRETEND.store(true, std::sync::atomic::Ordering::Relaxed);
    crate::share::PRETEND.store(true, std::sync::atomic::Ordering::Relaxed);
    play(async {
        let (anna, luca, sara) = (Someone::new("anna").await, Someone::new("luca").await, Someone::new("sara").await);
        tokio::join!(befriend(&anna, &luca), befriend(&anna, &sara));
        anna.act(Action::CreateGroup { name: "Gita".into(), people: vec![luca.me.clone(), sara.me.clone()] });
        let gid = wait("gruppo", || anna.hub.store.chats(Some(&anna.account), "", store::Section::Chats, 50).unwrap().into_iter().find(|c| c.title == "Gita").map(|c| c.id)).await;
        for one in [&luca, &sara] {
            one.becomes(&gid, role::TACITUS_INVITE).await;
            one.act(Action::Respond { chat: gid.clone(), accept: true });
            one.becomes(&gid, role::TACITUS_GROUP).await;
        }
        let count = |one: &Someone, people: usize| {
            let (hub, account, gid) = (one.hub.clone(), one.account.clone(), gid.clone());
            async move { wait(&format!("{people} nella chiamata"), || (hub.live(&account, &gid).in_call.len() == people).then_some(())).await }
        };
        anna.call(&gid, false);
        // Lo sa anche chi non è entrato.
        count(&sara, 1).await;
        luca.call(&gid, true);
        anna.sees(&luca.me).await;
        tokio::join!(anna.hears(&luca, 440.0), luca.hears(&anna, 700.0));
        luca.act(Action::Share { on: true });
        anna.sees_screen(&luca.me).await;
        // Con chi entra la chiave cambia, e gli altri continuano a sentirsi.
        sara.call(&gid, false);
        tokio::join!(count(&anna, 3), count(&luca, 3));
        sara.sees(&luca.me).await;
        tokio::join!(sara.sees_screen(&luca.me), anna.sees_screen(&luca.me));
        sara.hears(&anna, 600.0).await;
        luca.hears(&sara, 800.0).await;
        anna.hears(&luca, 1000.0).await;
        anna.act(Action::HangUp);
        tokio::join!(count(&luca, 2), count(&anna, 2), anna.at(None));
        luca.hears(&sara, 500.0).await;
        sara.hears(&luca, 900.0).await;
        sara.act(Action::HangUp);
        luca.act(Action::HangUp);
        tokio::join!(count(&anna, 0), luca.at(None), sara.at(None));
    });
}

#[test]
#[ignore = "serve un server Tacitus di prova"]
fn due_dispositivi() {
    play(async {
        let (mut anna, luca, mut sara) = (Someone::new("anna").await, Someone::new("luca").await, Someone::new("sara").await);
        befriend(&anna, &luca).await;
        befriend(&anna, &sara).await;
        sara.off().await;

        // Un secondo computer entra con la stessa identità, approvato dal primo.
        let mut casa = Someone::waiting(&anna.me).await;
        anna.off().await;
        pairing::tests::approve((&anna.hub, &anna.account), (&casa.hub, &casa.account)).await;
        casa.online().await;
        casa.me = casa.hub.store.setting(&format!("me {}", casa.account)).unwrap();
        assert_eq!(casa.me, anna.me);
        anna.on().await;
        casa.becomes(&luca.me, role::PLAIN).await;

        // A chi non è in linea non si può ancora scrivere: il messaggio aspetta e parte da solo quando torna.
        casa.becomes(&sara.me, role::PLAIN).await;
        casa.write(&sara.me, "ti scrivo dal secondo");
        tokio::time::sleep(Duration::from_secs(2)).await;
        let her = sara.me.clone();
        let waits = |one: &Someone| one.hub.store.messages(&one.account, &her, 9).unwrap().iter().any(|m| m.status == delivery::PENDING);
        assert!(waits(&casa));
        sara.on().await;
        sara.reads(&anna.me, "ti scrivo dal secondo").await;
        wait("partito", || (!waits(&casa)).then_some(())).await;

        // Un gruppo nato mentre l'altro dispositivo era spento: chi c'è già non è appena arrivato.
        anna.off().await;
        casa.act(Action::CreateGroup { name: "Vecchi amici".into(), people: vec![luca.me.clone(), sara.me.clone()] });
        let invited = |one: &Someone| one.hub.store.chats(Some(&one.account), "", store::Section::Chats, 50).unwrap().into_iter().find(|c| c.role == role::TACITUS_INVITE);
        let old = wait("invito", || invited(&sara)).await.id;
        for one in [&luca, &sara] {
            one.becomes(&old, role::TACITUS_INVITE).await;
            one.act(Action::Respond { chat: old.clone(), accept: true });
            one.becomes(&old, role::TACITUS_GROUP).await;
        }
        casa.reads(&old, "sara ora fa parte del gruppo").await;
        anna.on().await;
        anna.becomes(&old, role::TACITUS_GROUP).await;
        sara.write(&old, "eccoci tutti");
        anna.reads(&old, "eccoci tutti").await;
        assert!(!anna.hub.store.messages(&anna.account, &old, 50).unwrap().iter().any(|m| m.id.starts_with("ingresso-")));

        // Quello che arriva lo vedono tutti e due, quello che parte da uno compare anche nell'altro.
        luca.write(&anna.me, "ciao a tutti e due");
        let hello = anna.reads(&luca.me, "ciao a tutti e due").await;
        casa.reads(&luca.me, "ciao a tutti e due").await;
        anna.write(&luca.me, "dal primo");
        assert!(casa.reads(&luca.me, "dal primo").await.from_me);
        casa.write(&luca.me, "dal secondo");
        let mine = anna.reads(&luca.me, "dal secondo").await;
        luca.reads(&anna.me, "dal secondo").await;
        casa.act(Action::Edit { chat: luca.me.clone(), id: mine.id.clone(), text: "dal secondo, corretto".into() });
        assert!(anna.reads(&luca.me, "dal secondo, corretto").await.edited);
        casa.act(Action::React { chat: luca.me.clone(), id: hello.id.clone(), emoji: "👍".into() });
        anna.finds(&luca.me, "reazione", |m| m.id == hello.id && !m.reactions.is_empty()).await;

        // Anche i messaggi fissati, la foto e il nome valgono per tutti e due i dispositivi.
        casa.act(Action::PinMessage { chat: luca.me.clone(), id: hello.id.clone(), on: true });
        anna.pinned(&luca.me, &[&hello.id]).await;
        luca.act(Action::PinMessage { chat: anna.me.clone(), id: mine.id.clone(), on: true });
        for one in [&anna, &casa] {
            one.pinned(&luca.me, &[&mine.id, &hello.id]).await;
        }
        casa.act(Action::ProfilePhoto { path: Some(casa.picture("profilo.png")) });
        for one in [&anna, &luca] {
            let seen = crate::actions::picture_path(&one.hub, &one.account, &anna.me).unwrap();
            wait("foto sull'altro dispositivo", || seen.exists().then_some(())).await;
        }

        // Le note a sé stessi, e quali chat stanno in alto o in archivio.
        anna.write(NOTES, "comprare il pane");
        let note = casa.reads(NOTES, "comprare il pane").await;
        assert!(note.from_me);
        casa.act(Action::PinMessage { chat: NOTES.into(), id: note.id.clone(), on: true });
        anna.pinned(NOTES, &[&note.id]).await;
        casa.act(Action::Edit { chat: NOTES.into(), id: note.id.clone(), text: "comprare il latte".into() });
        anna.reads(NOTES, "comprare il latte").await;
        let chosen = |one: &Someone| one.hub.store.chat(&one.account, &luca.me).map(|c| (c.pinned, c.archived)).unwrap();
        casa.act(Action::PinChat { chat: luca.me.clone(), on: true });
        wait("chat fissata", || (chosen(&anna) == (true, false)).then_some(())).await;
        anna.act(Action::PinChat { chat: luca.me.clone(), on: false });
        anna.act(Action::Archive { chat: luca.me.clone(), on: true });
        wait("chat archiviata", || (chosen(&casa) == (false, true)).then_some(())).await;
        anna.act(Action::Archive { chat: luca.me.clone(), on: false });
        wait("chat tolta dall'archivio", || (chosen(&casa) == (false, false)).then_some(())).await;

        // Da chi accettare le foto.
        let files = |one: &Someone, who: &str| one.hub.live(&one.account, who).files;
        casa.act(Action::AcceptFiles { chat: luca.me.clone(), consent: Consent::Allow });
        wait("foto accettate", || (files(&anna, &luca.me) == Consent::Allow).then_some(())).await;
        anna.act(Action::AcceptFiles { chat: String::new(), consent: Consent::Block });
        wait("foto spente", || (files(&casa, "") == Consent::Block).then_some(())).await;
        casa.act(Action::AcceptFiles { chat: String::new(), consent: Consent::Allow });
        wait("foto riaccese", || (files(&anna, "") == Consent::Allow).then_some(())).await;

        // Un gruppo creato su uno vale per tutti e due, e i voti si vedono con chi li ha dati.
        casa.act(Action::CreateGroup { name: "Gita".into(), people: vec![luca.me.clone()] });
        let named = |one: &Someone, role: i64| {
            let (hub, account) = (one.hub.clone(), one.account.clone());
            async move { wait("gruppo", || hub.store.chats(Some(&account), "", store::Section::Chats, 50).unwrap().into_iter().find(|c| c.title == "Gita" && c.role == role).map(|c| c.id)).await }
        };
        let gid = named(&luca, role::TACITUS_INVITE).await;
        luca.act(Action::Respond { chat: gid.clone(), accept: true });
        luca.becomes(&gid, role::TACITUS_GROUP).await;
        anna.becomes(&gid, role::TACITUS_GROUP).await;
        casa.act(Action::Poll { chat: gid.clone(), question: "dove?".into(), options: vec!["mare".into(), "monti".into()], multiple: false });
        let poll = luca.reads(&gid, "dove?").await;
        anna.finds(&gid, "sondaggio sull'altro dispositivo", |m| m.text == "dove?").await;
        luca.act(Action::Vote { chat: gid.clone(), id: poll.id.clone(), options: vec!["mare".into()] });
        anna.act(Action::Vote { chat: gid.clone(), id: poll.id.clone(), options: vec!["monti".into()] });
        for one in [&anna, &casa] {
            let seen = one.finds(&gid, "voti", |m| m.poll.len() == 2 && m.poll[0].who == ["luca"] && m.poll[1].mine).await;
            assert_eq!(seen.poll[1].votes, 1);
        }

        // Spento uno, l'altro gli racconta tutto; anche se poi si spegne prima che il primo torni.
        casa.off().await;
        luca.write(&gid, "chi porta il pranzo?");
        anna.reads(&gid, "chi porta il pranzo?").await;
        anna.write(&luca.me, "mentre casa era spenta");
        luca.reads(&anna.me, "mentre casa era spenta").await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        anna.off().await;
        casa.on().await;
        assert!(casa.reads(&luca.me, "mentre casa era spenta").await.from_me);
        casa.reads(&gid, "chi porta il pranzo?").await;
    });
}

/// Solo il primo passo, senza presentarsi: PIUMA_TACITUS_RETE=tacitus.example.com
#[test]
#[ignore = "usa la rete"]
fn un_server_vero_risponde() {
    play(async {
        let server = server_address(&std::env::var("PIUMA_TACITUS_RETE").unwrap()).unwrap();
        let (_, challenge) = dial(&server).await.unwrap();
        assert_eq!(decode(&challenge["nonce"]).unwrap().len(), 32);
    });
}
