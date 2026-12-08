//! The import dialog for survey points: which of a CSV file's columns are
//! the easting, northing, height and ID, guessed from their names and
//! changed with drop-downs, over a preview of the first rows.

use eframe::egui;

use crate::survey_points::{ColumnMap, SurveyLayer, Table};
use crate::theme::Theme;

use super::panels::{choice_combo, prop_row};

/// How wide the window starts, in points.
const WIDTH: f32 = 440.0;
/// How far below the top of the window it starts, in points.
const TOP: f32 = 60.0;
/// The rows shown in the preview.
const PREVIEW_ROWS: usize = 5;

/// A file read, waiting for its columns to be chosen.
#[derive(Debug)]
pub(crate) struct ImportDialog {
    /// As given, for the window.
    path: String,
    /// The layer's name: the file's, without its extension.
    name: String,
    table: Table,
    columns: ColumnMap,
}

/// What the dialog was closed with.
#[derive(Debug)]
pub(crate) enum ImportOutcome {
    /// Add was clicked: the points, as a layer.
    Add(SurveyLayer),
    Cancel,
}

impl ImportDialog {
    /// For `table`, read from the file at `path`, with its columns guessed.
    pub(crate) fn new(path: &str, table: Table) -> Self {
        Self {
            path: path.to_owned(),
            name: SurveyLayer::name_for(std::path::Path::new(path)),
            columns: ColumnMap::guess(&table.header),
            table,
        }
    }

    /// Draws the window. Returns what it was closed with, once it is.
    pub(crate) fn show(&mut self, ctx: &egui::Context, theme: &Theme) -> Option<ImportOutcome> {
        let mut outcome = None;
        let mut open = true;
        egui::Window::new("Add survey points")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(WIDTH)
            .pivot(egui::Align2::CENTER_TOP)
            .default_pos(ctx.content_rect().center_top() + egui::vec2(0.0, TOP))
            .show(ctx, |ui| {
                ui.set_width(WIDTH);
                ui.horizontal(|ui| {
                    ui.strong(&self.name);
                    let rows = self.table.rows.len();
                    let plural = if rows == 1 { "" } else { "s" };
                    ui.weak(format!("{rows} row{plural}"));
                })
                .response
                .on_hover_text(&self.path);
                ui.add_space(theme.spacing.box_padding);

                let header = &self.table.header;
                let column_name = |column: Option<usize>, none: &str| {
                    column
                        .and_then(|column| header.get(column))
                        .map_or_else(|| none.to_owned(), Clone::clone)
                };
                let fields = [
                    ("X / Easting", &mut self.columns.x, false),
                    ("Y / Northing", &mut self.columns.y, false),
                    ("Z / Height", &mut self.columns.z, false),
                    ("ID (optional)", &mut self.columns.id, true),
                ];
                for (label, column, optional) in fields {
                    let shown = column_name(*column, if optional { "None" } else { "Choose…" });
                    prop_row(ui, label, |ui| {
                        choice_combo(ui, label, shown, |ui| {
                            if optional
                                && ui
                                    .add(egui::Button::selectable(column.is_none(), "None"))
                                    .clicked()
                            {
                                *column = None;
                            }
                            for (index, name) in header.iter().enumerate() {
                                let option = egui::Button::selectable(*column == Some(index), name);
                                if ui.add(option).clicked() {
                                    *column = Some(index);
                                }
                            }
                        })
                    });
                }
                ui.add_space(theme.spacing.box_padding);
                self.preview(ui, theme);
                ui.add_space(theme.spacing.box_padding);

                let columns = self.columns.columns();
                if columns.is_none() {
                    ui.colored_label(
                        theme.colors.warn,
                        "Choose three different columns for X, Y and Z.",
                    );
                }
                ui.horizontal(|ui| {
                    let add = ui
                        .add_enabled(columns.is_some(), egui::Button::new("Add"))
                        .on_hover_text("Add these points over the cloud");
                    if add.clicked()
                        && let Some(columns) = columns
                    {
                        let (points, skipped) = self.table.points(columns);
                        let layer = SurveyLayer::new(self.name.clone(), points, skipped);
                        outcome = Some(ImportOutcome::Add(layer));
                    }
                    if ui.button("Cancel").clicked() {
                        outcome = Some(ImportOutcome::Cancel);
                    }
                });
            });
        if !open {
            outcome = Some(ImportOutcome::Cancel);
        }
        outcome
    }

    /// The first few rows, with the chosen columns' headers marked.
    fn preview(&self, ui: &mut egui::Ui, theme: &Theme) {
        let role = |column: usize| {
            let map = &self.columns;
            [(map.x, "X"), (map.y, "Y"), (map.z, "Z"), (map.id, "ID")]
                .into_iter()
                .find(|(chosen, _)| *chosen == Some(column))
                .map(|(_, role)| role)
        };
        theme.box_frame().show(ui, |ui| {
            egui::ScrollArea::horizontal()
                .id_salt("survey_preview")
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    egui::Grid::new("survey_preview_grid")
                        .striped(true)
                        .show(ui, |ui| {
                            for (column, name) in self.table.header.iter().enumerate() {
                                let text = match role(column) {
                                    Some(role) => egui::RichText::new(format!("{name} ({role})"))
                                        .color(theme.colors.active_text),
                                    None => egui::RichText::new(name).weak(),
                                };
                                ui.label(text.small());
                            }
                            ui.end_row();
                            for row in self.table.rows.iter().take(PREVIEW_ROWS) {
                                for column in 0..self.table.header.len() {
                                    let value = row.get(column).map_or("", String::as_str);
                                    ui.label(egui::RichText::new(value).small().monospace());
                                }
                                ui.end_row();
                            }
                        });
                });
        });
    }
}
