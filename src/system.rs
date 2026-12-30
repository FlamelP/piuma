//! Quello che cambia da un sistema all'altro: cartelle, apertura di file e link, programmi esterni.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result};

pub const MAC: bool = cfg!(target_os = "macos");

fn home() -> Option<PathBuf> {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).filter(|h| !h.is_empty()).map(PathBuf::from)
}

/// Cartella dei dati, accessibile solo all'utente: contiene le chat e le chiavi di accesso.
pub fn data_dir() -> Result<PathBuf> {
    let set = |name: &str| std::env::var_os(name).map(PathBuf::from).filter(|p| p.is_absolute());
    let base = if MAC {
        home().map(|h| h.join("Library/Application Support"))
    } else if cfg!(windows) {
        set("APPDATA").or_else(|| home().map(|h| h.join("AppData").join("Roaming")))
    } else {
        set("XDG_DATA_HOME").or_else(|| home().map(|h| h.join(".local/share")))
    };
    let dir = base.context(t!("cartella utente non trovata", "home folder not found"))?.join("Piuma");
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    }
    // Su Windows la cartella dei dati è già riservata all'utente.
    #[cfg(not(unix))]
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

pub fn downloads() -> PathBuf {
    if cfg!(target_os = "linux")
        && let Ok(found) = command("xdg-user-dir").arg("DOWNLOAD").output()
    {
        let path = PathBuf::from(String::from_utf8_lossy(&found.stdout).trim());
        if path.is_absolute() && path.is_dir() {
            return path;
        }
    }
    home().unwrap_or_default().join("Downloads")
}

/// Un programma esterno, senza la finestra nera che Windows aprirebbe.
pub fn command(program: impl AsRef<OsStr>) -> Command {
    #[allow(unused_mut)]
    let mut command = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(NO_WINDOW);
    }
    command
}

/// Cerca un programma accanto a Piuma, nei posti noti e poi nel PATH.
pub fn find(name: &str) -> Option<PathBuf> {
    let file = if cfg!(windows) { format!("{name}.exe") } else { name.to_string() };
    let beside = std::env::current_exe().ok().and_then(|p| Some(p.parent()?.to_path_buf()));
    let known = if MAC { &["/opt/homebrew/bin", "/usr/local/bin"][..] } else if cfg!(windows) { &[] } else { &["/usr/lib/piuma"][..] };
    let path = std::env::var_os("PATH").unwrap_or_default();
    let folders = beside.into_iter().chain(known.iter().map(PathBuf::from)).chain(std::env::split_paths(&path));
    folders.filter(|f| f.is_absolute()).map(|f| f.join(&file)).find(|p| p.is_file())
}

fn launch(target: &OsStr) -> bool {
    let mut command = if MAC {
        command("/usr/bin/open")
    } else if cfg!(windows) {
        let mut command = command("rundll32");
        command.arg("url.dll,FileProtocolHandler");
        command
    } else {
        command("xdg-open")
    };
    command.arg(target).status().is_ok_and(|s| s.success())
}

/// Una pagina delle impostazioni del sistema.
pub fn open_settings(page: &str) {
    let mut command = command(if cfg!(windows) { "explorer" } else { "/usr/bin/open" });
    if let Ok(mut child) = command.arg(page).spawn() {
        std::thread::spawn(move || child.wait());
    }
}

/// `url` comincia con http:// o https://, o è un collegamento fatto da Piuma (`mcp::Client`): lo garantisce chi chiama.
pub fn open_url(url: &str) -> bool {
    launch(url.as_ref())
}

/// I file arrivano da altri: il sistema li deve controllare prima di aprirli.
pub fn quarantine(path: &Path) {
    if MAC {
        let _ = command("/usr/bin/xattr").args(["-w", "com.apple.quarantine", "0081;00000000;Piuma;"]).arg(path).status();
    } else if cfg!(windows) {
        let mut mark = path.as_os_str().to_owned();
        mark.push(":Zone.Identifier");
        let _ = std::fs::write(mark, "[ZoneTransfer]\r\nZoneId=3\r\n");
    }
}

/// Fuori dal Mac un file ricevuto si apre solo se è un documento o un media: gli altri si mostrano nella cartella.
fn harmless(path: &Path) -> bool {
    const KNOWN: &str = " pdf txt md csv jpg jpeg png gif webp heic bmp mp4 mov m4v mkv webm avi 3gp mp3 m4a aac ogg opus oga wav flac doc docx xls xlsx ppt pptx odt ods odp rtf epub ics vcf zip ";
    let extension = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    !extension.is_empty() && KNOWN.contains(&format!(" {extension} "))
}

pub fn open_file(path: &Path) {
    if !path.is_absolute() {
        return;
    }
    quarantine(path);
    let target = if MAC || harmless(path) { path } else { path.parent().unwrap_or(path) };
    launch(target.as_os_str());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn i_programmi_ricevuti_non_partono() {
        assert!(harmless(Path::new("/x/Fattura.PDF")) && harmless(Path::new("/x/foto.jpeg")));
        for name in ["/x/a.exe", "/x/a.desktop", "/x/a.pdf.lnk", "/x/a.sh", "/x/a", "/x/a.js", "/x/a.docm"] {
            assert!(!harmless(Path::new(name)), "{name}");
        }
    }
}
