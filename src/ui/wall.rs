//! Sfondi delle chat: uno per tutte e, se si vuole, uno diverso per una sola. Una tinta oppure una foto del Mac.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use eframe::egui::{self, Align2, Color32, FontId, Rect, Sense, Ui, vec2};
use egui_phosphor::regular as icon;
use image::ImageDecoder;

use super::App;
use super::theme::{COVERS, Theme};
use crate::hub::{Hub, Notice};
use crate::store::ChatRow;

/// Impostazione dello sfondo di tutte le chat; quella di una sola ha in coda account e chat.
pub const EVERYWHERE: &str = "wall";
/// Lato più lungo delle foto: basta per lo schermo e tiene bassa la memoria.
const SIDE: u32 = 1800;

#[derive(Clone, Debug, PartialEq)]
pub enum Wall {
    Plain,
    Tint(usize),
    Photo(String),
}

impl Wall {
    /// `None` se non c'è una scelta: per una chat vale allora quella di tutte.
    fn parse(value: &str) -> Option<Self> {
        match value.split_once(':') {
            Some(("tint", index)) => index.parse().ok().filter(|i| *i < COVERS.len()).map(Self::Tint),
            // Solo un nome di file: lo sfondo sta sempre nella sua cartella.
            Some(("photo", name)) if !name.is_empty() && !name.contains(['/', '\\']) && !name.starts_with('.') => Some(Self::Photo(name.into())),
            _ if value == "none" => Some(Self::Plain),
            _ => None,
        }
    }

    fn write(&self) -> String {
        match self {
            Self::Plain => "none".into(),
            Self::Tint(index) => format!("tint:{index}"),
            Self::Photo(name) => format!("photo:{name}"),
        }
    }
}

pub fn key(account: &str, chat: &str) -> String {
    format!("{EVERYWHERE}:{account}:{chat}")
}

fn tint(t: &Theme, index: usize) -> Color32 {
    t.page.lerp_to_gamma(COVERS[index].1, if t.dark { 0.30 } else { 0.15 })
}

fn folder(dir: &Path) -> PathBuf {
    dir.join("sfondi")
}

/// Copia ridotta della foto, dritta e senza i dati della macchina fotografica. `sips` legge anche le HEIC dell'iPhone.
fn copy_in(dir: &Path, from: &Path) -> Result<String> {
    let folder = folder(dir);
    std::fs::create_dir_all(&folder)?;
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_nanos();
    let (rough, name) = (folder.join(format!(".{stamp}.jpg")), format!("{stamp}.jpg"));
    if !crate::system::MAC {
        std::fs::copy(from, &rough)?;
    }
    let done = !crate::system::MAC || std::process::Command::new("/usr/bin/sips")
        .args(["-s", "format", "jpeg", "-Z", &SIDE.to_string()])
        .arg(from)
        .arg("--out")
        .arg(&rough)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()?
        .success();
    let copied = (|| {
        if !done {
            bail!(t!("questa foto non si può leggere", "this photo can't be read"));
        }
        let mut decoder = image::ImageReader::open(&rough)?.with_guessed_format()?.into_decoder()?;
        let turned = decoder.orientation()?;
        let mut picture = image::DynamicImage::from_decoder(decoder)?;
        picture.apply_orientation(turned);
        if picture.width().max(picture.height()) > SIDE as u32 {
            picture = picture.thumbnail(SIDE as u32, SIDE as u32);
        }
        picture.to_rgb8().save(folder.join(&name)).context(t!("foto non salvata", "photo not saved"))
    })();
    let _ = std::fs::remove_file(&rough);
    copied.map(|()| name)
}

/// Toglie le copie che nessuna chat usa più.
fn tidy(hub: &Hub) {
    let used: Vec<String> = hub.store.settings_under(EVERYWHERE);
    let Ok(files) = std::fs::read_dir(folder(&hub.dir)) else { return };
    for file in files.flatten() {
        let name = file.file_name().to_string_lossy().into_owned();
        // Una copia appena fatta può non essere ancora scritta tra le scelte.
        let fresh = file.metadata().and_then(|m| m.modified()).ok().and_then(|at| at.elapsed().ok()).is_none_or(|age| age.as_secs() < 60);
        if !fresh && !name.starts_with('.') && !used.contains(&Wall::Photo(name).write()) {
            let _ = std::fs::remove_file(file.path());
        }
    }
}

impl App {
    fn wall(&self, chat: &ChatRow) -> Wall {
        let read = |key: &str| self.hub.store.setting(key).and_then(|v| Wall::parse(&v));
        read(&key(&chat.account, &chat.id)).or_else(|| read(EVERYWHERE)).unwrap_or(Wall::Plain)
    }

    /// Dipinge lo sfondo sotto i messaggi. Restituisce se ce n'è uno.
    pub(super) fn paint_wall(&mut self, ui: &Ui, area: Rect, chat: &ChatRow) -> bool {
        let t = Theme::of(ui);
        match self.wall(chat) {
            Wall::Plain => false,
            Wall::Tint(index) => {
                ui.painter().rect_filled(area, 0.0, tint(&t, index));
                true
            }
            Wall::Photo(name) => {
                let path = folder(&self.hub.dir).join(name);
                let Ok(Some(texture)) = self.pictures.get(ui.ctx(), &path.to_string_lossy(), SIDE) else { return false };
                super::chat::paint_cropped(ui, &texture, area, 0);
                // Un velo del colore del foglio: la foto resta dietro ai messaggi.
                ui.painter().rect_filled(area, 0.0, t.page.gamma_multiply(0.35));
                true
            }
        }
    }

    pub(super) fn set_wall(&mut self, key: &str, wall: Option<Wall>) {
        if let Err(e) = self.hub.store.set_setting(key, &wall.map(|w| w.write()).unwrap_or_default()) {
            self.fail(tf!("Scelta non salvata: {e}", "Choice not saved: {e}"));
        }
        tidy(&self.hub);
    }

    pub(super) fn photo_wall(&mut self, key: &str, from: PathBuf) {
        let (hub, key) = (self.hub.clone(), key.to_string());
        let work = move || {
            let saved = copy_in(&hub.dir, &from).and_then(|name| Ok(hub.store.set_setting(&key, &Wall::Photo(name).write())?));
            match saved {
                Ok(()) => tidy(&hub),
                Err(e) => hub.notify(Notice::Failed(tf!("Sfondo non cambiato: {e:#}", "Wallpaper not changed: {e:#}"))),
            }
            hub.changed();
        };
        // Nelle scene di prova la cattura non aspetta.
        if self.demo {
            work();
        } else {
            self.runtime.spawn_blocking(work);
        }
    }

    /// Le scelte per `key`. Per una sola chat si può anche tornare allo sfondo di tutte.
    pub(super) fn wall_picker(&mut self, ui: &mut Ui, key: &str) {
        let t = Theme::of(ui);
        let own = self.hub.store.setting(key).and_then(|v| Wall::parse(&v));
        let single = key != EVERYWHERE;
        let current = if single { own.clone() } else { Some(own.clone().unwrap_or(Wall::Plain)) };
        let mut choices = vec![Wall::Plain];
        choices.extend((0..COVERS.len()).map(Wall::Tint));
        if let Some(photo @ Wall::Photo(_)) = &own {
            choices.push(photo.clone());
        }
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
            for wall in choices {
                let (rect, response) = ui.allocate_exact_size(vec2(34.0, 42.0), Sense::click());
                let on = current.as_ref() == Some(&wall);
                if on || response.has_focus() || response.hovered() {
                    let stroke = egui::Stroke::new(2.0, if on { t.ink } else { t.soft });
                    ui.painter().rect_stroke(rect, 7.0, stroke, egui::StrokeKind::Inside);
                }
                let inside = rect.shrink(4.0);
                let name = match &wall {
                    Wall::Plain => {
                        ui.painter().rect(inside, 4.0, t.page, egui::Stroke::new(1.0, t.soft), egui::StrokeKind::Inside);
                        ui.painter().text(inside.center(), Align2::CENTER_CENTER, icon::PROHIBIT, FontId::proportional(15.0), t.soft);
                        t!("Nessuno sfondo", "No wallpaper")
                    }
                    Wall::Tint(index) => {
                        let names = COVERS[*index].0;
                        ui.painter().rect(inside, 4.0, tint(&t, *index), egui::Stroke::new(1.0, COVERS[*index].1), egui::StrokeKind::Inside);
                        t!(names.0, names.1)
                    }
                    Wall::Photo(file) => {
                        let path = folder(&self.hub.dir).join(file);
                        if let Ok(Some(texture)) = self.pictures.get(ui.ctx(), &path.to_string_lossy(), 120) {
                            super::chat::paint_cropped(ui, &texture, inside, 4);
                        }
                        t!("La tua foto", "Your photo")
                    }
                };
                response.widget_info(|| egui::WidgetInfo::selected(egui::Role::RadioButton, true, on, name));
                if response.on_hover_text(name).clicked() {
                    self.set_wall(key, Some(wall));
                }
            }
        });
        ui.horizontal_wrapped(|ui| {
            if ui.button(t!("Scegli una foto", "Choose a photo")).clicked()
                && let Some(path) = rfd::FileDialog::new().add_filter(t!("Foto", "Photo"), &["jpg", "jpeg", "png", "webp", "heic", "tiff"]).pick_file()
            {
                self.photo_wall(key, path);
            }
            if single && own.is_some() && ui.button(t!("Come le altre chat", "Same as other chats")).clicked() {
                self.set_wall(key, None);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lo_sfondo_si_salva_e_si_rilegge() {
        for wall in [Wall::Plain, Wall::Tint(3), Wall::Photo("12.jpg".into())] {
            assert_eq!(Wall::parse(&wall.write()), Some(wall));
        }
        for wrong in ["", "tint:99", "photo:../piuma.db", "photo:/etc/hosts", "photo:.x"] {
            assert_eq!(Wall::parse(wrong), None, "{wrong}");
        }
    }

    #[test]
    fn la_foto_si_copia_ridotta() {
        let dir = std::env::temp_dir().join(format!("piuma-sfondo-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let from = dir.join("grande.png");
        image::RgbImage::from_pixel(2400, 1200, image::Rgb([200, 80, 40])).save(&from).unwrap();
        let name = copy_in(&dir, &from).unwrap();
        assert_eq!(image::image_dimensions(folder(&dir).join(name)).unwrap(), (1800, 900));
        assert_eq!(std::fs::read_dir(folder(&dir)).unwrap().count(), 1, "nessun file di passaggio");
        std::fs::write(dir.join("finta.jpg"), "ciao").unwrap();
        assert!(copy_in(&dir, &dir.join("finta.jpg")).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
