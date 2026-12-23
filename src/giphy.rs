//! Ricerca delle GIF su GIPHY, con la chiave gratuita dell'utente. Parte solo quando si preme Invio.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};

use anyhow::{Context, Result, bail};
use serde_json::Value;

use crate::actions::{fetch, safe_name};

pub const KEY: &str = "giphy_key";

#[derive(Clone, Debug, PartialEq)]
pub struct Hit {
    pub title: String,
    pub still: PathBuf,
    still_url: String,
    /// Anteprima in movimento, scaricata solo passandoci sopra.
    pub moving: PathBuf,
    pub moving_url: String,
    pub file_name: String,
    pub file_url: String,
}

/// L'account e la chat che aspettano la GIF, e il file appena pronto.
type Wanted = (String, String, Receiver<Result<PathBuf>>);

#[derive(Default)]
pub struct Giphy {
    pub query: String,
    pub key: String,
    /// Quello che si è cercato davvero, diverso da quello che si sta scrivendo.
    pub searched: String,
    pub found: Option<Result<Vec<Hit>, String>>,
    receiver: Option<Receiver<Result<Vec<Hit>>>>,
    wanted: Option<Wanted>,
}

impl Giphy {
    pub fn search(&mut self, key: String, done: impl Fn() + Send + Clone + 'static) {
        let query = self.query.trim().to_string();
        self.searched = query.clone();
        self.found = None;
        let (sender, receiver) = channel();
        self.receiver = Some(receiver);
        std::thread::spawn(move || {
            let hits = ask(&query, &key);
            let list = hits.as_ref().map(Vec::clone).unwrap_or_default();
            let _ = sender.send(hits);
            done();
            // Le miniature arrivano poco alla volta, quattro insieme.
            let quarter = list.len().div_ceil(4).max(1);
            std::thread::scope(|scope| {
                for part in list.chunks(quarter) {
                    let done = done.clone();
                    scope.spawn(move || {
                        for hit in part {
                            if get(&hit.still_url, &hit.still).is_ok() {
                                done();
                            }
                        }
                    });
                }
            });
        });
    }

    pub fn searching(&self) -> bool {
        self.receiver.is_some()
    }

    pub fn adding(&self) -> bool {
        self.wanted.is_some()
    }

    pub fn clear(&mut self) {
        (self.query, self.searched, self.found, self.receiver) = Default::default();
    }

    pub fn add(&mut self, hit: &Hit, dir: PathBuf, account: &str, chat: &str, done: impl Fn() + Send + 'static) {
        let (sender, receiver) = channel();
        self.wanted = Some((account.into(), chat.into(), receiver));
        let (url, path) = (hit.file_url.clone(), dir.join(&hit.file_name));
        std::thread::spawn(move || {
            let _ = sender.send(get(&url, &path).map(|()| path));
            done();
        });
    }

    /// Raccoglie i risultati; restituisce la GIF pronta da allegare con la sua chat.
    pub fn collect(&mut self) -> Option<(String, String, Result<PathBuf>)> {
        if let Some(found) = self.receiver.as_ref().and_then(|r| r.try_recv().ok()) {
            self.receiver = None;
            self.found = Some(found.map_err(|e| format!("{e:#}")));
        }
        let file = self.wanted.as_ref()?.2.try_recv().ok()?;
        let (account, chat, _) = self.wanted.take()?;
        Some((account, chat, file))
    }
}

/// Scarica una volta sola, senza lasciare a metà un file con il nome definitivo.
pub fn get(url: &str, path: &Path) -> Result<()> {
    if path.exists() {
        return Ok(());
    }
    if !trusted(url) {
        bail!(t!("indirizzo non di GIPHY", "not a GIPHY address"));
    }
    let partial = path.with_extension("part");
    fetch(url, &partial).context(t!("GIF non scaricata", "GIF not downloaded"))?;
    std::fs::rename(partial, path)?;
    Ok(())
}

fn trusted(url: &str) -> bool {
    let host = url.strip_prefix("https://").and_then(|rest| rest.split(['/', '?', '#', ':']).next()).unwrap_or_default();
    host.ends_with(".giphy.com") && !host.contains('@')
}

fn ask(query: &str, key: &str) -> Result<Vec<Hit>> {
    let answer = ureq::get("https://api.giphy.com/v1/gifs/search")
        .query("api_key", key)
        .query("q", query)
        .query("limit", "30")
        .query("lang", t!("it", "en"))
        .query("rating", "pg-13")
        .call();
    let mut answer = match answer {
        Ok(answer) => answer,
        Err(ureq::Error::StatusCode(401 | 403)) => bail!(t!("GIPHY non riconosce la chiave. Controllala e riprova", "GIPHY doesn't recognise the key. Check it and try again")),
        Err(ureq::Error::StatusCode(429)) => bail!(t!("Hai finito le ricerche di quest'ora: la chiave gratuita ne concede 100", "You used up this hour's searches: the free key allows 100")),
        // L'errore originale conterrebbe l'indirizzo, e quindi la chiave.
        Err(_) => bail!(t!("GIPHY non risponde. Controlla la connessione e riprova", "GIPHY isn't answering. Check your connection and try again")),
    };
    let text = answer.body_mut().with_config().limit(4 * 1024 * 1024).read_to_string().context(t!("risposta di GIPHY illeggibile", "couldn't read GIPHY's answer"))?;
    let dir = std::env::temp_dir().join("piuma-giphy");
    std::fs::create_dir_all(&dir)?;
    read(&text, &dir)
}

fn read(text: &str, dir: &Path) -> Result<Vec<Hit>> {
    let json: Value = serde_json::from_str(text).context(t!("risposta di GIPHY illeggibile", "couldn't read GIPHY's answer"))?;
    let list = json["data"].as_array().context(t!("risposta di GIPHY illeggibile", "couldn't read GIPHY's answer"))?;
    let hit = |gif: &Value| {
        let id = safe_name(gif["id"].as_str()?);
        let url = |size: &str, what: &str| gif["images"][size][what].as_str().filter(|u| trusted(u)).map(String::from);
        let small = url("fixed_width", "mp4")?;
        // Oltre tre mega si manda la versione ridotta.
        let light = gif["images"]["original"]["mp4_size"].as_str().and_then(|s| s.parse::<u64>().ok()).is_some_and(|s| s < 3_000_000);
        Some(Hit {
            title: gif["title"].as_str().unwrap_or("GIF").to_string(),
            still: dir.join(format!("{id}.gif")),
            still_url: url("fixed_width_still", "url")?,
            moving: dir.join(format!("{id}.mp4")),
            moving_url: small.clone(),
            file_name: format!("gif-giphy-{id}.mp4"),
            file_url: url("original", "mp4").filter(|_| light).unwrap_or(small),
        })
    };
    Ok(list.iter().filter_map(hit).filter(|h| h.still.file_stem().is_some_and(|s| !s.is_empty())).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn i_risultati_vengono_solo_da_giphy() {
        let text = r#"{"data":[
          {"id":"a/../b","title":"Gatto","images":{"fixed_width":{"mp4":"https://media1.giphy.com/s.mp4"},
            "fixed_width_still":{"url":"https://media1.giphy.com/s.gif"},"original":{"mp4":"https://media1.giphy.com/o.mp4","mp4_size":"9000"}}},
          {"id":"x","images":{"fixed_width":{"mp4":"https://evil.test/s.mp4"},"fixed_width_still":{"url":"https://media1.giphy.com/s.gif"}}}]}"#;
        let hits = read(text, Path::new("/tmp")).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!((hits[0].file_name.as_str(), hits[0].file_url.as_str()), ("gif-giphy-ab.mp4", "https://media1.giphy.com/o.mp4"));
        for bad in ["http://media.giphy.com/a", "https://giphy.com.evil.test/a", "https://a@evil.test/.giphy.com"] {
            assert!(!trusted(bad), "{bad}");
        }
        assert!(read("{}", Path::new("/tmp")).is_err());
    }
}
