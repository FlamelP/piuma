//! I filmati MP4 su Windows e Linux: si leggono un pezzo alla volta, senza programmi da installare.
//! Il file arriva da altri: misure e posizioni si controllano prima di usarle.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, VecDeque};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;

use anyhow::{Context, Result, bail};
use image::RgbImage;
use openh264::OpenH264API;
use openh264::decoder::{Decoder, DecoderConfig, Flush};
use re_mp4::{Mp4, Sample, StsdBoxContent, Track, TrackKind};
use symphonia_codec_aac::AacDecoder;
use symphonia_core::codecs::audio::well_known::CODEC_ID_AAC;
use symphonia_core::codecs::audio::{AudioCodecParameters, AudioDecoder, AudioDecoderOptions};
use symphonia_core::packet::Packet;
use symphonia_core::units::{Duration, Timestamp};

/// Nessun fotogramma compresso arriva a tanto.
const LARGEST: u64 = 16 << 20;

/// Le parti del file di una traccia.
struct Parts {
    file: File,
    size: u64,
    samples: Vec<Sample>,
    next: usize,
}

impl Parts {
    fn take(&mut self) -> Result<Option<(Sample, Vec<u8>)>> {
        let Some(sample) = self.samples.get(self.next).copied() else { return Ok(None) };
        self.next += 1;
        if sample.size > LARGEST || sample.offset.checked_add(sample.size).is_none_or(|end| end > self.size) {
            bail!(t!("video incompleto", "incomplete video"));
        }
        let mut data = vec![0; sample.size as usize];
        self.file.seek(SeekFrom::Start(sample.offset))?;
        self.file.read_exact(&mut data)?;
        Ok(Some((sample, data)))
    }
}

fn open(path: &Path) -> Result<(Mp4, File, u64)> {
    if !path.is_absolute() {
        bail!(t!("file mancante", "file missing"));
    }
    let mut file = File::open(path)?;
    let size = file.metadata()?.len();
    let index = Index { data: std::io::Cursor::new(index(&mut file, size)?), jumps: 0 };
    let long = index.data.get_ref().len() as u64;
    let movie = catch_unwind(AssertUnwindSafe(|| Mp4::read(index, long)));
    let movie = movie.ok().context(t!("video non leggibile", "couldn't read the video"))??;
    Ok((movie, file, size))
}

/// Solo l'indice del filmato, senza immagini e suoni. I filmati a frammenti restano al lettore del sistema.
fn index(file: &mut File, size: u64) -> Result<Vec<u8>> {
    let broken = || t!("video non leggibile", "couldn't read the video");
    let (mut at, mut out) = (0u64, Vec::new());
    for _ in 0..1000 {
        if at.saturating_add(16) > size {
            break;
        }
        let mut head = [0; 16];
        file.seek(SeekFrom::Start(at))?;
        file.read_exact(&mut head)?;
        let long = match u32::from_be_bytes(head[..4].try_into()?) {
            0 => size - at,
            1 => u64::from_be_bytes(head[8..].try_into()?),
            long => long.into(),
        };
        if long < 8 || long > size - at {
            break;
        }
        match &head[4..8] {
            b"moof" => bail!(broken()),
            b"ftyp" | b"moov" if long <= LARGEST * 4 => {
                file.seek(SeekFrom::Start(at))?;
                file.take(long).read_to_end(&mut out)?;
            }
            _ => {}
        }
        at += long;
    }
    // Un numero falso di fotogrammi riempirebbe la memoria.
    for (n, name) in out.windows(4).enumerate() {
        if name == b"stsz" && out.get(n + 12..n + 16).is_none_or(|c| u32::from_be_bytes([c[0], c[1], c[2], c[3]]) > 2_000_000) {
            bail!(broken());
        }
    }
    Ok(out)
}

/// Una misura falsa può far tornare indietro la lettura all'infinito: dopo troppi salti si smette.
struct Index {
    data: std::io::Cursor<Vec<u8>>,
    jumps: u32,
}

impl Read for Index {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        self.data.read(out)
    }
}

impl Seek for Index {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        self.jumps += 1;
        if self.jumps > 100_000 {
            return Err(std::io::Error::other("troppi salti"));
        }
        self.data.seek(to)
    }
}

fn track(movie: &Mp4, kind: TrackKind) -> Option<&Track> {
    movie.tracks().values().find(|t| t.kind == Some(kind) && !t.samples.is_empty() && t.timescale > 0)
}

fn seconds(ticks: i64, scale: u64) -> f64 {
    ticks as f64 / scale as f64
}

/// Le immagini di un filmato, nell'ordine in cui si guardano.
pub struct Pictures {
    parts: Parts,
    decoder: Decoder,
    /// Dimensioni e impostazioni, da ripetere a ogni inizio.
    sets: Vec<u8>,
    prefix: usize,
    scale: u64,
    first: i64,
    /// I tempi dei fotogrammi consegnati e non ancora usciti: escono in ordine di tempo, non di arrivo.
    waiting: BinaryHeap<Reverse<i64>>,
    ready: VecDeque<(f64, Option<RgbImage>)>,
    broken: u32,
    side: u32,
    pub turned: u8,
    pub length: f64,
}

fn decoder() -> Result<Decoder> {
    Ok(Decoder::with_api_config(OpenH264API::from_source(), DecoderConfig::new().flush_after_decode(Flush::NoFlush))?)
}

impl Pictures {
    pub fn open(path: &Path, side: u32) -> Result<Self> {
        let (movie, file, size) = open(path)?;
        let track = track(&movie, TrackKind::Video).context(t!("il file non contiene video", "the file has no video"))?;
        let trak = track.trak(&movie);
        let StsdBoxContent::Avc1(format) = &trak.mdia.minf.stbl.stsd.contents else {
            bail!(t!("Piuma non conosce il formato di questo video", "Piuma doesn't know this video's format"));
        };
        let mut sets = Vec::new();
        for set in format.avcc.sequence_parameter_sets.iter().chain(&format.avcc.picture_parameter_sets) {
            sets.extend([0, 0, 0, 1]);
            sets.extend(&set.bytes);
        }
        // Come era girato il telefono, con gli stessi numeri delle chiamate.
        let turned = match (trak.tkhd.matrix.a.signum(), trak.tkhd.matrix.b.signum()) {
            (0, 1) => 3,
            (0, -1) => 1,
            (-1, _) => 2,
            _ => 0,
        };
        let samples = track.samples.clone();
        let first = samples.iter().map(|s| s.composition_timestamp).min().unwrap_or(0);
        let last = samples.iter().map(|s| s.composition_timestamp.saturating_add(s.duration as i64)).max().unwrap_or(0);
        Ok(Self {
            decoder: decoder()?,
            sets,
            prefix: usize::from(format.avcc.length_size_minus_one & 3) + 1,
            scale: track.timescale,
            first,
            waiting: BinaryHeap::new(),
            ready: VecDeque::new(),
            broken: 0,
            side,
            turned,
            length: seconds(last.saturating_sub(first), track.timescale).max(0.0),
            parts: Parts { file, size, samples, next: 0 },
        })
    }

    /// Il prossimo fotogramma e il suo momento. L'immagine c'è solo se `wanted`: convertirla costa.
    pub fn next(&mut self, wanted: impl Fn(f64) -> bool) -> Result<Option<(f64, Option<RgbImage>)>> {
        let (first, scale, side) = (self.first, self.scale, self.side);
        let at = |ticks: i64| seconds(ticks.saturating_sub(first), scale);
        loop {
            if let Some(ready) = self.ready.pop_front() {
                return Ok(Some(ready));
            }
            let Some((sample, data)) = self.parts.take()? else {
                if self.waiting.is_empty() {
                    return Ok(None);
                }
                for frame in self.decoder.flush_remaining()? {
                    if let Some(Reverse(ticks)) = self.waiting.pop() {
                        let time = at(ticks);
                        self.ready.push_back((time, wanted(time).then(|| crate::h264::picture(&frame, side)).flatten()));
                    }
                }
                self.waiting.clear();
                continue;
            };
            let unit = self.unit(&data, sample.is_sync);
            self.waiting.push(Reverse(sample.composition_timestamp));
            match self.decoder.decode(&unit) {
                Ok(Some(frame)) => {
                    self.broken = 0;
                    let Some(Reverse(ticks)) = self.waiting.pop() else { continue };
                    let time = at(ticks);
                    return Ok(Some((time, wanted(time).then(|| crate::h264::picture(&frame, side)).flatten())));
                }
                Ok(None) => {}
                Err(e) => {
                    self.waiting.retain(|t| t.0 != sample.composition_timestamp);
                    self.broken += 1;
                    if self.broken > 60 {
                        return Err(e.into());
                    }
                }
            }
        }
    }

    /// Nei file ogni parte è preceduta dalla lunghezza; chi decodifica vuole un segno d'inizio.
    fn unit(&self, data: &[u8], start: bool) -> Vec<u8> {
        let mut out = if start { self.sets.clone() } else { Vec::new() };
        out.reserve(data.len() + 16);
        let mut rest = data;
        while rest.len() > self.prefix {
            let (long, after) = rest.split_at(self.prefix);
            let long = long.iter().fold(0usize, |n, b| n << 8 | usize::from(*b)).min(after.len());
            out.extend([0, 0, 0, 1]);
            out.extend(&after[..long]);
            rest = &after[long..];
        }
        out
    }

    /// Riparte dall'ultimo fotogramma completo prima di `time`.
    pub fn seek(&mut self, time: f64) -> Result<()> {
        let ticks = self.first.saturating_add((time.max(0.0) * self.scale as f64) as i64);
        self.parts.next = self.parts.samples.iter().rposition(|s| s.is_sync && s.composition_timestamp <= ticks).unwrap_or(0);
        self.decoder = decoder()?;
        self.waiting.clear();
        self.ready.clear();
        self.broken = 0;
        Ok(())
    }
}

/// Il suono di un filmato o di un file M4A, su un canale solo.
pub struct Sound {
    parts: Parts,
    decoder: AacDecoder,
    scale: u64,
    pub rate: u32,
    pub length: f64,
}

impl Sound {
    pub fn open(path: &Path) -> Result<Self> {
        let (movie, file, size) = open(path)?;
        let track = track(&movie, TrackKind::Audio).context(t!("il file non contiene audio", "the file has no audio"))?;
        let StsdBoxContent::Mp4a(format) = &track.trak(&movie).mdia.minf.stbl.stsd.contents else {
            bail!(t!("audio non leggibile", "couldn't read the audio"));
        };
        let about = &format.esds.as_ref().context(t!("audio non leggibile", "couldn't read the audio"))?.es_desc.dec_config.dec_specific;
        // Delle varianti ad alta efficienza si legge la parte di base: gli acuti in meno si notano poco.
        let (profile, pitch, channels) = (2u16, u16::from(about.freq_index), u16::from(about.chan_conf));
        if ![2, 5, 29].contains(&about.profile) {
            bail!(t!("audio non leggibile", "couldn't read the audio"));
        }
        let mut params = AudioCodecParameters::new();
        params.codec = CODEC_ID_AAC;
        params.extra_data = Some((profile << 11 | (pitch & 15) << 7 | (channels & 15) << 3).to_be_bytes().into());
        let decoder = AacDecoder::try_new(&params, &AudioDecoderOptions::default())?;
        let rate = decoder.codec_params().sample_rate.filter(|r| *r > 0).context(t!("audio non leggibile", "couldn't read the audio"))?;
        let samples = track.samples.clone();
        let length = samples.last().map_or(0.0, |s| seconds(s.decode_timestamp.saturating_add(s.duration as i64), track.timescale));
        Ok(Self { decoder, scale: track.timescale, rate, length, parts: Parts { file, size, samples, next: 0 } })
    }

    /// Aggiunge un pezzo a `out`; falso alla fine.
    pub fn next(&mut self, out: &mut Vec<f32>) -> Result<bool> {
        let Some((sample, data)) = self.parts.take()? else { return Ok(false) };
        let packet = Packet::new(0, Timestamp::new(sample.decode_timestamp), Duration::new(sample.duration), data);
        // Un pezzo rovinato diventa un attimo di silenzio, così il resto non va fuori tempo.
        match self.decoder.decode(&packet) {
            Ok(heard) => {
                let channels = heard.spec().channels().count().max(1);
                let mut mixed = vec![0.0f32; heard.samples_interleaved()];
                heard.copy_to_slice_interleaved(&mut mixed);
                out.extend(mixed.chunks_exact(channels).map(|c| c.iter().sum::<f32>() / channels as f32));
            }
            Err(_) => out.extend([0.0; 1024]),
        }
        Ok(true)
    }

    pub fn seek(&mut self, time: f64) {
        let ticks = (time.max(0.0) * self.scale as f64) as i64;
        self.parts.next = self.parts.samples.partition_point(|s| s.decode_timestamp < ticks);
        self.decoder.reset();
    }
}

/// Cambia la frequenza del suono senza perdere il filo tra un pezzo e l'altro.
pub struct Pace {
    step: f64,
    at: f64,
    last: f32,
}

impl Pace {
    pub fn new(from: u32, to: u32) -> Self {
        Self { step: f64::from(from) / f64::from(to.max(1)), at: 0.0, last: 0.0 }
    }

    pub fn push(&mut self, samples: &[f32], out: &mut impl Extend<f32>) {
        for sample in samples {
            while self.at < 1.0 {
                out.extend([self.last + (sample - self.last) * self.at as f32]);
                self.at += self.step;
            }
            self.at -= 1.0;
            self.last = *sample;
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// Un filmato vero, con fotogrammi fuori ordine e un suono: rosso il primo secondo, poi verde, poi blu.
    /// Niente se sul computer manca ffmpeg.
    pub fn sample(name: &str, options: &[&str]) -> Option<std::path::PathBuf> {
        let path = std::env::temp_dir().join(format!("piuma-prova-{}-{name}.mp4", std::process::id()));
        let mut command = std::process::Command::new(crate::system::find("ffmpeg")?);
        command.args(["-y", "-loglevel", "error"]);
        for color in ["red", "lime", "blue"] {
            command.args(["-f", "lavfi", "-i", &format!("color={color}:s=320x240:r=30:d=1")]);
        }
        command.args(["-f", "lavfi", "-i", "sine=440:r=44100:d=3", "-filter_complex", "[0][1][2]concat=n=3[v]", "-map", "[v]", "-map", "3"]);
        command.args(["-c:v", "libx264", "-pix_fmt", "yuv420p", "-bf", "3", "-g", "25", "-c:a", "aac", "-ac", "2"]).args(options).arg(&path);
        command.status().ok()?.success().then_some(path)
    }

    fn color(image: &RgbImage) -> char {
        let p = image.get_pixel(image.width() / 2, image.height() / 2);
        match p.0 {
            [r, g, b] if r > 200 && g < 60 && b < 60 => 'r',
            [r, g, b] if g > 200 && r < 60 && b < 60 => 'g',
            [r, g, b] if b > 200 && r < 60 && g < 60 => 'b',
            _ => '?',
        }
    }

    #[test]
    fn i_fotogrammi_escono_in_ordine() {
        let Some(path) = sample("ordine", &[]) else { return };
        let mut film = Pictures::open(&path, 160).unwrap();
        assert!((film.length - 3.0).abs() < 0.05, "{}", film.length);
        let mut all = Vec::new();
        while let Some((at, image)) = film.next(|_| true).unwrap() {
            let image = image.unwrap();
            assert_eq!(image.dimensions(), (160, 120));
            all.push((at, color(&image)));
        }
        assert_eq!(all.len(), 90);
        for (n, (at, color)) in all.iter().enumerate() {
            assert!((at - n as f64 / 30.0).abs() < 0.002, "{n}: {at}");
            assert_eq!(*color, ['r', 'g', 'b'][n / 30], "{n}");
        }
        for (time, expected) in [(2.5, 'b'), (0.2, 'r'), (1.5, 'g')] {
            film.seek(time).unwrap();
            let found = std::iter::from_fn(|| film.next(|at| at >= time - 0.001).unwrap()).find_map(|(at, i)| i.map(|i| (at, color(&i)))).unwrap();
            assert!(found.1 == expected && (found.0 - time).abs() < 0.04, "{time}: {found:?}");
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn il_suono_ha_la_nota_giusta() {
        let Some(path) = sample("suono", &[]) else { return };
        let mut sound = Sound::open(&path).unwrap();
        assert_eq!(sound.rate, 44_100);
        let (mut heard, mut out) = (Vec::new(), Vec::new());
        while sound.next(&mut heard).unwrap() {}
        Pace::new(44_100, 48_000).push(&heard, &mut out);
        assert!((out.len() as f64 / 48_000.0 - 3.0).abs() < 0.1, "{}", out.len());
        let second = &out[48_000..96_000];
        let rises = second.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count();
        assert!((438..=442).contains(&rises), "{rises}");
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn un_file_rovinato_non_ferma_piuma() {
        let Some(path) = sample("rovinato", &["-movflags", "+faststart"]) else { return };
        let good = std::fs::read(&path).unwrap();
        let mut seed = 5u32;
        for turn in 0..60 {
            let mut bad = good.clone();
            if turn % 3 == 0 {
                bad.truncate(good.len() * turn / 60);
            }
            for _ in 0..40 {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                // Metà dei guasti nella parte iniziale, dove stanno misure e posizioni.
                let room = if seed & 1 == 0 { 4000 } else { bad.len() };
                if let Some(byte) = bad.get_mut((seed >> 8) as usize % room.max(1)) {
                    *byte = (seed >> 3) as u8;
                }
            }
            std::fs::write(&path, &bad).unwrap();
            if let Ok(mut film) = Pictures::open(&path, 160) {
                for _ in 0..200 {
                    if !matches!(film.next(|_| true), Ok(Some(_))) {
                        break;
                    }
                }
            }
            if let Ok(mut sound) = Sound::open(&path) {
                let mut heard = Vec::new();
                while heard.len() < 200_000 && sound.next(&mut heard).unwrap_or(false) {}
            }
        }
        std::fs::remove_file(path).unwrap();
    }
}
