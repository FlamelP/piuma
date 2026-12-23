//! Toglie dal microfono la voce degli altri che esce dagli altoparlanti. Sul Mac lo fa il sistema.

use sonora::config::{EchoCanceller, HighPassFilter, NoiseSuppression};
use sonora::{AudioProcessing, Config, StreamConfig};

/// Dieci millesimi di secondo a 16 kHz: il passo con cui lavora il filtro.
const STEP: usize = 160;

pub struct Eco {
    filter: AudioProcessing,
    played: Vec<f32>,
    heard: Vec<f32>,
}

impl Eco {
    pub fn new() -> Self {
        let format = StreamConfig::new(16_000, 1);
        let config = Config {
            echo_canceller: Some(EchoCanceller::default()),
            high_pass_filter: Some(HighPassFilter::default()),
            noise_suppression: Some(NoiseSuppression::default()),
            ..Default::default()
        };
        let filter = AudioProcessing::builder().config(config).capture_config(format).render_config(format).build();
        Self { filter, played: Vec::new(), heard: Vec::new() }
    }

    /// Quello che è appena uscito dagli altoparlanti: va detto prima di passare il microfono.
    pub fn played(&mut self, samples: &[f32]) {
        self.played.extend(samples);
        let whole = self.played.len() / STEP * STEP;
        for part in self.played[..whole].chunks_exact(STEP) {
            let mut unused = [0.0; STEP];
            if let Err(e) = self.filter.process_render_f32(&[part], &mut [&mut unused]) {
                eprintln!("eco: {e:?}");
            }
        }
        self.played.drain(..whole);
    }

    /// Un campione del microfono; quelli ripuliti escono a gruppi.
    pub fn heard(&mut self, sample: f32, mut out: impl FnMut(f32)) {
        self.heard.push(sample);
        if self.heard.len() < STEP {
            return;
        }
        let mut clean = [0.0; STEP];
        // Se il filtro si guasta è meglio farsi sentire con l'eco che non farsi sentire.
        if let Err(e) = self.filter.process_capture_f32(&[&self.heard], &mut [&mut clean]) {
            eprintln!("eco: {e:?}");
            clean.copy_from_slice(&self.heard);
        }
        self.heard.clear();
        clean.into_iter().for_each(&mut out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn loudness(samples: &[f32]) -> f32 {
        10.0 * (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32 + 1e-12).log10()
    }

    /// Rumore a sillabe: abbastanza simile a una voce per il filtro, e sempre uguale.
    fn voice(seed: u32, len: usize, pace: f32) -> Vec<f32> {
        let (mut seed, mut low) = (seed, 0.0);
        (0..len)
            .map(|n| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                low += ((seed >> 16) as f32 / 65_536.0 - 0.5 - low) * 0.35;
                low * (std::f32::consts::TAU * pace * n as f32 / 16_000.0).sin().max(0.0)
            })
            .collect()
    }

    #[test]
    fn toglie_l_eco_e_lascia_la_voce() {
        const SECOND: usize = 16_000;
        let (far, near) = (voice(7, SECOND * 10, 3.0), voice(99, SECOND * 10, 2.2));
        // Un ritardo di 120 ms, blocchi disuguali, e la voce vicina solo negli ultimi tre secondi.
        let echo = |n: usize| n.checked_sub(1920).map_or(0.0, |at| far[at] * 0.6);
        let talking = SECOND * 7;
        let mut eco = Eco::new();
        let mut out = Vec::new();
        for start in (0..far.len()).step_by(441) {
            let end = (start + 441).min(far.len());
            eco.played(&far[start..end]);
            for n in start..end {
                eco.heard(echo(n) + if n >= talking { near[n] } else { 0.0 }, |s| out.push(s));
            }
        }
        let alone = SECOND * 4..talking;
        let before: Vec<f32> = alone.clone().map(echo).collect();
        assert!(loudness(&before) - loudness(&out[alone]) > 25.0);
        let end = out.len();
        assert!(loudness(&out[talking..end]) > loudness(&near[talking..]) - 9.0, "la voce vicina deve restare");
    }
}
