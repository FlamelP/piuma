//! La guida delle API, da leggere dentro Piuma o da scaricare. Il testo è lo stesso di `docs/`.

use eframe::egui::{self, Align, Frame, Layout, Margin, RichText, ScrollArea, Ui, vec2};

use super::App;
use super::theme::{Theme, bold};

/// La guida nella lingua dell'app, con la porta scelta negli esempi.
fn guide(port: u16) -> String {
    t!(include_str!("../../docs/api.it.md"), include_str!("../../docs/api.md")).replace("48426", &port.to_string())
}

#[derive(Debug, PartialEq)]
enum Block<'a> {
    Heading(&'a str),
    Text(&'a str),
    Item(&'a str),
    Code(String),
    Table(Vec<Vec<&'a str>>),
}

/// Il poco Markdown usato dalla guida: titoli, paragrafi, elenchi, codice e tabelle.
fn blocks(text: &str) -> Vec<Block<'_>> {
    let mut out = Vec::new();
    let mut lines = text.lines().peekable();
    while let Some(line) = lines.next() {
        if line.starts_with("```") {
            let code: Vec<_> = lines.by_ref().take_while(|l| !l.starts_with("```")).collect();
            out.push(Block::Code(code.join("\n")));
        } else if line.starts_with('|') {
            let mut rows = vec![cells(line)];
            while let Some(row) = lines.next_if(|l| l.starts_with('|')) {
                if !row.starts_with("| ---") {
                    rows.push(cells(row));
                }
            }
            out.push(Block::Table(rows));
        } else if let Some(title) = line.strip_prefix("## ") {
            out.push(Block::Heading(title));
        } else if let Some(item) = line.strip_prefix("- ") {
            out.push(Block::Item(item));
        } else if !line.is_empty() && !line.starts_with("# ") {
            out.push(Block::Text(line));
        }
    }
    out
}

fn cells(row: &str) -> Vec<&str> {
    row.trim_matches('|').split('|').map(str::trim).collect()
}

/// Un paragrafo, con le parole tra ` a larghezza fissa.
fn prose(ui: &mut Ui, text: &str) {
    let ink = Theme::of(ui).ink;
    let mut job = egui::text::LayoutJob::default();
    for (at, piece) in text.split('`').enumerate() {
        let font = if at % 2 == 1 { egui::FontId::monospace(12.5) } else { egui::FontId::proportional(14.0) };
        job.append(piece, 0.0, egui::TextFormat { font_id: font, color: ink, line_height: Some(20.0), ..Default::default() });
    }
    job.wrap.max_width = ui.available_width();
    ui.add(egui::Label::new(job).selectable(true));
}

fn code(ui: &mut Ui, text: &str) {
    let t = Theme::of(ui);
    Frame::new().fill(t.incoming).corner_radius(8.0).inner_margin(Margin::symmetric(12, 10)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.add(egui::Label::new(RichText::new(text).monospace().size(12.5).color(t.ink)).wrap().selectable(true));
        if ui.button(t!("Copia", "Copy")).clicked() {
            ui.ctx().copy_text(text.into());
        }
    });
}

fn table(ui: &mut Ui, rows: &[Vec<&str>]) {
    let left = (ui.available_width() * 0.36).min(210.0);
    for (at, row) in rows.iter().enumerate() {
        ui.horizontal_top(|ui| {
            let (first, rest) = (row.first().copied().unwrap_or_default(), row.get(1).copied().unwrap_or_default());
            let cell = |ui: &mut Ui, width: f32, text: &str| {
                ui.allocate_ui_with_layout(vec2(width, 0.0), Layout::top_down(Align::Min), |ui| {
                    ui.set_width(width);
                    if at == 0 { ui.label(bold(text, 14.0)).rect } else { prose(ui, text); ui.min_rect() }
                });
            };
            cell(ui, left, first);
            cell(ui, ui.available_width(), rest);
        });
        if at + 1 < rows.len() {
            ui.separator();
        }
    }
}

impl App {
    /// I due pulsanti nelle impostazioni.
    pub(super) fn guide_buttons(&mut self, ui: &mut Ui, port: u16) {
        ui.horizontal(|ui| {
            if ui.button(t!("Leggi la documentazione", "Read the docs")).clicked() {
                self.form.guide = true;
            }
            if ui.button(t!("Scaricala", "Download")).clicked() {
                self.save_guide(port);
            }
        });
    }

    fn save_guide(&mut self, port: u16) {
        let chosen = rfd::FileDialog::new()
            .set_directory(crate::system::downloads())
            .set_file_name(t!("API di Piuma.md", "Piuma API.md"))
            .add_filter("Markdown", &["md"])
            .save_file();
        let Some(path) = chosen else { return };
        match std::fs::write(&path, guide(port)) {
            Ok(()) => self.say(t!("Documentazione salvata", "Docs saved").into()),
            Err(e) => self.fail(tf!("Documentazione non salvata: {e}", "Docs not saved: {e}")),
        }
    }

    pub(super) fn guide_card(&mut self, ui: &mut Ui) {
        if !self.form.guide {
            return;
        }
        let port = crate::api::port(&self.hub.store);
        let screen = ui.ctx().content_rect();
        let mut close = false;
        let modal = egui::Modal::new(egui::Id::unique("guida")).frame(super::theme::sheet(ui)).show(ui.ctx(), |ui| {
            ui.set_width((screen.width() - 80.0).min(660.0));
            ui.horizontal(|ui| {
                ui.label(bold(t!("Documentazione delle API", "API docs"), 18.0));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    close = ui.button(t!("Chiudi", "Close")).clicked();
                    if ui.button(t!("Scaricala", "Download")).clicked() {
                        self.save_guide(port);
                    }
                });
            });
            ui.add_space(8.0);
            let height = screen.height() - 150.0;
            let mut area = ScrollArea::vertical().max_height(height).min_scrolled_height(height).auto_shrink(false);
            if self.shot.is_some() {
                // Nelle schermate si vedono anche le tabelle.
                area = area.vertical_scroll_offset(560.0);
            }
            area.show(ui, |ui| {
                Frame::new().inner_margin(Margin { right: 14, ..Margin::ZERO }).show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 8.0;
                    for block in blocks(&guide(port)) {
                        match block {
                            Block::Heading(title) => {
                                ui.add_space(14.0);
                                ui.label(bold(title, 16.0));
                            }
                            Block::Text(text) => prose(ui, text),
                            Block::Item(text) => {
                                ui.horizontal_top(|ui| {
                                    ui.label("•");
                                    ui.vertical(|ui| prose(ui, text));
                                });
                            }
                            Block::Code(text) => code(ui, &text),
                            Block::Table(rows) => table(ui, &rows),
                        }
                    }
                });
            });
        });
        if close || modal.should_close() {
            self.form.guide = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn le_due_guide_dicono_le_stesse_cose() {
        let (it, en) = (include_str!("../../docs/api.it.md"), include_str!("../../docs/api.md"));
        let shape = |text: &str| {
            blocks(text)
                .iter()
                .map(|b| match b {
                    Block::Table(rows) => format!("tabella {}", rows.len()),
                    Block::Code(text) => format!("codice {}", text.lines().count()),
                    other => format!("{:?}", std::mem::discriminant(other)),
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(shape(it), shape(en));
        // Ogni chiamata compare in tutte e due, e nessun segno resta aperto.
        for (from, to) in [(it, en), (en, it)] {
            for call in from.split('`').filter(|p| p.starts_with("GET /") || p.starts_with("POST /") || p.starts_with("DELETE /")) {
                assert!(to.contains(call), "{call}");
            }
            assert_eq!(from.matches('`').count() % 2, 0);
        }
    }

    #[test]
    fn gli_esempi_usano_la_porta_scelta() {
        let text = guide(50123);
        assert!(text.contains("127.0.0.1:50123/v1") && !text.contains("48426"));
    }
}
