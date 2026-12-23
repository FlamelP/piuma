//! Le emoji su Windows e Linux: dal carattere Noto Color Emoji accanto a Piuma, o da quello del sistema.

use std::collections::HashMap;
use std::sync::OnceLock;

use eframe::egui::{Color32, ColorImage, epaint::text::{GlyphBitmap, RasterizedGlyph}, vec2};
use swash::FontRef;
use swash::scale::image::Content;
use swash::scale::{Render, ScaleContext, Source, StrikeWith};
use swash::shape::ShapeContext;

use super::theme::system_font;

fn font() -> Option<FontRef<'static>> {
    static DATA: OnceLock<Option<&'static [u8]>> = OnceLock::new();
    let data = DATA.get_or_init(|| {
        let folder = std::env::current_exe().ok().and_then(|p| Some(p.parent()?.to_path_buf())).unwrap_or_default();
        let name = "NotoColorEmoji.ttf";
        let beside = [folder.join(name), folder.join("../share/piuma").join(name)];
        let known = ["/usr/share/fonts/truetype/noto/NotoColorEmoji.ttf", "/usr/share/fonts/noto/NotoColorEmoji.ttf", "C:\\Windows\\Fonts\\seguiemj.ttf"];
        beside.iter().map(|p| p.to_string_lossy().into_owned()).chain(known.map(String::from)).find_map(|p| system_font(&p))
    });
    FontRef::from_index((*data)?, 0)
}

pub fn draw(cluster: &str, size: f32) -> Option<RasterizedGlyph> {
    let font = font()?;
    let mut shapes = ShapeContext::new();
    let mut shaper = shapes.builder(font).size(size).build();
    shaper.add_str(cluster);
    let mut glyphs = Vec::new();
    shaper.shape_with(|c| glyphs.extend(c.glyphs.iter().map(|g| (g.id, g.advance))));
    // Più di un segno vuol dire che il carattere non conosce questa unione: ci pensa egui.
    glyphs.retain(|(_, advance)| *advance > 0.0);
    let [(id, advance)] = glyphs[..] else { return None };
    if id == 0 {
        return None;
    }
    let mut scales = ScaleContext::new();
    let mut scaler = scales.builder(font).size(size).build();
    let picture = Render::new(&[Source::ColorBitmap(StrikeWith::BestFit), Source::ColorOutline(0)]).render(&mut scaler, id)?;
    if picture.content != Content::Color || picture.placement.width == 0 {
        return None;
    }
    let side = [picture.placement.width as usize, picture.placement.height as usize];
    let colors: Vec<Color32> = picture.data.as_chunks::<4>().0.iter().map(|&[r, g, b, a]| Color32::from_rgba_unmultiplied(r, g, b, a)).collect();
    if colors.len() != side[0] * side[1] {
        return None;
    }
    Some(RasterizedGlyph {
        bitmap: GlyphBitmap {
            image: ColorImage::new(side, colors),
            offset_px: vec2(picture.placement.left as f32, -picture.placement.top as f32),
            is_color: true,
        },
        advance_px: advance,
    })
}

/// Qui la ricerca usa i nomi inglesi.
pub fn names(_english: bool) -> HashMap<String, String> {
    HashMap::new()
}
