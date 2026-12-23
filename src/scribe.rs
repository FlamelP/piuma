//! Dalla voce al testo con Whisper, tutto sul Mac. Gira in un processo a parte che poi si chiude:
//! la memoria del modello si occupa solo mentre lavora.

use std::collections::HashSet;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, MutexGuard};

use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};

use crate::audio;
use crate::hub::{Hub, Notice};

const MODEL: &str = "ggml-large-v3-turbo-q5_0.bin";
const SOURCE: &str = "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-large-v3-turbo-q5_0.bin";
const SIZE: u64 = 574_041_195;
const DIGEST: &str = "394221709cd5ad1f40c46e6031ca61bce88931e6e088c188294c6d5a55ffa7e2";
const PROGRAMS: [&str; 2] = ["/opt/homebrew/bin/whisper-cli", "/usr/local/bin/whisper-cli"];

#[derive(Default)]
struct State {
    working: HashSet<String>,
    downloading: Option<u64>,
    /// Testo dettato, da mettere nel campo della sua chat.
    dictated: Vec<(String, String, String)>,
}

#[derive(Default)]
pub struct Scribe {
    state: Mutex<State>,
    /// Un lavoro alla volta: due modelli insieme occuperebbero troppo.
    turn: Mutex<()>,
}

impl Scribe {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn working(&self, id: &str) -> bool {
        self.state().working.contains(id)
    }

    /// Percentuale già scaricata del modello.
    pub fn downloading(&self) -> Option<u64> {
        self.state().downloading.map(|got| got * 100 / SIZE)
    }

    pub fn take_dictated(&self) -> Vec<(String, String, String)> {
        std::mem::take(&mut self.state().dictated)
    }
}

fn model(dir: &Path) -> PathBuf {
    dir.join("modelli").join(MODEL)
}

pub fn ready(dir: &Path) -> bool {
    model(dir).exists()
}

pub fn installed() -> bool {
    PROGRAMS.iter().any(|p| Path::new(p).exists())
}

/// Scarica il modello, solo quando la persona lo chiede.
pub fn fetch(hub: Arc<Hub>) {
    {
        let mut state = hub.scribe.state();
        if state.downloading.is_some() {
            return;
        }
        state.downloading = Some(0);
    }
    std::thread::spawn(move || {
        let result = download(&hub);
        hub.scribe.state().downloading = None;
        hub.notify(match result {
            Ok(()) => Notice::Done(t!("Trascrizione pronta", "Transcript ready").into()),
            Err(e) => Notice::Failed(tf!("Modello non scaricato: {e:#}", "Model not downloaded: {e:#}")),
        });
    });
}

fn download(hub: &Hub) -> Result<()> {
    let target = model(&hub.dir);
    std::fs::create_dir_all(target.parent().context(t!("cartella mancante", "missing folder"))?)?;
    let partial = target.with_extension("part");
    let mut answer = ureq::get(SOURCE).call().context(t!("il sito non risponde", "the site isn't answering"))?;
    let mut body = answer.body_mut().with_config().limit(SIZE + 1).reader();
    let mut file = std::fs::File::create(&partial)?;
    let (mut hash, mut got, mut block) = (Sha256::new(), 0u64, vec![0u8; 1 << 18]);
    loop {
        let read = body.read(&mut block).context(t!("scaricamento interrotto", "download interrupted"))?;
        if read == 0 {
            break;
        }
        file.write_all(&block[..read])?;
        hash.update(&block[..read]);
        got += read as u64;
        hub.scribe.state().downloading = Some(got);
        hub.changed();
    }
    let digest: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
    if digest != DIGEST {
        let _ = std::fs::remove_file(&partial);
        bail!(t!("il file ricevuto non è quello atteso", "the file received isn't the expected one"));
    }
    std::fs::rename(partial, target)?;
    Ok(())
}

/// Trascrive un file audio. Blocca fino alla fine.
pub fn transcribe(dir: &Path, source: &Path) -> Result<String> {
    let program = PROGRAMS.iter().find(|p| Path::new(p).exists()).context(t!("Whisper non è installato", "Whisper isn't installed"))?;
    let model = model(dir);
    if !model.exists() {
        bail!(t!("manca il modello di Whisper: si scarica dalle impostazioni di Piuma", "Whisper's model is missing: download it from Piuma's settings"));
    }
    let samples = audio::read(source)?;
    let samples: Vec<f32> = samples.iter().map(|s| f32::from(*s) / 32768.0).collect();
    let samples = audio::resample(&samples, audio::RATE, 16_000);
    let name = format!("piuma-voce-{}-{}.wav", std::process::id(), jiff::Timestamp::now().as_nanosecond());
    let wav = std::env::temp_dir().join(name);
    std::fs::write(&wav, audio::wav(&samples.iter().map(|s| (s * 32767.0) as i16).collect::<Vec<_>>(), 16_000))?;
    let output = Command::new(program).arg("-m").arg(&model).arg("-f").arg(&wav).args(["-l", "auto", "-nt", "-np", "-t", "4"]).output();
    let _ = std::fs::remove_file(&wav);
    let output = output?;
    if !output.status.success() {
        bail!(t!("Whisper si è fermato", "Whisper stopped"));
    }
    let text = tidy(&String::from_utf8_lossy(&output.stdout));
    if text.is_empty() {
        bail!(t!("non si sente nessuna parola", "no words can be heard"));
    }
    Ok(text)
}

/// Una riga per frase diventa un testo solo; le note tra quadre, come [Musica], si tolgono.
fn tidy(text: &str) -> String {
    let lines = text.lines().map(str::trim).filter(|l| !l.is_empty() && !(l.starts_with('[') && l.ends_with(']')));
    lines.collect::<Vec<_>>().join(" ")
}

/// Trascrive un messaggio vocale e conserva il testo accanto al messaggio.
pub fn message(hub: Arc<Hub>, account: String, chat: String, id: String, file: PathBuf) {
    if !hub.scribe.state().working.insert(id.clone()) {
        return;
    }
    std::thread::spawn(move || {
        let turn = hub.scribe.turn.lock().unwrap_or_else(|p| p.into_inner());
        let result = transcribe(&hub.dir, &file).and_then(|text| hub.store.set_transcript(&account, &chat, &id, &text));
        drop(turn);
        hub.scribe.state().working.remove(&id);
        match result {
            Ok(()) => hub.changed(),
            Err(e) => hub.notify(Notice::Failed(tf!("Vocale non trascritto: {e:#}", "Voice message not transcribed: {e:#}"))),
        }
    });
}

/// Trasforma in testo una registrazione appena fatta, che poi si butta.
pub fn dictate(hub: Arc<Hub>, account: String, chat: String, file: PathBuf) {
    let key = format!("dettato {account} {chat}");
    if !hub.scribe.state().working.insert(key.clone()) {
        return;
    }
    std::thread::spawn(move || {
        let turn = hub.scribe.turn.lock().unwrap_or_else(|p| p.into_inner());
        let result = transcribe(&hub.dir, &file);
        drop(turn);
        let _ = std::fs::remove_file(&file);
        let mut state = hub.scribe.state();
        state.working.remove(&key);
        match result {
            Ok(text) => {
                state.dictated.push((account, chat, text));
                drop(state);
                hub.changed();
            }
            Err(e) => {
                drop(state);
                hub.notify(Notice::Failed(tf!("Dettato non riuscito: {e:#}", "Dictation failed: {e:#}")));
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn il_testo_di_whisper_si_ripulisce() {
        assert_eq!(tidy("\n [Musica]\n Ciao, come stai?\n  Ci vediamo domani. \n"), "Ciao, come stai? Ci vediamo domani.");
        assert_eq!(tidy("[BLANK_AUDIO]\n"), "");
    }
}
