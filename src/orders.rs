//! Le operazioni che un altro programma, o un'AI collegata, chiede a Piuma oltre a scrivere un messaggio.
//! Le esegue la rete, come quando si preme un pulsante; qui si controlla che cosa si chiede e si racconta com'è andata.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::actions::Action;
use crate::api::{By, Fault, Outcome, fault, message, people, place, show, show_chat, text};
use crate::audio;
use crate::calls::{Call, Stage};
use crate::hub::{EVERYONE, Hub, Member, Notice, Status};
use crate::store::{ChatRow, Network, Store};
use crate::wire;

/// Quanto si aspetta la rete.
const PATIENCE: Duration = Duration::from_secs(40);

/// Vero o falso, scritto in uno dei modi in cui i programmi lo scrivono.
pub fn flag(arguments: &Value, key: &str) -> Option<bool> {
    match &arguments[key] {
        Value::Bool(on) => Some(*on),
        Value::Number(n) => Some(n.as_i64() != Some(0)),
        Value::String(word) => match word.as_str() {
            "true" | "1" => Some(true),
            "false" | "0" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

fn list(arguments: &Value, key: &str) -> Vec<String> {
    match &arguments[key] {
        Value::Array(all) => all.iter().filter_map(Value::as_str).map(String::from).collect(),
        Value::String(one) if !one.is_empty() => vec![one.clone()],
        _ => Vec::new(),
    }
}

/// Un audio o un'immagine da convertire: un file di altro genere non passa, quindi non c'è niente da proteggere.
pub fn media(arguments: &Value, key: &str) -> Outcome<PathBuf> {
    let given = PathBuf::from(text(arguments, key)?);
    let real = given.is_absolute().then(|| given.canonicalize().ok()).flatten().filter(|p| p.is_file());
    real.ok_or_else(|| Fault(400, tf!("{key}: serve il percorso completo di un file di questo computer", "{key}: give the full path of a file on this computer")))
}

/// Un file qualsiasi. A un'AI non si danno quelli nascosti, quelli dei programmi né l'archivio di Piuma: lì stanno chiavi e password.
pub fn file(hub: &Hub, by: By, arguments: &Value, key: &str) -> Outcome<PathBuf> {
    let real = media(arguments, key)?;
    if by == By::Ai && !fit_for_ai(&hub.dir, &real) {
        return fault(403, t!("un'AI non può inviare file nascosti o delle cartelle di sistema: copialo prima in una cartella normale, come Documenti", "an AI can't send hidden files or files in system folders: copy it to an ordinary folder first, such as Documents"));
    }
    Ok(real)
}

fn fit_for_ai(own: &Path, file: &Path) -> bool {
    let hidden = file.components().any(|c| {
        let name = c.as_os_str().to_string_lossy().to_lowercase();
        name.starts_with('.') || ["library", "appdata", "programdata"].contains(&name.as_str())
    });
    let own = own.canonicalize().unwrap_or_else(|_| own.into());
    // Le foto e i vocali ricevuti sì, il resto della cartella di Piuma no.
    file.starts_with(own.join("media")) || (!hidden && !file.starts_with(&own))
}

/// L'indirizzo di una persona: così com'è, oppure ricavato dal numero di telefono.
pub fn person(network: Network, given: &str) -> Outcome<String> {
    if network != Network::WhatsApp || given.contains('@') {
        return Ok(given.trim().into());
    }
    let digits: String = given.chars().filter(char::is_ascii_digit).collect();
    if digits.len() < 7 {
        return fault(400, tf!("{given}: scrivi il numero completo di prefisso, per esempio +39 333 1234567", "{given}: write the full number with the country code, for example +39 333 1234567"));
    }
    Ok(format!("{digits}@s.whatsapp.net"))
}

fn persons(network: Network, arguments: &Value, key: &str) -> Outcome<Vec<String>> {
    list(arguments, key).iter().map(|given| person(network, given)).collect()
}

fn network(store: &Store, by: By, arguments: &Value) -> Outcome<(String, Network)> {
    let id = text(arguments, "account")?;
    let Some(account) = store.accounts()?.into_iter().find(|a| a.id == id) else {
        return fault(404, t!("account non trovato", "account not found"));
    };
    if by == By::Ai && account.network == Network::Tacitus {
        return fault(403, t!("Le chat di Tacitus non sono aperte alle AI.", "Tacitus chats aren't open to AIs."));
    }
    if by == By::Ai && account.network == Network::Telegram {
        return fault(403, t!("Le regole di Telegram non permettono di usare le sue chat con le AI.", "Telegram's rules don't allow using its chats with AIs."));
    }
    Ok((account.id, account.network))
}

/// Fa un'azione e aspetta l'esito. Restituisce la chat che ne è nata, se ce n'è una.
fn act(hub: &Hub, account: &str, action: Action) -> Outcome<Option<String>> {
    if !matches!(hub.status(account), Some(Status::Online | Status::Syncing(_))) {
        return fault(503, t!("questo account non è collegato", "this account isn't connected"));
    }
    let _ = crate::actions::anticipate(&hub.store, account, &action)?;
    let Some(notices) = hub.ask(account, action, PATIENCE) else {
        return fault(504, t!("la rete non ha ancora risposto: controlla in Piuma prima di riprovare", "the network hasn't answered yet: check in Piuma before trying again"));
    };
    let mut born = None;
    for notice in notices {
        match notice {
            Notice::Failed(why) => return fault(409, why),
            Notice::Blocked(_) => return fault(409, t!("manca il permesso per il microfono o la fotocamera", "microphone or camera permission is missing")),
            Notice::Open { chat, .. } => born = Some(chat),
            _ => {}
        }
    }
    Ok(born)
}

/// Le persone di un gruppo indicate per nome, numero o id.
fn members(hub: &Hub, chat: &ChatRow, wanted: &[String]) -> Outcome<Vec<String>> {
    let all: Vec<Member> = people(hub, chat)?.into_iter().filter(|m| m.id != EVERYONE).collect();
    wanted
        .iter()
        .map(|name| {
            let number = person(chat.network, name).unwrap_or_default();
            let same = |m: &&Member| m.id == *name || m.address == *name || m.id == number || m.name.to_lowercase() == name.to_lowercase();
            match all.iter().filter(same).collect::<Vec<_>>()[..] {
                [one] => Ok(one.id.clone()),
                [] => fault(404, tf!("nel gruppo non c'è {name}", "{name} isn't in the group")),
                _ => fault(409, tf!("nel gruppo c'è più di un {name}: usa l'id", "there's more than one {name} in the group: use the id")),
            }
        })
        .collect()
}

/// Ciò che un'AI può chiedere, e il permesso che serve. Il resto non si annulla, o si nota troppo tardi.
fn permission(name: &str, arguments: &Value) -> Option<&'static str> {
    use crate::mcp::{CALLS, ENABLED, FILES, WRITES};
    Some(match name {
        "people" | "download" | "call" => ENABLED,
        "send" if ["file", "voice", "sticker"].iter().any(|k| !arguments[*k].is_null()) => FILES,
        "send" | "react" | "edit" | "read" | "poll" | "vote" | "forward" | "star" | "pin" | "chat_new" | "contact" | "group_new" => WRITES,
        "chat" if arguments["blocked"].is_null() && arguments["disappearing"].is_null() => WRITES,
        "group" if arguments["only_admins_write"].is_null() && arguments["only_admins_edit"].is_null() => WRITES,
        "members" if ["remove", "promote", "demote"].iter().all(|k| arguments[*k].is_null()) => WRITES,
        "call_start" | "call_answer" | "call_end" | "call_mute" | "call_say" | "call_listen" => CALLS,
        _ => return None,
    })
}

/// Controlla i permessi dati alle AI.
pub fn allowed(store: &Store, name: &str, arguments: &Value) -> Outcome<()> {
    use crate::mcp::{CALLS, ENABLED, FILES};
    let Some(permission) = permission(name, arguments) else {
        return fault(403, t!("un'AI non può farlo: lo può fare la persona, in Piuma", "an AI can't do this: the person can, in Piuma"));
    };
    if [ENABLED, permission].iter().any(|key| store.setting(key).as_deref() != Some("1")) {
        return fault(403, match permission {
            FILES => t!("L'invio di file e vocali è spento. La persona può accenderlo nelle impostazioni di Piuma.", "Sending files and voice messages is off. The person can turn it on in Piuma's settings."),
            CALLS => t!("Le chiamate sono spente. La persona può accenderle nelle impostazioni di Piuma.", "Calls are off. The person can turn them on in Piuma's settings."),
            _ => t!("L'invio è spento. La persona può accenderlo nelle impostazioni di Piuma. Intanto puoi usare prepara_bozza.", "Sending is off. The person can turn it on in Piuma's settings. Meanwhile you can use prepara_bozza."),
        });
    }
    Ok(())
}

pub fn run(hub: &Hub, by: By, name: &str, arguments: &Value) -> Outcome {
    let store = &hub.store;
    let done = || json!({"done": true});
    if let Some(name) = name.strip_prefix("call") {
        return call(hub, by, name.trim_start_matches('_'), arguments);
    }
    // Ciò che non riguarda una chat che c'è già.
    match name {
        "chat_new" => {
            let (account, network) = network(store, by, arguments)?;
            if network == Network::Telegram {
                return fault(409, t!("su Telegram una persona si cerca da Piuma", "on Telegram, look the person up in Piuma"));
            }
            return born(hub, &account, act(hub, &account, Action::NewChat { phone: text(arguments, "phone")?.into() })?);
        }
        "group_new" => {
            let (account, network) = network(store, by, arguments)?;
            let people = persons(network, arguments, "people")?;
            if people.is_empty() {
                return fault(400, tf!("manca {key}", "{key} is missing", key = "people"));
            }
            return born(hub, &account, act(hub, &account, Action::CreateGroup { name: text(arguments, "name")?.into(), people })?);
        }
        "group_join" => {
            let (account, _) = network(store, by, arguments)?;
            act(hub, &account, Action::Join { link: text(arguments, "link")?.into() })?;
            return Ok(done());
        }
        "status" => {
            let (account, _) = network(store, by, arguments)?;
            let words = arguments["text"].as_str().unwrap_or_default().to_string();
            let action = if arguments["file"].is_null() {
                Action::StatusText { text: text(arguments, "text")?.into() }
            } else {
                Action::StatusFile { path: file(hub, by, arguments, "file")?, caption: words }
            };
            act(hub, &account, action)?;
            return Ok(done());
        }
        "contact" => {
            let (account, network) = network(store, by, arguments)?;
            let who = person(network, text(arguments, if arguments["phone"].is_null() { "chat" } else { "phone" })?)?;
            let last = arguments["last_name"].as_str().unwrap_or_default().into();
            act(hub, &account, Action::SaveContact { chat: who, first: text(arguments, "first_name")?.into(), last })?;
            return Ok(done());
        }
        _ => {}
    }
    let chat = place(store, arguments)?;
    if by == By::Ai && !crate::mcp::open_to_ai(&chat) {
        return fault(403, t!("Le regole di Telegram non permettono di usare le sue chat con le AI.", "Telegram's rules don't allow using its chats with AIs."));
    }
    let (account, id) = (chat.account.as_str(), chat.id.clone());
    let on = || flag(arguments, "on").unwrap_or(true);
    let target = || message(store, &chat, text(arguments, "id")?);
    let actions = match name {
        "people" => {
            return Ok(people(hub, &chat)?.iter().filter(|m| m.id != EVERYONE).map(|m| json!({"id": m.id, "name": m.name, "admin": m.admin, "me": m.me})).collect());
        }
        "poll" => {
            let options: Vec<String> = list(arguments, "options").iter().map(|o| o.trim().to_string()).filter(|o| !o.is_empty()).collect();
            if !(2..=12).contains(&options.len()) {
                return fault(400, t!("un sondaggio ha da 2 a 12 risposte", "a poll has 2 to 12 options"));
            }
            vec![Action::Poll { chat: id, question: text(arguments, "question")?.into(), options, multiple: flag(arguments, "multiple").unwrap_or(false) }]
        }
        "vote" => {
            let (msg, options) = (target()?, list(arguments, "options"));
            if let Some(wrong) = options.iter().find(|o| !msg.poll.iter().any(|p| p.name == **o)) {
                return fault(400, tf!("il sondaggio non ha la risposta {wrong}", "the poll has no option {wrong}"));
            }
            vec![Action::Vote { chat: id, id: msg.id, options }]
        }
        "forward" => {
            let (msg, to) = (target()?, list(arguments, "to"));
            if to.is_empty() {
                return fault(400, tf!("manca {key}", "{key} is missing", key = "to"));
            }
            if let Some(wrong) = to.iter().find(|to| store.chat(account, to).is_none()) {
                return fault(404, tf!("chat non trovata: {wrong}", "chat not found: {wrong}"));
            }
            vec![Action::Forward { chat: id, id: msg.id, to }]
        }
        "star" => vec![Action::Star { chat: id, id: target()?.id, on: on() }],
        "pin" => vec![Action::PinMessage { chat: id, id: target()?.id, on: on() }],
        "retry" => {
            crate::queue::accept(hub, account, Action::Retry { chat: id, id: target()?.id });
            return Ok(done());
        }
        "download" => {
            let msg = target()?;
            if msg.once != 0 {
                return fault(403, t!("i messaggi da vedere una volta restano privati", "view once messages stay private"));
            }
            // Uno sticker può avere anche un suono.
            let sound = store.raw(account, &id, &msg.id).and_then(|raw| crate::whatsapp::sticker_sound(&raw));
            let sound = sound.map(|name| crate::actions::sound_path(hub, account, &name)).transpose()?;
            if !Path::new(&msg.file).is_file() || sound.is_some_and(|path| !path.is_file()) {
                act(hub, account, Action::Download { chat: id, id: msg.id.clone(), auto: false })?;
            }
            return Ok(show(store, &chat, &message(store, &chat, &msg.id)?));
        }
        "typing" => vec![Action::Typing { chat: id, on: on() }],
        "chat" => {
            let mut wanted = Vec::new();
            wanted.extend(flag(arguments, "pinned").map(|on| Action::PinChat { chat: id.clone(), on }));
            wanted.extend(flag(arguments, "archived").map(|on| Action::Archive { chat: id.clone(), on }));
            wanted.extend(flag(arguments, "blocked").map(|on| Action::Block { chat: id.clone(), on }));
            wanted.extend(flag(arguments, "unread").map(|on| if on { Action::MarkUnread { chat: id.clone() } } else { Action::Read { chat: id.clone() } }));
            wanted.extend(arguments["disappearing"].as_u64().map(|seconds| Action::Ephemeral { chat: id.clone(), seconds: seconds as u32 }));
            let hours = match &arguments["muted"] {
                Value::Bool(true) => Some(None),
                Value::Bool(false) => Some(Some(0)),
                Value::Number(hours) => hours.as_i64().filter(|h| (0..=8760).contains(h)).map(Some),
                _ => None,
            };
            wanted.extend(hours.map(|hours| Action::Mute { chat: id, hours }));
            wanted
        }
        "chat_clear" => vec![Action::Clear { chat: id }],
        "chat_delete" => vec![Action::DeleteChat { chat: id }],
        "delete_for_me" => {
            let id = target()?.id;
            // Un messaggio mai partito sta solo nella coda.
            let Some(action) = crate::queue::accept(hub, account, Action::DeleteForMe { chat: chat.id.clone(), id }) else { return Ok(done()) };
            vec![action]
        }
        _ if !chat.is_group() && !chat.is_channel() => return fault(400, t!("non è un gruppo", "not a group")),
        "group" => {
            let words = |key: &str| arguments[key].as_str().map(String::from);
            let mut wanted = Vec::new();
            wanted.extend(words("name").filter(|n| !n.trim().is_empty()).map(|name| Action::Rename { chat: id.clone(), name }));
            wanted.extend(words("description").map(|text| Action::Describe { chat: id.clone(), text }));
            let add = persons(chat.network, arguments, "add")?;
            wanted.extend((!add.is_empty()).then(|| Action::AddMembers { chat: id.clone(), people: add }));
            wanted.extend(flag(arguments, "only_admins_write").map(|on| Action::OnlyAdminsWrite { chat: id.clone(), on }));
            wanted.extend(flag(arguments, "only_admins_edit").map(|on| Action::OnlyAdminsEdit { chat: id, on }));
            wanted
        }
        "members" => {
            let mut wanted = Vec::new();
            let add = persons(chat.network, arguments, "add")?;
            if !add.is_empty() {
                wanted.push(Action::AddMembers { chat: id.clone(), people: add });
            }
            let named = |key: &str| {
                let names = list(arguments, key);
                if names.is_empty() { Ok(Vec::new()) } else { members(hub, &chat, &names) }
            };
            wanted.extend(named("remove")?.into_iter().map(|who| Action::RemoveMember { chat: id.clone(), id: who }));
            wanted.extend(named("promote")?.into_iter().map(|who| Action::SetAdmin { chat: id.clone(), id: who, on: true }));
            wanted.extend(named("demote")?.into_iter().map(|who| Action::SetAdmin { chat: id.clone(), id: who, on: false }));
            wanted
        }
        "invite" => {
            act(hub, account, Action::InviteLink { chat: id, reset: flag(arguments, "reset").unwrap_or(false) })?;
            return match hub.live(account, &chat.id).group.map(|g| g.invite).filter(|l| !l.is_empty()) {
                Some(link) => Ok(json!({"link": link})),
                None => fault(409, t!("il link non è arrivato", "the link didn't arrive")),
            };
        }
        "leave" => vec![Action::Leave { chat: id }],
        _ => return fault(404, t!("operazione sconosciuta", "unknown operation")),
    };
    if actions.is_empty() {
        return fault(400, t!("non hai chiesto nessuna modifica", "you didn't ask for any change"));
    }
    for action in actions {
        act(hub, account, action)?;
    }
    if by == By::Ai {
        hub.notify(Notice::Done(match name {
            "poll" | "forward" => tf!("Un'AI ha scritto a {}", "An AI wrote to {}", chat.title),
            _ => tf!("Un'AI ha cambiato qualcosa in {}", "An AI changed something in {}", chat.title),
        }));
    }
    Ok(done())
}

fn born(hub: &Hub, account: &str, chat: Option<String>) -> Outcome {
    match chat.and_then(|id| hub.store.chat(account, &id)) {
        Some(chat) => Ok(show_chat(&chat)),
        None => fault(409, t!("la chat non è arrivata: controlla in Piuma", "the chat didn't arrive: check in Piuma")),
    }
}

// ---- le chiamate ----

fn stage(stage: Stage) -> &'static str {
    match stage {
        Stage::Incoming => "incoming",
        Stage::Connecting => "connecting",
        Stage::Calling => "calling",
        Stage::Ringing => "ringing",
        Stage::Talking => "talking",
    }
}

pub fn show_call(call: Option<&Call>) -> Value {
    let Some(c) = call else { return json!({"state": "none"}) };
    json!({
        "state": stage(c.stage), "account": c.account, "chat": c.chat, "name": c.name, "video": c.video, "muted": c.muted,
        "agent": c.agent, "seconds": c.since.map_or(0, |s| s.elapsed().as_secs()),
    })
}

/// La chiamata in corso, se è un agente a parlare.
fn agents(hub: &Hub) -> Outcome<Call> {
    match hub.calls.current() {
        None => fault(409, t!("non c'è nessuna chiamata", "there's no call")),
        Some(call) if !call.agent => fault(409, t!("in questa chiamata parla la persona, non un agente", "the person is speaking in this call, not an agent")),
        Some(call) => Ok(call),
    }
}

fn call(hub: &Hub, by: By, name: &str, arguments: &Value) -> Outcome {
    let store = &hub.store;
    let current = || hub.calls.current().ok_or_else(|| Fault(409, t!("non c'è nessuna chiamata", "there's no call").into()));
    // Un'AI non ha una voce sua: se chiama lei, parla lei.
    let agent = by == By::Ai || flag(arguments, "agent").unwrap_or(false);
    // Come le chat, anche le chiamate di Tacitus restano chiuse alle AI.
    if by == By::Ai && hub.calls.current().is_some_and(|c| store.accounts().is_ok_and(|all| all.iter().any(|a| a.id == c.account && a.network == Network::Tacitus))) {
        return fault(403, t!("Le chat di Tacitus non sono aperte alle AI.", "Tacitus chats aren't open to AIs."));
    }
    match name {
        "" => {}
        "start" => {
            let chat = place(store, arguments)?;
            if chat.network == Network::Telegram {
                return fault(409, t!("le chiamate ci sono solo su WhatsApp e Tacitus", "calls only work on WhatsApp and Tacitus"));
            }
            let (video, link) = (flag(arguments, "video").unwrap_or(false), flag(arguments, "link").unwrap_or(false));
            if video && agent {
                return fault(400, t!("un agente chiama solo a voce", "an agent can only make voice calls"));
            }
            if link && !chat.id.ends_with("@g.us") {
                return fault(400, t!("il link della chiamata c'è solo nei gruppi WhatsApp", "call links only exist in WhatsApp groups"));
            }
            if hub.calls.current().is_some() {
                return fault(409, t!("C'è già una chiamata in corso", "There's already a call in progress"));
            }
            if !matches!(hub.status(&chat.account), Some(Status::Online | Status::Syncing(_))) {
                return fault(503, t!("questo account non è collegato", "this account isn't connected"));
            }
            if by == By::Ai {
                hub.notify(Notice::Done(tf!("Un'AI chiama {}", "An AI is calling {}", chat.title)));
            }
            *hub.calls.trouble() = None;
            hub.act(&chat.account, Action::Call { chat: chat.id, video, link, agent });
            settle(hub, |c| c.stage != Stage::Connecting && c.placed())?;
        }
        "answer" => {
            let call = current()?;
            if call.stage != Stage::Incoming {
                return fault(409, t!("nessuno sta chiamando", "nobody is calling"));
            }
            *hub.calls.trouble() = None;
            hub.act(&call.account, Action::Answer { camera: !agent && flag(arguments, "camera").unwrap_or(false), agent });
            settle(hub, |c| c.stage == Stage::Talking)?;
        }
        "end" => {
            let call = current()?;
            // Prima di riagganciare si finisce la frase, se non si ha fretta.
            if call.agent && !flag(arguments, "now").unwrap_or(false) {
                let asked = Instant::now();
                while hub.calls.wire.waiting() && hub.calls.agent_on() && asked.elapsed() < Duration::from_secs(20) {
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
            hub.act(&call.account, Action::HangUp);
            return Ok(json!({"done": true}));
        }
        "mute" => {
            let call = current()?;
            act(hub, &call.account, Action::Microphone { on: !flag(arguments, "on").unwrap_or(true) })?;
        }
        "agent" => {
            let call = current()?;
            act(hub, &call.account, Action::Agent { on: flag(arguments, "on").unwrap_or(true) })?;
        }
        "say" => {
            agents(hub)?;
            if flag(arguments, "stop").unwrap_or(false) {
                hub.calls.wire.hush();
                if arguments["file"].is_null() {
                    return Ok(json!({"seconds": 0}));
                }
            }
            let samples = audio::read_for_call(&media(arguments, "file")?).map_err(|e| Fault(400, tf!("audio illeggibile: {e:#}", "couldn't read the audio: {e:#}")))?;
            agents(hub)?;
            return match hub.calls.wire.say(&samples) {
                Some(seconds) => Ok(json!({"seconds": seconds})),
                None => fault(413, t!("troppo audio in attesa", "too much audio waiting")),
            };
        }
        "listen" => {
            agents(hub)?;
            if !(crate::scribe::ready(&hub.dir) && crate::scribe::installed()) {
                return fault(409, t!("per avere le parole accendi la trascrizione in Piuma, nelle Impostazioni, in \"Audio e foto\"", "to get the words, turn on transcription in Piuma, in Settings, under \"Audio and photos\""));
            }
            let wait = arguments["wait"].as_u64().or_else(|| arguments["wait"].as_str()?.parse().ok()).unwrap_or(20).clamp(1, 25);
            // Prima si finisce di parlare: ciò che l'altro dice intanto non si perde.
            let going = || hub.calls.agent_on();
            let heard = hub.calls.wire.phrase(Duration::from_secs(wait), going);
            let words = heard.as_ref().and_then(|h| transcribe(hub, h));
            let mut told = show_call(hub.calls.current().as_ref());
            told["heard"] = json!(heard.is_some());
            told["text"] = json!(words);
            return Ok(told);
        }
        _ => return fault(404, t!("operazione sconosciuta", "unknown operation")),
    }
    Ok(show_call(hub.calls.current().as_ref()))
}

/// Aspetta che la chiamata arrivi dove deve, o che si sappia perché no.
fn settle(hub: &Hub, there: impl Fn(&Call) -> bool) -> Outcome<()> {
    let asked = Instant::now();
    let mut seen = false;
    while asked.elapsed() < Duration::from_secs(25) {
        if let Some(why) = hub.calls.trouble().take() {
            return fault(409, why);
        }
        match hub.calls.current() {
            Some(call) if there(&call) => return Ok(()),
            Some(_) => seen = true,
            // Il motivo si scrive un attimo dopo che la chiamata si è chiusa.
            None if seen => {
                std::thread::sleep(Duration::from_millis(300));
                return fault(409, hub.calls.trouble().take().unwrap_or_else(|| t!("la chiamata è finita", "the call is over").into()));
            }
            None => {}
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    if seen { Ok(()) } else { fault(504, t!("la chiamata non è partita", "the call didn't start")) }
}

fn transcribe(hub: &Hub, heard: &[i16]) -> Option<String> {
    let path = std::env::temp_dir().join(format!("piuma-chiamata-{}.wav", jiff::Timestamp::now().as_nanosecond()));
    std::fs::write(&path, audio::wav(heard, wire::RATE as u32)).ok()?;
    let words = crate::scribe::transcribe(&hub.dir, &path);
    let _ = std::fs::remove_file(&path);
    words.ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Il giro completo di una voce vera: file, chiamata, frase, parole. Il modello di Whisper sta in PIUMA_PROVA_DIR.
    #[test]
    #[ignore = "servono un MP3 in PIUMA_PROVA_VOCE e il modello di Whisper"]
    fn una_voce_vera_si_dice_e_si_capisce() {
        let source = PathBuf::from(std::env::var("PIUMA_PROVA_VOCE").unwrap());
        let made = audio::to_voice(&source, std::env::temp_dir().join("piuma-prova-vera.ogg")).unwrap();
        assert!(made.seconds >= 1 && made.waveform.iter().any(|v| *v > 10));
        std::fs::remove_file(made.path).unwrap();
        let hub = Hub::new(Store::in_memory().unwrap(), std::env::var("PIUMA_PROVA_DIR").unwrap().into(), Default::default());
        let wire = &hub.calls.wire;
        wire.say(&audio::read_for_call(&source).unwrap()).unwrap();
        while wire.waiting() {
            wire.hear(&wire.next(960));
        }
        (0..20).for_each(|_| wire.hear(&[0; 960]));
        let heard = wire.phrase(Duration::ZERO, || true).unwrap();
        let words = transcribe(&hub, &heard).unwrap().to_lowercase();
        eprintln!("{words}");
        assert!(words.contains("arrivo"));
    }
}
