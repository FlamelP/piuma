//! Messaggi vocali: registrazione dal microfono e ascolto (Opus in contenitore Ogg).

use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, mpsc};

use anyhow::{Context, Result, bail};
use cpal::traits::{DeviceTrait, StreamTrait};
use unsafe_libopus as opus;

pub const RATE: u32 = 48_000;
/// Un'ora: oltre non si carica.
pub const LONGEST: usize = RATE as usize * 3600;
/// 20 ms, la durata usata da WhatsApp.
const FRAME: usize = 960;
/// Anticipo dichiarato nell'intestazione, in campioni a 48 kHz.
const PRESKIP: u16 = 312;

pub struct Encoder(*mut opus::OpusEncoder);

impl Encoder {
    /// `purpose` è `OPUS_APPLICATION_VOIP` per la voce, `OPUS_APPLICATION_AUDIO` per il resto.
    fn new(purpose: i32) -> Result<Self> {
        Self::at(RATE, purpose)
    }

    /// Per le chiamate: la voce esce dal microfono a 16 kHz.
    pub fn for_calls(rate: u32) -> Result<Self> {
        Self::at(rate, opus::OPUS_APPLICATION_VOIP)
    }

    fn at(rate: u32, purpose: i32) -> Result<Self> {
        let mut error = 0;
        // SAFETY: parametri validi; il puntatore viene liberato una sola volta in `drop`.
        let encoder = unsafe { opus::opus_encoder_create(rate as i32, 1, purpose, &mut error) };
        if error != opus::OPUS_OK || encoder.is_null() {
            bail!(t!("codificatore audio non disponibile", "audio encoder not available"));
        }
        Ok(Self(encoder))
    }

    /// `frame` dura quanto un pacchetto Opus: da 2,5 a 60 ms.
    pub fn encode(&mut self, frame: &[f32]) -> Result<Vec<u8>> {
        let mut packet = vec![0; 1500];
        // SAFETY: `frame` contiene i campioni mono dichiarati e `packet` ha la lunghezza dichiarata.
        let len = unsafe {
            opus::opus_encode_float(self.0, frame.as_ptr(), frame.len() as i32, packet.as_mut_ptr(), packet.len() as i32)
        };
        if len < 0 {
            bail!(tf!("codifica audio non riuscita ({len})", "audio encoding failed ({len})"));
        }
        packet.truncate(len as usize);
        Ok(packet)
    }
}

// SAFETY: il codificatore non è legato al filo che lo ha creato, e si usa solo con accesso esclusivo.
unsafe impl Send for Encoder {}

impl Drop for Encoder {
    fn drop(&mut self) {
        // SAFETY: puntatore creato da `opus_encoder_create` e non più usato.
        unsafe { opus::opus_encoder_destroy(self.0) }
    }
}

pub struct Decoder(*mut opus::OpusDecoder);

impl Decoder {
    pub fn new() -> Result<Self> {
        let mut error = 0;
        // SAFETY: come per il codificatore. In uscita sempre mono a 48 kHz.
        let decoder = unsafe { opus::opus_decoder_create(RATE as i32, 1, &mut error) };
        if error != opus::OPUS_OK || decoder.is_null() {
            bail!(t!("decodificatore audio non disponibile", "audio decoder not available"));
        }
        Ok(Self(decoder))
    }

    pub fn decode(&mut self, packet: &[u8], out: &mut Vec<f32>) -> Result<()> {
        const MAX: usize = 5760; // 120 ms, il massimo per un pacchetto Opus
        let start = out.len();
        out.resize(start + MAX, 0.0);
        // SAFETY: `out` ha MAX campioni liberi a partire da `start`.
        let len = unsafe {
            opus::opus_decode_float(self.0, packet.as_ptr(), packet.len() as i32, out[start..].as_mut_ptr(), MAX as i32, 0)
        };
        out.truncate(start + len.max(0) as usize);
        if len < 0 {
            bail!(tf!("audio danneggiato ({len})", "damaged audio ({len})"));
        }
        Ok(())
    }
}

// SAFETY: il decodificatore non è legato al filo che lo ha creato, e si usa solo con accesso esclusivo.
unsafe impl Send for Decoder {}

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: puntatore creato da `opus_decoder_create` e non più usato.
        unsafe { opus::opus_decoder_destroy(self.0) }
    }
}

/// Converte la frequenza per interpolazione lineare: sufficiente per la voce.
pub fn resample(samples: &[f32], from: u32, to: u32) -> Vec<f32> {
    if from == to || samples.is_empty() {
        return samples.to_vec();
    }
    let count = (samples.len() as u64 * to as u64 / from as u64) as usize;
    let step = from as f64 / to as f64;
    (0..count)
        .map(|i| {
            let at = i as f64 * step;
            let index = at as usize;
            let a = samples[index.min(samples.len() - 1)];
            let b = samples[(index + 1).min(samples.len() - 1)];
            a + (b - a) * (at - index as f64) as f32
        })
        .collect()
}

fn write_voice(path: &Path, samples: &[f32]) -> Result<()> {
    write(path, samples, opus::OPUS_APPLICATION_VOIP)
}

fn write(path: &Path, samples: &[f32], purpose: i32) -> Result<()> {
    use ogg::writing::{PacketWriteEndInfo, PacketWriter};
    let mut writer = PacketWriter::new(File::create(path)?);
    let serial = 1;
    let mut head = b"OpusHead\x01\x01".to_vec();
    head.extend(PRESKIP.to_le_bytes());
    head.extend(RATE.to_le_bytes());
    head.extend([0, 0, 0]);
    writer.write_packet(head, serial, PacketWriteEndInfo::EndPage, 0)?;
    let mut tags = b"OpusTags".to_vec();
    tags.extend(5u32.to_le_bytes());
    tags.extend(b"piuma");
    tags.extend(0u32.to_le_bytes());
    writer.write_packet(tags, serial, PacketWriteEndInfo::EndPage, 0)?;

    let mut encoder = Encoder::new(purpose)?;
    let frames = samples.len().div_ceil(FRAME).max(1);
    for index in 0..frames {
        let mut frame = [0.0; FRAME];
        let chunk = &samples[(index * FRAME).min(samples.len())..((index + 1) * FRAME).min(samples.len())];
        frame[..chunk.len()].copy_from_slice(chunk);
        let end = if index + 1 == frames {
            PacketWriteEndInfo::EndStream
        } else if index % 50 == 49 {
            PacketWriteEndInfo::EndPage
        } else {
            PacketWriteEndInfo::NormalPacket
        };
        writer.write_packet(encoder.encode(&frame)?, serial, end, ((index + 1) * FRAME) as u64)?;
    }
    Ok(())
}

/// Legge un audio a 48 kHz mono, a 16 bit: metà della memoria dei numeri in virgola mobile.
pub fn read(path: &Path) -> Result<Vec<i16>> {
    let extension = path.extension().and_then(|e| e.to_str()).unwrap_or_default().to_lowercase();
    if matches!(extension.as_str(), "ogg" | "opus" | "oga") { read_voice(path) } else { crate::video::read_sound(path, RATE) }
}

fn read_voice(path: &Path) -> Result<Vec<i16>> {
    let mut reader = ogg::PacketReader::new(File::open(path)?);
    let mut decoder = Decoder::new()?;
    let (mut samples, mut part) = (Vec::new(), Vec::new());
    while let Some(packet) = reader.read_packet()? {
        if packet.data.starts_with(b"OpusHead") || packet.data.starts_with(b"OpusTags") {
            continue;
        }
        part.clear();
        decoder.decode(&packet.data, &mut part)?;
        samples.extend(part.iter().map(|s| (s * 32767.0) as i16));
        if samples.len() > LONGEST {
            break;
        }
    }
    if samples.is_empty() {
        bail!(t!("il messaggio vocale è vuoto", "the voice message is empty"));
    }
    samples.drain(..(PRESKIP as usize).min(samples.len()));
    Ok(samples)
}

/// Un file WAV mono a 16 bit.
pub fn wav(samples: &[i16], rate: u32) -> Vec<u8> {
    let size = (samples.len() * 2) as u32;
    let mut data = Vec::with_capacity(samples.len() * 2 + 44);
    data.extend(b"RIFF");
    data.extend((size + 36).to_le_bytes());
    data.extend(b"WAVEfmt ");
    data.extend(16u32.to_le_bytes());
    data.extend([1, 0, 1, 0]);
    data.extend(rate.to_le_bytes());
    data.extend((rate * 2).to_le_bytes());
    data.extend([2, 0, 16, 0]);
    data.extend(b"data");
    data.extend(size.to_le_bytes());
    data.extend(samples.iter().flat_map(|s| s.to_le_bytes()));
    data
}

/// Salva un vocale come .m4a, che si apre ovunque: i vocali di WhatsApp sono .ogg e il Mac non sempre li legge.
pub fn voice_to_m4a(source: &Path, target: &Path) -> Result<()> {
    let samples = read(source)?;
    let wav_path = target.with_extension("piuma.wav");
    let data = wav(&samples, RATE);
    let wav = wav_path;
    std::fs::write(&wav, data)?;
    let done = crate::video::to_m4a(&wav, target);
    let _ = std::fs::remove_file(&wav);
    done.context(t!("vocale non convertito", "voice message not converted"))?;
    Ok(())
}

/// Apre l'ingresso audio nel formato che offre: sul Mac è a virgola mobile, altrove può essere a numeri interi. I campioni arrivano già in mono.
pub fn listen(device: &cpal::Device, mut take: impl FnMut(&[f32]) + Send + 'static) -> Result<(cpal::Stream, u32)> {
    fn open<T: cpal::SizedSample + Send + 'static>(device: &cpal::Device, config: cpal::StreamConfig, channels: usize, mut take: impl FnMut(&[f32]) + Send + 'static) -> Result<cpal::Stream>
    where
        f32: cpal::FromSample<T>,
    {
        let mut mono = Vec::new();
        let ready = move |data: &[T], _: &cpal::InputCallbackInfo| {
            mono.clear();
            mono.extend(data.chunks(channels).map(|frame| frame.iter().map(|s| <f32 as cpal::FromSample<T>>::from_sample_(*s)).sum::<f32>() / channels as f32));
            take(&mono);
        };
        Ok(device.build_input_stream(config, ready, |e| eprintln!("microfono: {e}"), None)?)
    }
    let config = device.default_input_config().context(t!("Microfono non disponibile", "Microphone not available"))?;
    let (rate, channels, format) = (config.sample_rate(), (config.channels() as usize).max(1), config.sample_format());
    let take = move |samples: &[f32]| take(samples);
    let stream = match format {
        cpal::SampleFormat::F32 => open::<f32>(device, config.config(), channels, take)?,
        cpal::SampleFormat::I16 => open::<i16>(device, config.config(), channels, take)?,
        cpal::SampleFormat::I32 => open::<i32>(device, config.config(), channels, take)?,
        _ => bail!(t!("Il microfono usa un formato che Piuma non conosce", "The microphone uses a format Piuma doesn't know")),
    };
    Ok((stream, rate))
}

/// Apre l'uscita audio predefinita. `fill` riempie un campione per ogni istante, uguale su tutti i canali.
pub fn speak(device: &cpal::Device, fill: impl FnMut(&mut [f32]) + Send + 'static, broken: impl FnMut(cpal::Error) + Send + 'static) -> Result<cpal::Stream> {
    fn open<T: cpal::SizedSample + cpal::FromSample<f32> + Send + 'static>(
        device: &cpal::Device,
        config: cpal::StreamConfig,
        channels: usize,
        mut fill: impl FnMut(&mut [f32]) + Send + 'static,
        broken: impl FnMut(cpal::Error) + Send + 'static,
    ) -> Result<cpal::Stream> {
        let mut mono = Vec::new();
        let ready = move |out: &mut [T], _: &cpal::OutputCallbackInfo| {
            mono.resize(out.len() / channels, 0.0);
            fill(&mut mono);
            for (frame, sample) in out.chunks_mut(channels).zip(&mono) {
                frame.fill(T::from_sample_(*sample));
            }
        };
        Ok(device.build_output_stream(config, ready, broken, None)?)
    }
    let config = device.default_output_config()?;
    let channels = (config.channels() as usize).max(1);
    Ok(match config.sample_format() {
        cpal::SampleFormat::F32 => open::<f32>(device, config.config(), channels, fill, broken)?,
        cpal::SampleFormat::I16 => open::<i16>(device, config.config(), channels, fill, broken)?,
        cpal::SampleFormat::I32 => open::<i32>(device, config.config(), channels, fill, broken)?,
        _ => bail!(t!("L'uscita audio usa un formato che Piuma non conosce", "The audio output uses a format Piuma doesn't know")),
    })
}

/// Due note, per una chiamata in arrivo. Sul Mac si usa un suono di sistema.
#[cfg(not(target_os = "macos"))]
pub fn chime() -> Result<()> {
    let device = crate::devices::speaker()?;
    let rate = device.default_output_config()?.sample_rate() as f32;
    let mut at = 0.0f32;
    let fill = move |out: &mut [f32]| {
        for sample in out {
            let (tone, since) = if at < 0.35 { (660.0, at) } else { (880.0, at - 0.35) };
            *sample = (std::f32::consts::TAU * tone * at).sin() * 0.18 * (-4.0 * since).exp();
            at += 1.0 / rate;
        }
    };
    let stream = speak(&device, fill, |e| eprintln!("audio: {e}"))?;
    stream.play()?;
    std::thread::sleep(std::time::Duration::from_millis(1100));
    Ok(())
}

/// 64 livelli da 0 a 100, come li mostra WhatsApp.
pub fn waveform(samples: &[i16]) -> Vec<u8> {
    let size = samples.len().div_ceil(64).max(1);
    let mut levels: Vec<f32> =
        samples.chunks(size).map(|c| (c.iter().map(|s| (*s as f32 / 32768.0).powi(2)).sum::<f32>() / c.len() as f32).sqrt()).collect();
    levels.resize(64, 0.0);
    let peak = levels.iter().copied().fold(0.01, f32::max);
    levels.iter().map(|level| (level / peak * 100.0) as u8).collect()
}

/// Un audio qualsiasi, per esempio una voce generata, scritto come vocale.
pub fn to_voice(source: &Path, target: PathBuf) -> Result<Recorded> {
    let samples = read(source)?;
    if samples.len() < RATE as usize / 2 {
        bail!(t!("Il vocale è troppo corto", "The voice message is too short"));
    }
    write_voice(&target, &samples.iter().map(|s| f32::from(*s) / 32768.0).collect::<Vec<_>>())?;
    Ok(Recorded { path: target, seconds: (samples.len() as u32 / RATE).max(1), waveform: waveform(&samples) })
}

/// L'inizio di un audio qualsiasi, al più `most` secondi, per un adesivo. Restituisce la durata.
pub fn to_clip(source: &Path, target: &Path, most: f32) -> Result<u32> {
    const FADE: usize = RATE as usize / 20;
    let mut samples: Vec<f32> = read(source)?.iter().map(|s| f32::from(*s) / 32768.0).collect();
    let most = (most * RATE as f32) as usize;
    if samples.len() > most {
        // Tagliato, si spegne: di colpo farebbe un colpetto.
        samples.truncate(most);
        samples[most - FADE..].iter_mut().rev().enumerate().for_each(|(i, s)| *s *= i as f32 / FADE as f32);
    }
    write(target, &samples, opus::OPUS_APPLICATION_AUDIO)?;
    Ok((samples.len() as u32).div_ceil(RATE).max(1))
}

/// Un audio qualsiasi a 16 kHz, come lo vogliono le chiamate.
pub fn read_for_call(source: &Path) -> Result<Vec<i16>> {
    let samples: Vec<f32> = read(source)?.iter().map(|s| f32::from(*s) / 32768.0).collect();
    Ok(resample(&samples, RATE, 16_000).iter().map(|s| (s * 32767.0) as i16).collect())
}

pub struct Recorded {
    pub path: PathBuf,
    pub seconds: u32,
    pub waveform: Vec<u8>,
}

/// Registrazione in corso. Se viene abbandonata non resta nulla.
pub struct Recorder {
    _stream: cpal::Stream,
    samples: Arc<Mutex<Vec<f32>>>,
    rate: u32,
}

impl Recorder {
    pub fn start() -> Result<Self> {
        let device = crate::devices::microphone()?;
        let samples = Arc::new(Mutex::new(Vec::new()));
        let sink = samples.clone();
        let (stream, rate) = listen(&device, move |heard| {
            let mut sink = sink.lock().unwrap_or_else(|p| p.into_inner());
            // Un'ora basta per un vocale.
            if sink.len() < LONGEST {
                sink.extend(heard);
            }
        })?;
        stream.play()?;
        Ok(Self { _stream: stream, samples, rate })
    }

    pub fn seconds(&self) -> u32 {
        self.samples.lock().unwrap_or_else(|p| p.into_inner()).len() as u32 / self.rate
    }

    pub fn finish(self, path: PathBuf) -> Result<Recorded> {
        let samples = std::mem::take(&mut *self.samples.lock().unwrap_or_else(|p| p.into_inner()));
        if samples.len() < self.rate as usize / 2 {
            bail!(t!("Il vocale è troppo corto", "The voice message is too short"));
        }
        if samples.iter().all(|s| s.abs() < 1e-6) {
            bail!(t!("Il microfono non dà segnale. Controlla nelle impostazioni di Piuma che sia quello giusto", "The microphone gives no signal. Check in Piuma's settings that it's the right one"));
        }
        let samples = resample(&samples, self.rate, RATE);
        write_voice(&path, &samples)?;
        Ok(Recorded { path, seconds: (samples.len() as u32 / RATE).max(1), waveform: waveform(&samples.iter().map(|s| (s * 32767.0) as i16).collect::<Vec<_>>()) })
    }
}

/// Un solo audio alla volta.
pub struct Player {
    pub id: String,
    /// Account e chat da cui arriva, per tornarci.
    pub from: (String, String),
    pub title: String,
    deck: Arc<Deck>,
}

/// Comandi e posizione, condivisi con il thread che suona.
#[derive(Default)]
struct Deck {
    /// Da 0 a 1, come i bit di un f32; anche `seek`, dove `NOWHERE` vuol dire nessun salto.
    progress: AtomicU32,
    seek: AtomicU32,
    speed: AtomicU32,
    seconds: AtomicU32,
    paused: AtomicBool,
    stopped: AtomicBool,
    finished: AtomicBool,
}

const NOWHERE: u32 = u32::MAX;

impl Player {
    pub fn start(id: String, from: (String, String), title: String, path: PathBuf, at: f32, speed: f32, repaint: impl Fn() + Send + 'static) -> Self {
        Self::repeat(id, from, title, path, 1, at, speed, repaint)
    }

    /// Come `start`, ma il suono si ripete `times` volte di seguito.
    #[allow(clippy::too_many_arguments)]
    pub fn repeat(id: String, from: (String, String), title: String, path: PathBuf, times: usize, at: f32, speed: f32, repaint: impl Fn() + Send + 'static) -> Self {
        let deck = Arc::new(Deck { seek: AtomicU32::new(at.to_bits()), ..Default::default() });
        deck.progress.store(at.to_bits(), Ordering::Relaxed);
        deck.speed.store(speed.to_bits(), Ordering::Relaxed);
        let shared = deck.clone();
        // Lo stream audio deve restare sul thread che lo ha creato.
        std::thread::spawn(move || {
            if let Err(e) = play(&path, times, &shared, &repaint) {
                eprintln!("ascolto: {e:#}");
            }
            shared.finished.store(true, Ordering::Relaxed);
            repaint();
        });
        Self { id, from, title, deck }
    }

    /// Da 0 a 1.
    pub fn progress(&self) -> f32 {
        f32::from_bits(self.deck.progress.load(Ordering::Relaxed))
    }

    /// Durata; zero finché il file non è letto.
    pub fn seconds(&self) -> u32 {
        self.deck.seconds.load(Ordering::Relaxed)
    }

    pub fn paused(&self) -> bool {
        self.deck.paused.load(Ordering::Relaxed)
    }

    pub fn toggle(&self) {
        self.deck.paused.fetch_xor(true, Ordering::Relaxed);
    }

    pub fn seek(&self, at: f32) {
        self.deck.seek.store(at.to_bits(), Ordering::Relaxed);
        self.deck.progress.store(at.to_bits(), Ordering::Relaxed);
    }

    pub fn set_speed(&self, speed: f32) {
        self.deck.speed.store(speed.to_bits(), Ordering::Relaxed);
    }

    pub fn finished(&self) -> bool {
        self.deck.finished.load(Ordering::Relaxed)
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.deck.stopped.store(true, Ordering::Relaxed);
    }
}

/// Cambia la velocità senza cambiare il tono: accosta pezzi di 15 ms dove le onde combaciano.
struct Stretch {
    samples: Vec<i16>,
    /// Dove riprenderebbe il suono dopo l'ultimo pezzo.
    next: usize,
    /// Dove si dovrebbe essere, alla velocità scelta.
    target: f64,
}

impl Stretch {
    const HOP: usize = 720;
    const REACH: i64 = 480;

    fn at(&self, index: usize) -> f32 {
        self.samples.get(index).map_or(0.0, |s| *s as f32 / 32768.0)
    }

    fn seek(&mut self, progress: f32) {
        self.next = (self.samples.len() as f64 * progress.clamp(0.0, 1.0) as f64) as usize;
        self.target = self.next as f64;
    }

    fn done(&self) -> bool {
        self.next >= self.samples.len()
    }

    fn block(&mut self, speed: f32, out: &mut Vec<f32>) {
        let start = if speed == 1.0 { self.next } else { self.best(self.target as i64) };
        out.clear();
        out.extend((0..Self::HOP).map(|i| {
            let mix = i as f32 / Self::HOP as f32;
            self.at(self.next + i) * (1.0 - mix) + self.at(start + i) * mix
        }));
        self.next = start + Self::HOP;
        self.target = if speed == 1.0 { self.next as f64 } else { self.target + Self::HOP as f64 * speed as f64 };
    }

    fn best(&self, target: i64) -> usize {
        let score = |start: usize| {
            let (mut cross, mut power) = (0.0, 1e-6);
            for i in (0..Self::HOP).step_by(4) {
                let b = self.at(start + i);
                cross += self.at(self.next + i) * b;
                power += b * b;
            }
            cross / power.sqrt()
        };
        let starts = (-Self::REACH..=Self::REACH).step_by(6).map(|d| (target + d).max(0) as usize);
        starts.max_by(|a, b| score(*a).total_cmp(&score(*b))).unwrap_or(target.max(0) as usize)
    }
}

fn play(path: &Path, times: usize, deck: &Arc<Deck>, repaint: &impl Fn()) -> Result<()> {
    let samples = read(path)?;
    let samples = if times > 1 { samples.repeat(times) } else { samples };
    deck.seconds.store((samples.len() as u32).div_ceil(RATE), Ordering::Relaxed);
    let device = crate::devices::speaker()?;
    let rate = device.default_output_config()?.sample_rate();
    let total = samples.len() as f32;
    let mut tape = Stretch { samples, next: 0, target: 0.0 };
    let (mut block, mut at) = (Vec::with_capacity(Stretch::HOP), 0.0f64);
    let mut last = 0.0;
    let step = RATE as f64 / rate as f64;
    let shared = deck.clone();
    let broken = deck.clone();
    let stream = speak(
        &device,
        move |out: &mut [f32]| {
            let jump = shared.seek.swap(NOWHERE, Ordering::Relaxed);
            if jump != NOWHERE {
                tape.seek(f32::from_bits(jump));
                (block.clear(), at = 0.0);
            }
            if shared.paused.load(Ordering::Relaxed) {
                out.fill(0.0);
                return;
            }
            let speed = f32::from_bits(shared.speed.load(Ordering::Relaxed));
            for sample in out.iter_mut() {
                // Tra un campione e il successivo si interpola: serve alle uscite che non vanno a 48 kHz.
                while at as usize >= block.len() {
                    if tape.done() {
                        break;
                    }
                    at -= block.len() as f64;
                    last = block.last().copied().unwrap_or(0.0);
                    tape.block(speed, &mut block);
                }
                let index = at as usize;
                let before = if index == 0 { last } else { block.get(index - 1).copied().unwrap_or(0.0) };
                let here = block.get(index).copied().unwrap_or(0.0);
                *sample = before + (here - before) * at.fract() as f32;
                at += step;
            }
            if shared.seek.load(Ordering::Relaxed) == NOWHERE {
                let ended = tape.done() && at as usize >= block.len();
                let progress = if ended { 1.0 } else { (tape.next as f32 / total).min(0.999) };
                shared.progress.store(progress.to_bits(), Ordering::Relaxed);
            }
        },
        move |e| {
            eprintln!("audio: {e}");
            broken.stopped.store(true, Ordering::Relaxed);
        },
    )?;
    stream.play()?;
    let mut silent = false;
    while !deck.stopped.load(Ordering::Relaxed) {
        if f32::from_bits(deck.progress.load(Ordering::Relaxed)) >= 1.0 && deck.seek.load(Ordering::Relaxed) == NOWHERE {
            break;
        }
        // In pausa si ferma anche l'uscita audio, così il Mac può riposare.
        let paused = deck.paused.load(Ordering::Relaxed);
        if paused != silent {
            silent = paused;
            if paused { stream.pause()? } else { stream.play()? }
        }
        if !paused {
            repaint();
        }
        std::thread::sleep(std::time::Duration::from_millis(80));
    }
    Ok(())
}

/// Le forme d'onda dei vocali già visti: 64 livelli l'uno, calcolati da un solo thread.
pub struct Waves {
    known: std::collections::HashMap<String, Option<(Vec<u8>, u32)>>,
    asked: mpsc::Sender<String>,
    ready: mpsc::Receiver<(String, (Vec<u8>, u32))>,
}

impl Waves {
    pub fn new(repaint: impl Fn() + Send + 'static) -> Self {
        let (asked, requests) = mpsc::channel::<String>();
        let (sender, ready) = mpsc::channel();
        std::thread::spawn(move || {
            while let Ok(path) = requests.recv() {
                let wave = read(Path::new(&path)).map(|s| (waveform(&s), (s.len() as u32).div_ceil(RATE))).unwrap_or_default();
                if sender.send((path, wave)).is_err() {
                    return;
                }
                repaint();
            }
        });
        Self { known: Default::default(), asked, ready }
    }

    /// Livelli e durata; `None` finché non sono pronti.
    pub fn get(&mut self, path: &str) -> Option<&(Vec<u8>, u32)> {
        while let Ok((path, wave)) = self.ready.try_recv() {
            self.known.insert(path, Some(wave));
        }
        if !self.known.contains_key(path) {
            self.known.insert(path.into(), None);
            let _ = self.asked.send(path.into());
        }
        self.known.get(path)?.as_ref()
    }
}

/// Voce finta per la dimostrazione: parole e pause.
pub fn demo_voice(path: &Path) -> Result<()> {
    let samples: Vec<f32> = (0..RATE * 14)
        .map(|i| {
            let t = i as f32 / RATE as f32;
            let word = (t * 2.3).sin().max(0.0) * (0.35 + 0.65 * (t * 0.9).sin().abs()) * (0.6 + 0.4 * (t * 11.0).sin());
            (t * 170.0 * std::f32::consts::TAU).sin() * word * 0.5
        })
        .collect();
    write_voice(path, &samples)
}

/// Tre note, per l'adesivo della dimostrazione.
pub fn demo_beeps(path: &Path) -> Result<()> {
    let samples: Vec<f32> = (0..RATE * 2)
        .map(|i| {
            let t = i as f32 / RATE as f32;
            let (note, since) = ([523.0, 659.0, 784.0][(t / 0.3).min(2.0) as usize], t - (t / 0.3).min(2.0).floor() * 0.3);
            (t * note * std::f32::consts::TAU).sin() * 0.3 * (-5.0 * since).exp()
        })
        .collect();
    write(path, &samples, opus::OPUS_APPLICATION_AUDIO)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn un_vocale_si_scrive_e_si_rilegge() {
        let tone: Vec<f32> =
            (0..44_100 * 2).map(|i| (i as f32 * 440.0 * std::f32::consts::TAU / 44_100.0).sin() * 0.5).collect();
        let samples = resample(&tone, 44_100, RATE);
        let path = std::env::temp_dir().join(format!("piuma-voce-{}.ogg", std::process::id()));
        write_voice(&path, &samples).unwrap();
        let again = read_voice(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert!((again.len() as i64 - samples.len() as i64).abs() < 2 * FRAME as i64);
        let energy = again.iter().map(|s| (*s as f32 / 32768.0).powi(2)).sum::<f32>() / again.len() as f32;
        assert!((0.09..0.16).contains(&energy), "{energy}");
    }

    #[test]
    fn la_forma_d_onda_ha_64_livelli() {
        let levels = waveform(&[0, 16_000, 32_000, 16_000].repeat(100));
        assert_eq!(levels.len(), 64);
        assert!(levels.iter().all(|l| *l <= 100) && levels.contains(&100));
    }

    fn tono(seconds: usize) -> Vec<i16> {
        (0..RATE as usize * seconds).map(|i| ((i as f32 * 220.0 * std::f32::consts::TAU / RATE as f32).sin() * 16_000.0) as i16).collect()
    }

    #[test]
    fn piu_veloce_ma_con_lo_stesso_tono() {
        for speed in [1.0, 1.5, 2.0] {
            let mut tape = Stretch { samples: tono(4), next: 0, target: 0.0 };
            let (mut out, mut block) = (Vec::<f32>::new(), Vec::new());
            while !tape.done() {
                tape.block(speed, &mut block);
                out.extend(&block);
            }
            let seconds = out.len() as f32 / RATE as f32;
            assert!((seconds - 4.0 / speed).abs() < 0.1, "durata {seconds} a {speed}x");
            let inside = &out[2000..out.len() - 4000];
            let crossings = inside.windows(2).filter(|w| w[0] <= 0.0 && w[1] > 0.0).count() as f32;
            let tone = crossings * RATE as f32 / inside.len() as f32;
            assert!((tone - 220.0).abs() < 6.0, "tono {tone} a {speed}x");
        }
    }

    #[test]
    fn un_vocale_si_salva_in_m4a_e_si_rilegge() {
        let base = std::env::temp_dir().join(format!("piuma-salva-{}", std::process::id()));
        let (ogg, m4a) = (base.with_extension("ogg"), base.with_extension("m4a"));
        let tone: Vec<f32> = tono(2).iter().map(|s| *s as f32 / 32768.0).collect();
        write_voice(&ogg, &tone).unwrap();
        voice_to_m4a(&ogg, &m4a).unwrap();
        let again = read(&m4a).unwrap();
        assert!((again.len() as f32 / RATE as f32 - 2.0).abs() < 0.2, "{}", again.len());
        assert!(again.iter().any(|s| *s > 8_000));
        let _ = (std::fs::remove_file(ogg), std::fs::remove_file(m4a));
    }
}
