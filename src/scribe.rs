//! Dalla voce al testo con Whisper, tutto sul computer. whisper-cli sta accanto a Piuma: manca solo il modello. Gira in un processo a parte che poi si chiude:
//! la memoria del modello si occupa solo mentre lavora.

use std::collections::HashSet;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};

use crate::audio;
use crate::hub::{Hub, Notice};

const MODEL: &str = "ggml-large-v3-turbo-q5_0.bin";
const SOURCE: &str = "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-large-v3-turbo-q5_0.bin";
const SIZE: u64 = 574_041_195;
const DIGEST: &str = "394221709cd5ad1f40c46e6031ca61bce88931e6e088c188294c6d5a55ffa7e2";
const PROGRAM: &str = "whisper-cli";

#[derive(Default)]
struct State {
    working: HashSet<String>,
    downloading: Option<u64>,
    /// Lavori chiesti mentre il modello si scarica: partono appena c'è.
    waiting: Vec<Work>,
    /// Testo dettato, da mettere nel campo della sua chat.
    dictated: Vec<(String, String, String)>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Work {
    /// Un messaggio vocale: il testo si conserva accanto al messaggio.
    Message { account: String, chat: String, id: String, file: PathBuf },
    /// Una registrazione appena fatta, che diventa testo nel campo e poi si butta.
    Dictation { account: String, chat: String, file: PathBuf },
}

impl Work {
    fn key(&self) -> String {
        match self {
            Work::Message { id, .. } => id.clone(),
            Work::Dictation { account, chat, .. } => format!("dettato {account} {chat}"),
        }
    }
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

/// Che cosa si scarica e perché, prima di chiedere.
pub fn pitch() -> &'static str {
    t!(
        "I vocali diventano testo e puoi dettare i messaggi. Tutto succede su questo computer. Si scaricano 574 MB da Hugging Face, una volta sola.",
        "Voice messages become text and you can dictate messages. Everything happens on this computer. It downloads 574 MB from Hugging Face, just once."
    )
}

pub fn installed() -> bool {
    crate::system::find(PROGRAM).is_some()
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
        let waiting = {
            let mut state = hub.scribe.state();
            state.downloading = None;
            for work in &state.waiting.clone() {
                state.working.remove(&work.key());
            }
            std::mem::take(&mut state.waiting)
        };
        for work in waiting {
            match (&result, work) {
                (Ok(()), work) => start(hub.clone(), work),
                (Err(_), Work::Dictation { file, .. }) => drop(std::fs::remove_file(file)),
                _ => {}
            }
        }
        hub.notify(match result {
            Ok(()) => Notice::Done(t!("Trascrizione attivata", "Transcription is on").into()),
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
    let program = crate::system::find(PROGRAM).context(t!("Whisper non è installato", "Whisper isn't installed"))?;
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
    let output = crate::system::command(program).arg("-m").arg(&model).arg("-f").arg(&wav).args(["-l", "auto", "-nt", "-np", "-t", "4"]).output();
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

/// Comincia un lavoro, oppure lo mette in attesa se il modello si sta ancora scaricando.
pub fn start(hub: Arc<Hub>, work: Work) {
    {
        let mut state = hub.scribe.state();
        if !state.working.insert(work.key()) {
            return;
        }
        if state.downloading.is_some() {
            state.waiting.push(work);
            return;
        }
    }
    std::thread::spawn(move || {
        let (Work::Message { file, .. } | Work::Dictation { file, .. }) = &work;
        let turn = hub.scribe.turn.lock().unwrap_or_else(|p| p.into_inner());
        let result = transcribe(&hub.dir, file);
        drop(turn);
        let key = work.key();
        match work {
            Work::Message { account, chat, id, .. } => {
                let result = result.and_then(|text| hub.store.set_transcript(&account, &chat, &id, &text));
                hub.scribe.state().working.remove(&key);
                match result {
                    Ok(()) => hub.changed(),
                    Err(e) => hub.notify(Notice::Failed(tf!("Vocale non trascritto: {e:#}", "Voice message not transcribed: {e:#}"))),
                }
            }
            Work::Dictation { account, chat, file } => {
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
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cio_che_si_chiede_durante_lo_scaricamento_aspetta() {
        let hub = Hub::new(crate::store::Store::in_memory().unwrap(), std::env::temp_dir(), Default::default());
        hub.scribe.state().downloading = Some(SIZE / 2);
        let work = Work::Message { account: "wa-1".into(), chat: "1".into(), id: "A".into(), file: "/niente.ogg".into() };
        start(hub.clone(), work.clone());
        // Un secondo clic non lo mette in fila due volte.
        start(hub.clone(), work.clone());
        assert_eq!(hub.scribe.state().waiting, [work]);
        assert!(hub.scribe.working("A"));
        assert_eq!(hub.scribe.downloading(), Some(49));
    }

    #[test]
    fn il_testo_di_whisper_si_ripulisce() {
        assert_eq!(tidy("\n [Musica]\n Ciao, come stai?\n  Ci vediamo domani. \n"), "Ciao, come stai? Ci vediamo domani.");
        assert_eq!(tidy("[BLANK_AUDIO]\n"), "");
    }
}
