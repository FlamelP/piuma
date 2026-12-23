//! Quello che serve ai fotogrammi su ogni sistema.

use eframe::egui::{Color32, ColorImage};

/// Raddrizza l'immagine di un telefono girato: 3 vuol dire un quarto di giro in senso orario, 1 il contrario.
pub fn upright(image: ColorImage, turned: u8) -> ColorImage {
    let [w, h] = image.resolution();
    let size = match turned & 3 {
        0 => return image,
        2 => [w, h],
        _ => [h, w],
    };
    let mut pixels: Vec<Color32> = Vec::with_capacity(w * h);
    for y in 0..size[1] {
        for x in 0..size[0] {
            let (from_x, from_y) = match turned & 3 {
                3 => (y, h - 1 - x),
                2 => (w - 1 - x, h - 1 - y),
                _ => (w - 1 - y, x),
            };
            pixels.push(image.pixels()[from_y * w + from_x]);
        }
    }
    ColorImage::new(size, pixels)
}
