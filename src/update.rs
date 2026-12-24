//! Aggiornamenti: guarda se su GitHub c'è una versione nuova e, quando la persona lo chiede, la installa al posto di questa.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};

use crate::hub::Hub;
use crate::system::{MAC, command};

pub const CURRENT: &str = env!("CARGO_PKG_VERSION");
/// Impostazione: "0" se la persona non vuole che Piuma cerchi da sola.
pub const SETTING: &str = "updates";
const LATEST: &str = "https://api.github.com/repos/FlamelP/piuma/releases/latest";
/// Solo i file pubblicati nel progetto: qualunque altro indirizzo si rifiuta.
const FILES: &str = "https://github.com/FlamelP/piuma/releases/download/";
pub const PAGE: &str = "https://github.com/FlamelP/piuma/releases/latest";
const SUMS: &str = "SHA256SUMS.txt";
const EVERY: Duration = Duration::from_secs(12 * 3600);
/// Se GitHub non ha risposto si riprova prima.
const AGAIN: Duration = Duration::from_secs(15 * 60);
const HEAVIEST: u64 = 400 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    pub version: String,
    /// Nome e peso del file per questo computer.
    file: String,
    pub size: u64,
}

#[derive(Clone, Default, PartialEq)]
pub enum State {
    #[default]
    Quiet,
    Checking,
    /// Questa è già l'ultima.
    Latest,
    Ready(Release),
    Downloading(Release, u64),
    Installing(Release),
    /// Fatto: alla chiusura riparte questo programma.
    Done(PathBuf),
    Failed(String),
}

#[derive(Default)]
pub struct Updater {
    state: Mutex<State>,
}

impl Updater {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn state(&self) -> State {
        self.lock().clone()
    }

    pub fn set(&self, state: State) {
        *self.lock() = state;
    }

    fn busy(&self) -> bool {
        matches!(*self.lock(), State::Checking | State::Downloading(..) | State::Installing(_) | State::Done(_))
    }
}

/// Come è installata Piuma: da qui dipende come si sostituisce.
#[derive(Clone, Debug, PartialEq)]
enum Place {
    /// Piuma.app sul Mac.
    App(PathBuf),
    /// Una cartella qualunque, con il programma dentro.
    Folder(PathBuf),
    /// Il pacchetto .deb.
    Package,
    /// Per questo computer non c'è un file pronto.
    Unknown,
}

fn place(exe: &Path) -> Place {
    if MAC {
        let app = exe.ancestors().nth(3).filter(|p| p.extension().is_some_and(|e| e == "app"));
        // Aperta dal disco scaricato, senza trascinarla nelle Applicazioni: lì non si può scrivere.
        return match app {
            Some(app) if !app.starts_with("/Volumes") && !app.to_string_lossy().contains("/AppTranslocation/") => Place::App(app.into()),
            _ => Place::Unknown,
        };
    }
    if !cfg!(target_arch = "x86_64") {
        Place::Unknown
    } else if cfg!(target_os = "linux") && exe.starts_with("/usr") {
        Place::Package
    } else {
        Place::Folder(exe.into())
    }
}

fn file_for(place: &Place) -> Option<&'static str> {
    Some(match place {
        Place::App(_) => "Piuma-mac.dmg",
        Place::Folder(_) if cfg!(windows) => "Piuma-windows-x64.zip",
        Place::Folder(_) => "Piuma-linux-x64.tar.gz",
        Place::Package => "Piuma-linux-x64.deb",
        Place::Unknown => return None,
    })
}

fn numbers(version: &str) -> Option<[u32; 3]> {
    let mut parts = version.split('.').map(|n| n.parse().ok());
    let found = [parts.next()??, parts.next()??, parts.next()??];
    parts.next().is_none().then_some(found)
}

fn newer(found: &str, current: &str) -> bool {
    matches!((numbers(found), numbers(current)), (Some(found), Some(current)) if found > current)
}

/// La versione pubblicata, se è più recente di `current`.
fn latest(current: &str, place: &Place) -> Result<Option<Release>> {
    let mut answer = ureq::get(LATEST)
        .header("Accept", "application/vnd.github+json")
        .config()
        .timeout_global(Some(Duration::from_secs(30)))
        .build()
        .call()
        .context(t!("GitHub non risponde", "GitHub isn't answering"))?;
    let text = answer.body_mut().with_config().limit(2 * 1024 * 1024).read_to_string()?;
    read(&serde_json::from_str(&text)?, current, place)
}

fn read(answer: &serde_json::Value, current: &str, place: &Place) -> Result<Option<Release>> {
    let version = answer["tag_name"].as_str().unwrap_or_default().trim_start_matches('v').to_string();
    if !newer(&version, current) {
        return Ok(None);
    }
    let wanted = file_for(place).unwrap_or_default();
    let size = answer["assets"].as_array().into_iter().flatten().find(|a| a["name"] == wanted).and_then(|a| a["size"].as_u64());
    match size {
        Some(size) => Ok(Some(Release { version, file: wanted.into(), size })),
        // La versione c'è, ma per questo computer si passa dalla pagina.
        None => Ok(Some(Release { version, file: String::new(), size: 0 })),
    }
}

impl Release {
    /// Per le prove della finestra.
    pub fn sample() -> Self {
        Self { version: "0.9.0".into(), file: "Piuma-mac.dmg".into(), size: 50_780_662 }
    }

    /// Falso se si può solo scaricare a mano.
    pub fn installable(&self) -> bool {
        !self.file.is_empty()
    }

    fn url(&self, file: &str) -> String {
        format!("{FILES}v{}/{file}", self.version)
    }

    fn sum(&self) -> Result<String> {
        let text = ureq::get(self.url(SUMS)).call()?.body_mut().with_config().limit(64 * 1024).read_to_string()?;
        expected(&text, &self.file).context(t!("manca il codice di controllo", "the checksum is missing"))
    }

    fn download(&self, folder: &Path, mut progress: impl FnMut(u64)) -> Result<PathBuf> {
        let sum = self.sum()?;
        let target = folder.join(&self.file);
        let mut answer = ureq::get(self.url(&self.file)).call().context(t!("GitHub non risponde", "GitHub isn't answering"))?;
        let mut body = answer.body_mut().with_config().limit(HEAVIEST).reader();
        let mut file = std::fs::File::create(&target)?;
        let (mut hash, mut got, mut block) = (Sha256::new(), 0u64, vec![0u8; 1 << 18]);
        loop {
            let read = body.read(&mut block).context(t!("scaricamento interrotto", "download interrupted"))?;
            if read == 0 {
                break;
            }
            file.write_all(&block[..read])?;
            hash.update(&block[..read]);
            got += read as u64;
            progress(got);
        }
        file.sync_all()?;
        let digest: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
        if digest != sum {
            bail!(t!("il file ricevuto non è quello pubblicato", "the file received isn't the published one"));
        }
        Ok(target)
    }
}

/// La riga di SHA256SUMS che parla di `file`.
fn expected(sums: &str, file: &str) -> Option<String> {
    sums.lines().find_map(|line| {
        let (sum, name) = line.split_once(char::is_whitespace)?;
        let whole = sum.len() == 64 && sum.bytes().all(|b| b.is_ascii_hexdigit());
        (whole && name.trim_start_matches([' ', '*']) == file).then(|| sum.to_lowercase())
    })
}

fn done(command: &mut std::process::Command) -> Result<()> {
    let output = command.output()?;
    if !output.status.success() {
        eprintln!("aggiornamento: {}", String::from_utf8_lossy(&output.stderr).trim());
        bail!(t!("un passaggio dell'installazione non è riuscito", "one step of the installation failed"));
    }
    Ok(())
}

/// Mette la versione nuova al posto di questa. Dà il programma da far ripartire.
fn install(place: &Place, file: &Path, version: &str) -> Result<PathBuf> {
    let work = file.parent().context(t!("cartella mancante", "missing folder"))?;
    match place {
        Place::App(app) => {
            let disk = work.join("disco");
            std::fs::create_dir_all(&disk)?;
            done(command("/usr/bin/hdiutil").args(["attach", "-nobrowse", "-readonly", "-noautoopen", "-mountpoint"]).arg(&disk).arg(file))?;
            let fresh = app.with_file_name(".Piuma-nuova.app");
            let _ = std::fs::remove_dir_all(&fresh);
            let copied = done(command("/usr/bin/ditto").arg(disk.join("Piuma.app")).arg(&fresh));
            let _ = command("/usr/bin/hdiutil").args(["detach", "-force"]).arg(&disk).output();
            let swapped = copied.and_then(|()| genuine(&fresh, version)).and_then(|()| {
                let old = app.with_file_name(".Piuma-vecchia.app");
                let _ = std::fs::remove_dir_all(&old);
                std::fs::rename(app, &old)?;
                if let Err(e) = std::fs::rename(&fresh, app) {
                    std::fs::rename(&old, app)?;
                    return Err(e.into());
                }
                let _ = std::fs::remove_dir_all(&old);
                Ok(())
            });
            if swapped.is_err() {
                let _ = std::fs::remove_dir_all(&fresh);
            }
            swapped.map(|()| app.clone())
        }
        Place::Folder(exe) => {
            let out = work.join("nuova");
            std::fs::create_dir_all(&out)?;
            // Anche Windows ha tar, e apre pure gli zip.
            done(command("tar").arg("-xf").arg(file).arg("-C").arg(&out))?;
            replace(&out.join("Piuma"), exe)?;
            Ok(exe.clone())
        }
        Place::Package => {
            // Chiede la password con la finestra del sistema.
            done(command("pkexec").args(["dpkg", "-i"]).arg(file))?;
            Ok("/usr/bin/piuma".into())
        }
        Place::Unknown => bail!(t!("per questo computer va scaricata a mano", "for this computer you need to download it yourself")),
    }
}

/// L'app nel disco dev'essere Piuma, integra e della versione promessa.
fn genuine(app: &Path, version: &str) -> Result<()> {
    done(command("/usr/bin/codesign").args(["--verify", "--strict"]).arg(app))?;
    let info = app.join("Contents/Info.plist");
    for (key, value) in [("CFBundleIdentifier", "app.piuma.desktop"), ("CFBundleShortVersionString", version)] {
        let output = command("/usr/bin/plutil").args(["-extract", key, "raw"]).arg(&info).output()?;
        if String::from_utf8_lossy(&output.stdout).trim() != value {
            bail!(t!("il file ricevuto non è quello pubblicato", "the file received isn't the published one"));
        }
    }
    Ok(())
}

fn old(exe: &Path) -> PathBuf {
    exe.with_extension("vecchia")
}

/// Il programma aperto non si può sovrascrivere su Windows, ma rinominare sì. Va per ultimo: se qualcosa si ferma prima, resta quello di adesso.
fn replace(fresh: &Path, exe: &Path) -> Result<()> {
    let program = fresh.join(if cfg!(windows) { "Piuma.exe" } else { "piuma" });
    let home = exe.parent().context(t!("cartella mancante", "missing folder"))?;
    let place = |from: &Path, to: &Path| -> Result<()> {
        let beside = to.with_extension("nuova");
        std::fs::copy(from, &beside)?;
        std::fs::rename(&beside, to)?;
        Ok(())
    };
    if !program.is_file() {
        bail!(t!("il file ricevuto non è quello pubblicato", "the file received isn't the published one"));
    }
    for entry in std::fs::read_dir(fresh)? {
        let entry = entry?;
        if entry.file_type()?.is_file() && entry.path() != program {
            place(&entry.path(), &home.join(entry.file_name()))?;
        }
    }
    let _ = std::fs::remove_file(old(exe));
    std::fs::rename(exe, old(exe))?;
    if let Err(e) = place(&program, exe) {
        std::fs::rename(old(exe), exe)?;
        return Err(e);
    }
    Ok(())
}

fn work(hub: &Hub) -> PathBuf {
    hub.dir.join("aggiornamento")
}

fn here() -> Place {
    std::env::current_exe().map_or(Place::Unknown, |exe| place(&exe))
}

/// Cerca subito. `asked`: lo ha chiesto la persona, quindi vuole sapere anche se va storto.
pub fn check(hub: &Arc<Hub>, asked: bool) {
    let hub = hub.clone();
    std::thread::spawn(move || look(&hub, asked));
}

/// Falso se non si è potuto sapere.
fn look(hub: &Hub, asked: bool) -> bool {
    if hub.update.busy() {
        return true;
    }
    let before = hub.update.state();
    hub.update.set(State::Checking);
    hub.changed();
    let answer = latest(CURRENT, &here());
    let known = answer.is_ok();
    hub.update.set(match answer {
        Ok(Some(release)) => State::Ready(release),
        Ok(None) => State::Latest,
        Err(e) if asked => State::Failed(format!("{e:#}")),
        Err(e) => {
            eprintln!("aggiornamento: {e:#}");
            before
        }
    });
    hub.changed();
    known
}

/// All'avvio toglie gli avanzi dell'ultimo aggiornamento, poi cerca ogni mezza giornata.
pub fn start(hub: &Arc<Hub>) {
    let _ = std::fs::remove_dir_all(work(hub));
    if let Place::Folder(exe) = here() {
        let _ = std::fs::remove_file(old(&exe));
    }
    let hub = hub.clone();
    std::thread::spawn(move || {
        let mut last: Option<(SystemTime, Duration)> = None;
        // L'attesa non scorre mentre il computer dorme: si guarda spesso l'orologio.
        loop {
            std::thread::sleep(Duration::from_secs(20));
            let due = last.is_none_or(|(at, wait)| at.elapsed().map_or(true, |gone| gone > wait));
            if due && crate::pulse::online() && hub.store.setting(SETTING).as_deref() != Some("0") {
                let wait = if look(&hub, false) { EVERY } else { AGAIN };
                last = Some((SystemTime::now(), wait));
            }
        }
    });
}

/// Scarica e installa. La finestra si chiude e riapre quando lo stato è `Done`.
pub fn run(hub: &Arc<Hub>, release: Release) {
    if hub.update.busy() {
        return;
    }
    hub.update.set(State::Downloading(release.clone(), 0));
    hub.changed();
    let hub = hub.clone();
    std::thread::spawn(move || {
        let folder = work(&hub);
        let outcome = (|| {
            let _ = std::fs::remove_dir_all(&folder);
            std::fs::create_dir_all(&folder)?;
            let file = release.download(&folder, |got| {
                hub.update.set(State::Downloading(release.clone(), got));
                hub.changed();
            })?;
            hub.update.set(State::Installing(release.clone()));
            hub.changed();
            install(&here(), &file, &release.version)
        })();
        let _ = std::fs::remove_dir_all(&folder);
        hub.update.set(match outcome {
            Ok(program) => State::Done(program),
            Err(e) => State::Failed(format!("{e:#}")),
        });
        hub.changed();
    });
}

/// Da chiamare per ultimo, mentre Piuma si chiude: la versione nuova parte appena questa ha finito.
pub fn relaunch(hub: &Hub) {
    let State::Done(program) = hub.update.state() else { return };
    let mut next = if cfg!(windows) {
        command(&program)
    } else {
        let mut shell = command("/bin/sh");
        shell.args(["-c", if MAC { "sleep 1; exec /usr/bin/open -n \"$1\"" } else { "sleep 1; exec \"$1\"" }, "sh"]).arg(&program);
        shell
    };
    if let Err(e) = next.spawn() {
        eprintln!("aggiornamento: riavvio non riuscito: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(tag: &str) -> serde_json::Value {
        let names = ["Piuma-mac.dmg", "Piuma-windows-x64.zip", "Piuma-linux-x64.tar.gz", "Piuma-linux-x64.deb"];
        serde_json::json!({"tag_name": tag, "assets": names.map(|name| serde_json::json!({"name": name, "size": 7}))})
    }

    #[test]
    fn si_propone_solo_una_versione_piu_recente() {
        let place = Place::App("/Applications/Piuma.app".into());
        assert_eq!(read(&answer("v0.10.0"), "0.9.9", &place).unwrap().unwrap().file, "Piuma-mac.dmg");
        for old in ["v0.9.9", "v0.9.8", "v0.10", "domani", "v1.0.0-beta", ""] {
            assert_eq!(read(&answer(old), "0.9.9", &place).unwrap(), None, "{old}");
        }
        let by_hand = read(&answer("v1.0.0"), "0.9.9", &Place::Unknown).unwrap().unwrap();
        assert!(!by_hand.installable());
    }

    #[test]
    fn codice_di_controllo() {
        let sum = "AB".repeat(32);
        let sums = format!("{}  Piuma-mac.dmg.finto\n{sum}  Piuma-mac.dmg\nabc *Piuma-linux-x64.deb\n", "00".repeat(32));
        assert_eq!(expected(&sums, "Piuma-mac.dmg"), Some(sum.to_lowercase()));
        assert_eq!(expected(&sums, "Piuma-linux-x64.deb"), None);
        assert_eq!(expected(&sums, "altro"), None);
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn dove_si_puo_sostituire() {
        assert_eq!(place(Path::new("/Applications/Piuma.app/Contents/MacOS/piuma")), Place::App("/Applications/Piuma.app".into()));
        assert_eq!(place(Path::new("/Volumes/Piuma/Piuma.app/Contents/MacOS/piuma")), Place::Unknown);
        assert_eq!(place(Path::new("/x/target/release/piuma")), Place::Unknown);
    }

    #[test]
    fn sostituzione_in_una_cartella() {
        let name = if cfg!(windows) { "Piuma.exe" } else { "piuma" };
        let base = std::env::temp_dir().join(format!("piuma-prova-{}", std::process::id()));
        let (fresh, home) = (base.join("nuova"), base.join("casa"));
        std::fs::create_dir_all(&fresh).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        let exe = home.join(name);
        std::fs::write(&exe, "vecchio").unwrap();
        std::fs::write(home.join("mio.txt"), "mio").unwrap();
        // Senza programma dentro non si tocca niente.
        assert!(replace(&fresh, &exe).is_err());
        assert_eq!(std::fs::read_to_string(&exe).unwrap(), "vecchio");
        std::fs::write(fresh.join(name), "nuovo").unwrap();
        std::fs::write(fresh.join("LICENSE"), "testo").unwrap();
        replace(&fresh, &exe).unwrap();
        assert_eq!(std::fs::read_to_string(&exe).unwrap(), "nuovo");
        assert_eq!(std::fs::read_to_string(old(&exe)).unwrap(), "vecchio");
        assert_eq!(std::fs::read_to_string(home.join("LICENSE")).unwrap(), "testo");
        assert_eq!(std::fs::read_to_string(home.join("mio.txt")).unwrap(), "mio");
        std::fs::remove_dir_all(base).unwrap();
    }

    /// Scarica davvero l'ultima versione pubblicata e la mette al posto di una copia: si lancia a mano.
    /// PIUMA_PROVA è il percorso della copia da sostituire.
    #[test]
    #[ignore]
    fn aggiornamento_vero() {
        let target = PathBuf::from(std::env::var("PIUMA_PROVA").unwrap());
        let place = if MAC { Place::App(target.clone()) } else { Place::Folder(target.clone()) };
        let release = latest("0.0.1", &place).unwrap().unwrap();
        println!("TROVATA {release:?}");
        let folder = std::env::temp_dir().join("piuma-aggiornamento-prova");
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let file = release.download(&folder, |_| {}).unwrap();
        assert_eq!(std::fs::metadata(&file).unwrap().len(), release.size);
        assert_eq!(install(&place, &file, &release.version).unwrap(), target);
        // Una versione diversa da quella promessa si rifiuta, e la copia resta com'era.
        if MAC {
            assert!(install(&place, &file, "9.9.9").is_err());
            assert!(target.join("Contents/MacOS/piuma").is_file());
        }
        std::fs::remove_dir_all(folder).unwrap();
    }
}
