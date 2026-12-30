//! La voce di un agente in una chiamata: ciò che dice al posto del microfono, e ciò che sente al posto dell'altoparlante.
//! Tutto a 16 kHz, mono, a 16 bit. Non finisce mai sul disco, e si cancella con la chiamata.

use std::collections::VecDeque;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

pub const RATE: usize = 16_000;
/// Quanto si ricorda di ciò che ha detto l'altra persona, mentre l'agente pensa.
const KEPT: usize = RATE * 60;
/// Oltre non si accoda: è un errore di chi invia.
const LONGEST: usize = RATE * 60 * 10;
/// Venti millesimi di secondo, la misura con cui si cerca la voce.
const STEP: usize = RATE / 50;
/// Sotto questo volume è silenzio o fruscio.
const LOUD: f32 = 400.0;
/// La pausa che chiude una frase.
const PAUSE: usize = RATE * 9 / 10;
const LONGEST_PHRASE: usize = RATE * 20;

#[derive(Default)]
struct Ear {
    kept: VecDeque<i16>,
    /// Quanti campioni sono passati dall'inizio della chiamata.
    end: u64,
    /// Fin dove l'agente ha già ascoltato.
    read: u64,
}

impl Ear {
    fn after(&self, from: u64) -> (Vec<i16>, u64) {
        let start = self.end - self.kept.len() as u64;
        let skip = from.max(start).min(self.end) - start;
        (self.kept.iter().skip(skip as usize).copied().collect(), self.end)
    }
}

#[derive(Default)]
pub struct Wire {
    mouth: Mutex<VecDeque<i16>>,
    ear: Mutex<Ear>,
}

impl Wire {
    fn mouth(&self) -> MutexGuard<'_, VecDeque<i16>> {
        self.mouth.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn ear(&self) -> MutexGuard<'_, Ear> {
        self.ear.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn clear(&self) {
        self.mouth().clear();
        *self.ear() = Ear::default();
    }

    /// Accoda ciò che l'agente dice. Restituisce quanti secondi mancano alla fine, o niente se è troppo.
    pub fn say(&self, samples: &[i16]) -> Option<f32> {
        let mut mouth = self.mouth();
        if mouth.len() + samples.len() > LONGEST {
            return None;
        }
        mouth.extend(samples);
        Some(mouth.len() as f32 / RATE as f32)
    }

    /// L'altra persona ha interrotto: ciò che restava da dire si butta.
    pub fn hush(&self) {
        self.mouth().clear();
    }

    /// C'è ancora qualcosa da dire.
    pub fn waiting(&self) -> bool {
        !self.mouth().is_empty()
    }

    /// Il prossimo pezzo da mandare; quando non c'è niente da dire, silenzio.
    pub fn next(&self, size: usize) -> Vec<i16> {
        let mut mouth = self.mouth();
        let ready = size.min(mouth.len());
        let mut out: Vec<i16> = mouth.drain(..ready).collect();
        out.resize(size, 0);
        out
    }

    pub fn hear(&self, samples: &[i16]) {
        let mut ear = self.ear();
        ear.end += samples.len() as u64;
        ear.kept.extend(samples);
        let extra = ear.kept.len().saturating_sub(KEPT);
        ear.kept.drain(..extra);
    }

    /// Da adesso in poi, per chi ascolta in diretta.
    pub fn end(&self) -> u64 {
        self.ear().end
    }

    pub fn after(&self, from: u64) -> (Vec<i16>, u64) {
        self.ear().after(from)
    }

    /// Aspetta che l'altra persona parli e finisca la frase. Niente se non parla entro `wait`, o se la chiamata finisce.
    pub fn phrase(&self, wait: Duration, going: impl Fn() -> bool) -> Option<Vec<i16>> {
        let asked = Instant::now();
        loop {
            let (heard, end) = {
                let ear = self.ear();
                ear.after(ear.read)
            };
            let alive = going();
            match cut(&heard) {
                Cut::Phrase(from, to) => {
                    self.ear().read = end - (heard.len() - to) as u64;
                    return Some(heard[from..to].to_vec());
                }
                // A chiamata finita vale anche una frase lasciata a metà.
                Cut::Open(from) if !alive => {
                    self.ear().read = end;
                    return Some(heard[from..].to_vec());
                }
                Cut::Silence if !alive || asked.elapsed() >= wait => {
                    // Se ha appena cominciato, la prima sillaba resta per la volta dopo.
                    self.ear().read = end.saturating_sub((RATE / 2).min(heard.len()) as u64);
                    return None;
                }
                _ => std::thread::sleep(Duration::from_millis(40)),
            }
        }
    }
}

enum Cut {
    Silence,
    /// Sta parlando, da qui.
    Open(usize),
    Phrase(usize, usize),
}

/// Trova la prima frase: comincia quando il volume sale per un attimo, finisce dopo una pausa.
fn cut(samples: &[i16]) -> Cut {
    let loud = |step: &[i16]| (step.iter().map(|s| f32::from(*s).powi(2)).sum::<f32>() / step.len() as f32).sqrt() > LOUD;
    let (mut start, mut last, mut run) = (None, 0, 0);
    for (at, step) in samples.chunks_exact(STEP).enumerate() {
        let end = (at + 1) * STEP;
        if loud(step) {
            run += 1;
            // Un colpo secco non è una parola.
            if run >= 4 {
                start.get_or_insert((end - run * STEP).saturating_sub(RATE / 5));
                last = end;
            }
        } else {
            run = 0;
        }
        if let Some(from) = start
            && (end - last >= PAUSE || end - from >= LONGEST_PHRASE)
        {
            return Cut::Phrase(from, end);
        }
    }
    start.map_or(Cut::Silence, Cut::Open)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(seconds: f32) -> Vec<i16> {
        (0..(seconds * RATE as f32) as usize).map(|i| ((i as f32 * 0.17).sin() * 6000.0) as i16).collect()
    }

    fn quiet(seconds: f32) -> Vec<i16> {
        vec![20; (seconds * RATE as f32) as usize]
    }

    #[test]
    fn parla_in_ordine_e_poi_tace() {
        let wire = Wire::default();
        assert_eq!(wire.next(3), [0, 0, 0]);
        wire.say(&[1, 2, 3, 4]).unwrap();
        assert_eq!(wire.next(3), [1, 2, 3]);
        assert_eq!(wire.next(3), [4, 0, 0]);
        wire.say(&[5; 100]).unwrap();
        wire.hush();
        assert_eq!(wire.next(2), [0, 0]);
        assert!(wire.say(&vec![0; LONGEST + 1]).is_none());
    }

    #[test]
    fn sente_una_frase_alla_volta() {
        let wire = Wire::default();
        for part in [quiet(1.0), tone(1.0), quiet(0.3), tone(0.5), quiet(1.2), tone(0.6), quiet(1.0)] {
            wire.hear(&part);
        }
        let seconds = |heard: Vec<i16>| heard.len() as f32 / RATE as f32;
        // La pausa breve non divide la frase.
        let first = seconds(wire.phrase(Duration::ZERO, || true).unwrap());
        assert!((2.6..3.1).contains(&first), "{first}");
        let second = seconds(wire.phrase(Duration::ZERO, || true).unwrap());
        assert!((1.4..1.9).contains(&second), "{second}");
        assert!(wire.phrase(Duration::ZERO, || true).is_none());
        // Un colpo breve non è una frase; una lasciata a metà vale se la chiamata finisce.
        wire.hear(&tone(0.04));
        wire.hear(&quiet(1.0));
        assert!(wire.phrase(Duration::ZERO, || true).is_none());
        wire.hear(&tone(0.5));
        assert!(wire.phrase(Duration::ZERO, || false).is_some());
    }

    #[test]
    fn chi_ascolta_in_diretta_non_perde_e_non_ripete() {
        let wire = Wire::default();
        wire.hear(&[1, 2]);
        let from = wire.end();
        wire.hear(&[3, 4]);
        let (heard, next) = wire.after(from);
        assert_eq!(heard, [3, 4]);
        assert!(wire.after(next).0.is_empty());
        // Chi resta indietro riparte da ciò che si ricorda.
        wire.hear(&vec![7; KEPT + 10]);
        assert_eq!(wire.after(from).0.len(), KEPT);
    }
}
