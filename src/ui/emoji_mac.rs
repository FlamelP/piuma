//! Le emoji disegnate da macOS con il suo carattere (anche unite, bandiere e toni di pelle), e i loro nomi.

use std::collections::HashMap;
use std::ffi::{c_char, c_void};
use std::ptr;

use eframe::egui::{Color32, ColorImage, epaint::text::{GlyphBitmap, RasterizedGlyph}, vec2};
use objc2_foundation::{NSDictionary, NSString, NSURL};

type Ref = *const c_void;

const UTF8: u32 = 0x0800_0100;
/// Alfa per ultima, colori già moltiplicati: lo stesso formato di egui.
const PREMULTIPLIED_LAST: u32 = 1;

#[repr(C)]
struct CallBacks {
    _opaque: [usize; 0],
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFTypeDictionaryKeyCallBacks: CallBacks;
    static kCFTypeDictionaryValueCallBacks: CallBacks;
    fn CFRelease(object: Ref);
    fn CFStringCreateWithBytes(alloc: Ref, bytes: *const u8, len: isize, encoding: u32, external: u8) -> Ref;
    fn CFStringCreateWithCString(alloc: Ref, text: *const c_char, encoding: u32) -> Ref;
    fn CFDictionaryCreate(alloc: Ref, keys: *const Ref, values: *const Ref, count: isize, key: *const CallBacks, value: *const CallBacks) -> Ref;
    fn CFAttributedStringCreate(alloc: Ref, text: Ref, attributes: Ref) -> Ref;
}

#[link(name = "CoreText", kind = "framework")]
unsafe extern "C" {
    static kCTFontAttributeName: Ref;
    fn CTFontCreateWithName(name: Ref, size: f64, matrix: Ref) -> Ref;
    fn CTLineCreateWithAttributedString(text: Ref) -> Ref;
    fn CTLineGetTypographicBounds(line: Ref, ascent: *mut f64, descent: *mut f64, leading: *mut f64) -> f64;
    fn CTLineDraw(line: Ref, context: Ref);
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGColorSpaceCreateDeviceRGB() -> Ref;
    fn CGBitmapContextCreate(data: *mut c_void, width: usize, height: usize, bits: usize, stride: usize, space: Ref, info: u32) -> Ref;
    fn CGContextSetTextPosition(context: Ref, x: f64, y: f64);
}

/// Oggetto di sistema rilasciato all'uscita.
struct Owned(Ref);

impl Owned {
    fn new(object: Ref) -> Option<Self> {
        (!object.is_null()).then_some(Self(object))
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: riferimento non nullo ottenuto da una funzione "Create", rilasciato una sola volta.
        unsafe { CFRelease(self.0) }
    }
}

pub fn draw(cluster: &str, size: f32) -> Option<RasterizedGlyph> {
    // SAFETY: ogni puntatore passato è valido per la durata della chiamata; gli oggetti creati
    // vengono controllati e rilasciati da `Owned`; il contesto scrive solo in `pixels`,
    // che ha esattamente `width * height * 4` byte e vive più a lungo di lui.
    unsafe {
        let name = Owned::new(CFStringCreateWithCString(ptr::null(), c"AppleColorEmoji".as_ptr(), UTF8))?;
        let font = Owned::new(CTFontCreateWithName(name.0, size as f64, ptr::null()))?;
        let text = Owned::new(CFStringCreateWithBytes(ptr::null(), cluster.as_ptr(), cluster.len() as isize, UTF8, 0))?;
        let (key, value) = (kCTFontAttributeName, font.0);
        let attributes = Owned::new(CFDictionaryCreate(
            ptr::null(), &key, &value, 1, &kCFTypeDictionaryKeyCallBacks, &kCFTypeDictionaryValueCallBacks,
        ))?;
        let attributed = Owned::new(CFAttributedStringCreate(ptr::null(), text.0, attributes.0))?;
        let line = Owned::new(CTLineCreateWithAttributedString(attributed.0))?;
        let (mut ascent, mut descent, mut leading) = (0.0, 0.0, 0.0);
        let advance = CTLineGetTypographicBounds(line.0, &mut ascent, &mut descent, &mut leading);
        if !(1.0..2000.0).contains(&advance) {
            return None;
        }
        // Qualche faccina sporge dal suo spazio, come quella che fa il saluto.
        let side = (size * 0.15).ceil();
        let (width, height) = (advance.ceil() as usize + 2 * side as usize, (ascent + descent).ceil() as usize + 2);
        let mut pixels = vec![0u8; width * height * 4];
        let space = Owned::new(CGColorSpaceCreateDeviceRGB())?;
        let context = Owned::new(CGBitmapContextCreate(
            pixels.as_mut_ptr().cast(), width, height, 8, width * 4, space.0, PREMULTIPLIED_LAST,
        ))?;
        let baseline = descent.ceil() + 1.0;
        CGContextSetTextPosition(context.0, f64::from(side), baseline);
        CTLineDraw(line.0, context.0);
        drop(context);

        let colors = pixels.chunks_exact(4).map(|p| Color32::from_rgba_premultiplied(p[0], p[1], p[2], p[3])).collect();
        Some(RasterizedGlyph {
            bitmap: GlyphBitmap {
                image: ColorImage::new([width, height], colors),
                offset_px: vec2(-side, baseline as f32 - height as f32),
                is_color: true,
            },
            advance_px: advance as f32,
        })
    }
}

/// I nomi che macOS dà alle emoji nella lingua scelta.
pub fn names(english: bool) -> HashMap<String, String> {
    let folder = if english { "en" } else { "it" };
    let path = format!("/System/Library/PrivateFrameworks/CoreEmoji.framework/Versions/A/Resources/{folder}.lproj/AppleName.strings");
    let url = NSURL::fileURLWithPath(&NSString::from_str(&path));
    // SAFETY: il file di sistema contiene solo coppie di testi; se manca, la ricerca usa i nomi inglesi.
    let found = unsafe { NSDictionary::<NSString, NSString>::dictionaryWithContentsOfURL_error(&url) };
    let Ok(found) = found else { return HashMap::new() };
    let (keys, values) = found.to_vecs();
    keys.iter().zip(&values).map(|(k, v)| (k.to_string(), v.to_string().to_lowercase())).collect()
}
