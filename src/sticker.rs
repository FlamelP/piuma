//! Adesivi fatti qui: da un'immagine, una GIF o un video, con o senza suono.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use image::RgbaImage;

/// WhatsApp li vuole WebP di 512 punti per lato, con lo sfondo trasparente.
const SIDE: u32 = 512;
const STILL: usize = 100_000;
const MOVING: usize = 500_000;
/// Di un video si prendono i primi secondi, immagini e suono, come fa il telefono.
const FILM: f32 = 5.0;
/// Il telefono ne accetta 10 in tutto.
const SOUND: f32 = 9.9;
/// Fotogrammi al secondo.
const PACE: u32 = 12;

pub struct Made {
    pub image: Vec<u8>,
    pub moving: bool,
    /// Durata in secondi del suono scritto in `target`.
    pub sound: Option<u32>,
}

/// `sound` è un file audio, oppure lo stesso `path` per tenere il suono del video.
pub fn make(path: &Path, sound: Option<&Path>, target: &Path) -> Result<Made> {
    let film = crate::film::is_film(&path.to_string_lossy()) || crate::clip::is_animated(path);
    let image = if film { self::film(path)? } else { picture(path)? };
    let moving = moves(&image);
    let sound = match sound {
        // Un video muto dà un adesivo muto.
        Some(own) if own == path => crate::audio::to_clip(own, target, FILM).inspect_err(|e| eprintln!("suono: {e:#}")).ok(),
        Some(file) => Some(crate::audio::to_clip(file, target, SOUND)?),
        None => None,
    };
    Ok(Made { image, moving, sound })
}

/// Al centro di un foglio trasparente, intera.
fn page(image: &RgbaImage) -> RgbaImage {
    let mut page = RgbaImage::new(SIDE, SIDE);
    image::imageops::overlay(&mut page, image, (SIDE as i64 - image.width() as i64) / 2, (SIDE as i64 - image.height() as i64) / 2);
    page
}

fn picture(path: &Path) -> Result<Vec<u8>> {
    let image = image::ImageReader::open(path)?.with_guessed_format()?.decode().context(t!("immagine non leggibile", "couldn't read the image"))?;
    let page = page(&image.resize(SIDE, SIDE, image::imageops::FilterType::Lanczos3).to_rgba8());
    let encode = |quality| webp::Encoder::from_rgba(&page, SIDE, SIDE).encode(quality).to_vec();
    Ok([85.0, 65.0, 45.0].into_iter().map(encode).find(|data| data.len() <= STILL).unwrap_or_else(|| encode(25.0)))
}

fn film(path: &Path) -> Result<Vec<u8>> {
    let step = Duration::from_secs(1) / PACE;
    let (mut pages, mut next): (Vec<(i32, RgbaImage)>, _) = (Vec::new(), Duration::ZERO);
    crate::clip::walk(path, SIDE, &mut |at, frame| {
        if at.as_secs_f32() > FILM {
            return false;
        }
        if at >= next {
            let [w, h] = frame.resolution();
            let bytes = frame.pixels().iter().flat_map(|c| c.to_srgba_unmultiplied()).collect();
            if let Some(image) = RgbaImage::from_raw(w as u32, h as u32, bytes) {
                let image = image::DynamicImage::ImageRgba8(image).resize(SIDE, SIDE, image::imageops::FilterType::Triangle).to_rgba8();
                pages.push((at.as_millis() as i32, page(&image)));
            }
            next = at + step.mul_f32(0.9);
        }
        true
    })?;
    if pages.is_empty() {
        bail!(t!("video non leggibile", "couldn't read the video"));
    }
    let encode = |quality: f32, every: usize| -> Result<Vec<u8>> {
        let mut config = webp::WebPConfig::new().map_err(|()| anyhow::anyhow!("webp"))?;
        (config.quality, config.method) = (quality, 3);
        let mut encoder = webp::AnimEncoder::new(SIDE, SIDE, &config);
        for (at, page) in pages.iter().step_by(every) {
            encoder.add_frame(webp::AnimFrame::from_rgba(page, SIDE, SIDE, *at));
        }
        let made = encoder.try_encode().map_err(|e| anyhow::anyhow!(tf!("adesivo non creato: {e:?}", "sticker not created: {e:?}")))?;
        Ok(made.to_vec())
    };
    // Se pesa troppo si perde prima un po' di finezza, poi metà dei fotogrammi.
    let mut smallest = Vec::new();
    for (quality, every) in [(60.0, 1), (30.0, 1), (30.0, 2), (10.0, 3)] {
        smallest = encode(quality, every)?;
        if smallest.len() <= MOVING {
            break;
        }
    }
    // La libreria guarda solo i ritagli che scrive: se attorno c'è del vuoto va detto, o diventa nero.
    if moves(&smallest) && pages.iter().any(|(_, page)| page.pixels().any(|p| p[3] < 255)) {
        smallest[20] |= 0x10;
    }
    Ok(smallest)
}

/// Un WebP con più di un fotogramma: se sono tutti uguali ne esce uno fermo.
fn moves(webp: &[u8]) -> bool {
    webp.get(12..16) == Some(b"VP8X") && webp.get(20).is_some_and(|flags| flags & 0x02 != 0)
}

/// Dove aspetta il suono finché non se ne conosce il nome definitivo.
pub fn draft(folder: &Path) -> PathBuf {
    folder.join(format!("suono-{}.ogg", jiff::Timestamp::now().as_nanosecond()))
}

/// Una faccina che saluta, per la dimostrazione.
pub fn demo() -> Result<Vec<u8>> {
    const WIDE: u32 = 220;
    let pages: Vec<RgbaImage> = (0..8)
        .map(|n| {
            let lean = (n as f32 / 8.0 * std::f32::consts::TAU).sin() * 9.0;
            RgbaImage::from_fn(WIDE, WIDE, |x, y| {
                let (x, y) = (x as f32 - 110.0 - lean, y as f32 - 110.0);
                let far = |cx: f32, cy: f32| ((x - cx).powi(2) + (y - cy).powi(2)).sqrt();
                let smile = (44.0..54.0).contains(&far(0.0, 8.0)) && y > 24.0;
                match () {
                    () if far(0.0, 0.0) > 92.0 => image::Rgba([0, 0, 0, 0]),
                    () if far(-32.0, -22.0) < 11.0 || far(32.0, -22.0) < 11.0 || smile => image::Rgba([74, 44, 20, 255]),
                    () => image::Rgba([250, 200, 72, 255]),
                }
            })
        })
        .collect();
    let mut config = webp::WebPConfig::new().map_err(|()| anyhow::anyhow!("webp"))?;
    config.quality = 80.0;
    let mut encoder = webp::AnimEncoder::new(WIDE, WIDE, &config);
    for (n, page) in pages.iter().enumerate() {
        encoder.add_frame(webp::AnimFrame::from_rgba(page, WIDE, WIDE, n as i32 * 90));
    }
    Ok(encoder.try_encode().map_err(|e| anyhow::anyhow!("{e:?}"))?.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn place(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("piuma-adesivo-{}-{name}", std::process::id()))
    }

    fn tone(path: &Path, seconds: u32) {
        let samples: Vec<i16> = (0..48_000 * seconds).map(|i| ((i as f32 * 0.05).sin() * 9000.0) as i16).collect();
        std::fs::write(path, crate::audio::wav(&samples, 48_000)).unwrap();
    }

    #[test]
    fn una_foto_diventa_un_adesivo_e_puo_suonare() {
        let (path, noise, target) = (place("foto.png"), place("lungo.wav"), place("foto.ogg"));
        RgbaImage::from_fn(900, 300, |x, y| image::Rgba([x as u8, y as u8, (x * y) as u8, 255])).save(&path).unwrap();
        tone(&noise, 14);
        let made = make(&path, None, &target).unwrap();
        assert!(!made.moving && made.sound.is_none() && !target.exists());
        assert!(made.image.len() <= STILL, "{}", made.image.len());
        let image = image::load_from_memory_with_format(&made.image, image::ImageFormat::WebP).unwrap().to_rgba8();
        assert_eq!((image.dimensions(), image.get_pixel(5, 5)[3], image.get_pixel(256, 256)[3]), ((512, 512), 0, 255));

        // Un audio lungo si ferma a 10 secondi.
        let made = make(&path, Some(&noise), &target).unwrap();
        assert_eq!(made.sound, Some(10));
        let heard = crate::audio::read(&target).unwrap().len() as f32 / 48_000.0;
        assert!((9.5..10.0).contains(&heard), "{heard}");
        assert!(make(&path, Some(Path::new("/non/esiste.mp3")), &target).is_err(), "un suono scelto che non si legge è un errore");
        for file in [path, noise, target] {
            let _ = std::fs::remove_file(file);
        }
    }

    #[test]
    fn una_gif_resta_in_movimento() {
        let (gif, webp, target) = (place("sole.gif"), place("sole.webp"), place("sole.ogg"));
        {
            let mut encoder = image::codecs::gif::GifEncoder::new(std::fs::File::create(&gif).unwrap());
            for n in 0..6u8 {
                let frame = RgbaImage::from_fn(120, 60, |x, _| image::Rgba([n * 40, x as u8, 90, 255]));
                encoder.encode_frame(image::Frame::from_parts(frame, 0, 0, image::Delay::from_numer_denom_ms(100, 1))).unwrap();
            }
        }
        // Il suo suono non c'è: resta muto, senza fermarsi.
        let made = make(&gif, Some(&gif), &target).unwrap();
        assert!(made.moving && made.sound.is_none());
        assert!(made.image.len() <= MOVING);
        std::fs::write(&webp, &made.image).unwrap();
        assert!(crate::clip::is_animated(&webp));
        let mut seen = Vec::new();
        crate::clip::walk(&webp, 512, &mut |at, frame| {
            seen.push((at.as_millis(), frame));
            true
        })
        .unwrap();
        assert!(seen.len() >= 6, "{}", seen.len());
        assert!((480..=720).contains(&seen.last().unwrap().0), "{}", seen.last().unwrap().0);
        assert_eq!(seen[0].1.resolution(), [512, 512]);
        assert_eq!(seen[0].1.pixels()[0].a(), 0, "attorno è trasparente");
        for file in [gif, webp, target] {
            let _ = std::fs::remove_file(file);
        }
    }

    #[test]
    #[ignore = "serve un video vero in PIUMA_PROVA_VIDEO"]
    fn un_video_vero_diventa_un_adesivo_con_il_suo_suono() {
        let path = PathBuf::from(std::env::var("PIUMA_PROVA_VIDEO").unwrap());
        let (webp, target) = (path.with_extension("webp"), path.with_extension("ogg"));
        let start = std::time::Instant::now();
        let made = make(&path, Some(&path), &target).unwrap();
        eprintln!("{} KB in {:?}, suono {:?}", made.image.len() / 1000, start.elapsed(), made.sound);
        assert!(made.moving && made.image.len() <= MOVING);
        assert_eq!(made.sound, Some(5));
        std::fs::write(webp, made.image).unwrap();
    }
}
