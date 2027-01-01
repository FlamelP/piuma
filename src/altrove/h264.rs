//! I video H.264 su Windows e Linux: li legge e li comprime OpenH264, compreso nel programma.

use anyhow::{Context, Result, bail};
use eframe::egui::ColorImage;
use image::RgbImage;
use openh264::OpenH264API;
use openh264::decoder::DecodedYUV;
use openh264::encoder::{BitRate, EncoderConfig, FrameRate, IntraFramePeriod, Profile, RateControlMode, UsageType};
use openh264::formats::{RgbSliceU8, YUVBuffer, YUVSource};

/// Fotogrammi al secondo che si mandano in chiamata.
pub const RATE: u32 = 15;

/// Il fotogramma a colori, ridotto se il lato più lungo supera `side`.
pub fn picture(frame: &DecodedYUV, side: u32) -> Option<RgbImage> {
    let (w, h) = frame.dimensions();
    let mut data = vec![0; w * h * 3];
    frame.write_rgb8(&mut data);
    Some(shrink(RgbImage::from_raw(w as u32, h as u32, data)?, side))
}

pub fn shrink(image: RgbImage, side: u32) -> RgbImage {
    let long = image.width().max(image.height());
    if long <= side {
        return image;
    }
    let size = |n: u32| (n * side / long).max(1);
    image::imageops::thumbnail(&image, size(image.width()), size(image.height()))
}

pub fn shown(image: &RgbImage) -> ColorImage {
    ColorImage::from_rgb([image.width() as usize, image.height() as usize], image.as_raw())
}

/// I tipi delle parti di un fotogramma.
fn kinds(unit: &[u8]) -> impl Iterator<Item = u8> + '_ {
    unit.windows(4).filter(|w| w[..3] == [0, 0, 1]).map(|w| w[3] & 31)
}

/// Legge il video di una persona.
pub struct Decoder {
    inner: Option<openh264::decoder::Decoder>,
}

impl Decoder {
    pub fn new() -> Self {
        Self { inner: None }
    }

    /// Un errore vuol dire che serve un fotogramma completo per ripartire.
    pub fn decode(&mut self, unit: &[u8]) -> Result<Option<ColorImage>> {
        if self.inner.is_none() {
            if !kinds(unit).any(|k| k == 7) {
                bail!(t!("manca l'inizio del video", "the start of the video is missing"));
            }
            self.inner = Some(openh264::decoder::Decoder::new()?);
        }
        let inner = self.inner.as_mut().context("video")?;
        match inner.decode(unit) {
            Ok(frame) => Ok(frame.and_then(|f| picture(&f, 1280)).map(|i| shown(&i))),
            Err(e) => {
                // Un pezzo perso rovinerebbe anche i fotogrammi dopo: si riparte dal prossimo completo.
                self.inner = None;
                bail!(tf!("fotogramma non leggibile ({e})", "couldn't read the frame ({e})"));
            }
        }
    }
}

/// Comprime quello che vede la fotocamera, nel formato che i telefoni sanno leggere.
pub struct Encoder {
    inner: openh264::encoder::Encoder,
    size: (u32, u32),
}

impl Encoder {
    pub fn new(width: u32, height: u32) -> Result<Self> {
        Self::with(width, height, 700_000, UsageType::CameraVideoRealTime)
    }

    /// Per lo schermo: abbastanza perché il testo si legga, senza riempire la rete.
    pub fn for_screen(width: u32, height: u32) -> Result<Self> {
        Self::with(width, height, 1_800_000, UsageType::ScreenContentRealTime)
    }

    fn with(width: u32, height: u32, bits: u32, usage: UsageType) -> Result<Self> {
        let config = EncoderConfig::new()
            .bitrate(BitRate::from_bps(bits))
            .max_frame_rate(FrameRate::from_hz(RATE as f32))
            .usage_type(usage)
            .rate_control_mode(RateControlMode::Bitrate)
            .profile(Profile::Baseline)
            .intra_frame_period(IntraFramePeriod::from_num_frames(RATE * 4))
            .num_threads(1);
        Ok(Self { inner: openh264::encoder::Encoder::with_api_config(OpenH264API::from_source(), config)?, size: (width, height) })
    }

    pub fn fits(&self, image: &RgbImage) -> bool {
        self.size == image.dimensions()
    }

    /// Vuoto se il fotogramma si salta per non superare la velocità della rete.
    pub fn encode(&mut self, image: &RgbImage, key: bool) -> Result<Vec<u8>> {
        if key {
            self.inner.force_intra_frame();
        }
        let (w, h) = image.dimensions();
        let picture = YUVBuffer::from_rgb8_source(RgbSliceU8::new(image.as_raw(), (w as usize, h as usize)));
        Ok(self.inner.encode(&picture)?.to_vec())
    }
}

/// Come arriva l'immagine dalla fotocamera.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Layout {
    Yuyv,
    Nv12,
    Jpeg,
    Rgb,
    Bgr,
    Gray,
}

/// L'immagine della fotocamera a colori. Niente se i dati non bastano.
pub fn seen(layout: Layout, w: usize, h: usize, data: &[u8]) -> Option<RgbImage> {
    // Colori delle fotocamere: BT.601 a intervallo ridotto, in virgola fissa.
    let color = |y: u8, u: u8, v: u8| {
        let (y, u, v) = ((i32::from(y) - 16) * 298 + 128, i32::from(u) - 128, i32::from(v) - 128);
        [y + 409 * v, y - 100 * u - 208 * v, y + 516 * u].map(|c| (c >> 8).clamp(0, 255) as u8)
    };
    let mut out = Vec::with_capacity(w * h * 3);
    match layout {
        Layout::Jpeg => return Some(image::load_from_memory_with_format(data, image::ImageFormat::Jpeg).ok()?.into_rgb8()),
        Layout::Yuyv => data.get(..w * h * 2)?.chunks_exact(4).for_each(|p| {
            out.extend(color(p[0], p[1], p[3]));
            out.extend(color(p[2], p[1], p[3]));
        }),
        Layout::Nv12 => {
            let (light, tint) = data.get(..w * h + w * h.div_ceil(2))?.split_at(w * h);
            for y in 0..h {
                for x in 0..w {
                    let at = y / 2 * w + x / 2 * 2;
                    out.extend(color(light[y * w + x], *tint.get(at)?, *tint.get(at + 1)?));
                }
            }
        }
        Layout::Rgb => out.extend(data.get(..w * h * 3)?),
        Layout::Bgr => data.get(..w * h * 3)?.chunks_exact(3).for_each(|p| out.extend([p[2], p[1], p[0]])),
        Layout::Gray => data.get(..w * h)?.iter().for_each(|g| out.extend([*g; 3])),
    }
    RgbImage::from_raw(w as u32, h as u32, out)
}

/// Al massimo 640 per 480, con lati pari: di più non serve in chiamata, e i lati dispari non si comprimono.
pub fn fit(image: RgbImage) -> RgbImage {
    let image = shrink(image, 640);
    let (w, h) = (image.width() & !1, image.height() & !1);
    if (w, h) == image.dimensions() { image } else { image::imageops::crop_imm(&image, 0, 0, w, h).to_image() }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn halves(step: u8) -> RgbImage {
        RgbImage::from_fn(320, 240, |x, _| image::Rgb(if x < 160 { [220, 30, 30] } else { [20, 20, 120 + step] }))
    }

    fn right_colors(image: &ColorImage) {
        assert_eq!(image.resolution(), [320, 240]);
        let (left, right) = (image.pixels()[120 * 320 + 40], image.pixels()[120 * 320 + 280]);
        assert!(left.r() > 180 && left.b() < 80 && right.b() > 90 && right.r() < 70, "{left:?} {right:?}");
    }

    #[test]
    fn il_video_va_e_torna() {
        let mut encoder = Encoder::new(320, 240).unwrap();
        let units: Vec<_> = (0..10).map(|n| encoder.encode(&halves(n), false).unwrap()).filter(|u| !u.is_empty()).collect();
        assert!(units.len() >= 8, "{}", units.len());
        let first: Vec<u8> = kinds(&units[0]).collect();
        assert!(first.starts_with(&[7, 8]) && first.contains(&5), "{first:?}");
        let at = units[0].windows(4).position(|w| w[..3] == [0, 0, 1] && w[3] & 31 == 7).unwrap() + 4;
        // 66 è il profilo Baseline, quello dei telefoni.
        assert_eq!(units[0][at], 66);

        assert!(Decoder::new().decode(&units[1]).is_err(), "a metà video serve un fotogramma completo");
        let mut decoder = Decoder::new();
        let last = units.iter().filter_map(|u| decoder.decode(u).unwrap()).last().unwrap();
        right_colors(&last);
        assert!(kinds(&encoder.encode(&halves(3), true).unwrap()).any(|k| k == 5), "a richiesta un fotogramma completo");
    }

    /// Quello che si comprime qui lo deve leggere il Mac, che usa lo stesso formato dei telefoni.
    #[cfg(target_os = "macos")]
    #[test]
    fn il_mac_legge_il_nostro_video() {
        let mut encoder = Encoder::new(320, 240).unwrap();
        let mut mac = crate::camera::Decoder::new();
        let seen = (0..10).filter_map(|n| mac.decode(&encoder.encode(&halves(n), false).unwrap()).unwrap()).last().unwrap();
        right_colors(&seen);
    }

    #[test]
    fn i_formati_delle_fotocamere() {
        let red = |i: RgbImage| i.pixels().all(|p| p[0] > 240 && p[1] < 15 && p[2] < 15) && i.dimensions() == (2, 2);
        assert!(red(seen(Layout::Yuyv, 2, 2, &[81, 90, 81, 240, 81, 90, 81, 240]).unwrap()));
        assert!(red(seen(Layout::Nv12, 2, 2, &[81, 81, 81, 81, 90, 240]).unwrap()));
        assert!(red(seen(Layout::Bgr, 2, 2, &[0, 0, 255].repeat(4)).unwrap()));
        assert!(red(seen(Layout::Rgb, 2, 2, &[255, 0, 0].repeat(4)).unwrap()));
        assert!(seen(Layout::Gray, 2, 2, &[7; 3]).is_none() && seen(Layout::Jpeg, 2, 2, &[7; 3]).is_none());
        assert_eq!(fit(RgbImage::new(1280, 721)).dimensions(), (640, 360));
    }
}
