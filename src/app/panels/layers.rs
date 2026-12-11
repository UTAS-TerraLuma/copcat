//! The Layers section: every open cloud, which one is shown, or which two
//! are compared (each shown or hidden), and those still opening or that
//! failed to; then every raster, each shown or hidden, and how it's drawn.

use eframe::egui;

use crate::cloud::{CloudSlot, LayerId, PerCloud};
use crate::format::{file_name, format_count};
use crate::theme::Theme;

use super::status::spinner;
use super::widgets::{NumberField, prop_control, prop_row};
use crate::app::commands::Command;
use crate::app::rasters::RasterOptions;
use crate::app::tool_strip::{Icon, icon_button};
use crate::app::transect;

/// What the Layers section lists.
pub(crate) struct LayersView<'a> {
    /// One per layer, in the order they were opened.
    pub(crate) rows: Vec<LayerRow<'a>>,
    /// Whether two clouds are compared, rather than one shown.
    pub(crate) comparing: bool,
    /// Which of the two compared are shown.
    pub(crate) visible: PerCloud<bool>,
}

/// One layer, as the Layers section shows it.
pub(crate) struct LayerRow<'a> {
    pub(crate) id: LayerId,
    /// The path or URL it was opened from.
    pub(crate) source: &'a str,
    pub(crate) status: RowStatus<'a>,
    /// Its part in what's drawn: A for the cloud shown (or the first
    /// compared), B for the one compared with it, `None` for the rest.
    pub(crate) role: Option<CloudSlot>,
}

/// Where a layer is up to.
pub(crate) enum RowStatus<'a> {
    Opening,
    Open { points: u64 },
    Failed { error: &'a str },
}

/// One row per layer, each with its file name (the full source on hover),
/// how many points it has and an X that closes it, and below them, while
/// comparing, a button that stops comparing. Showing one cloud, each row's
/// radio button shows it and Compare compares the shown cloud with it.
/// Comparing, A's and B's rows have a checkbox that shows or hides them,
/// and the others have buttons that compare them as A or B instead. Pushes
/// what's asked for to `commands`.
pub(crate) fn layers_ui(
    ui: &mut egui::Ui,
    theme: &Theme,
    view: &LayersView<'_>,
    commands: &mut Vec<Command>,
) {
    let current = view
        .rows
        .iter()
        .find(|row| row.role == Some(CloudSlot::A))
        .map(|row| row.id);
    let compared = view
        .rows
        .iter()
        .find(|row| row.role == Some(CloudSlot::B))
        .map(|row| row.id);
    for row in &view.rows {
        layer_row(ui, theme, view, row, current, compared, commands);
        if let RowStatus::Failed { error } = row.status {
            ui.add(egui::Label::new(egui::RichText::new(error).color(theme.colors.error)).wrap());
        }
    }
    if view.comparing {
        let close = Command::CloseComparison;
        if ui
            .button(close.title())
            .on_hover_text("Stop comparing, and show A alone")
            .clicked()
        {
            commands.push(close);
        }
    }
}

/// The row for one layer.
fn layer_row(
    ui: &mut egui::Ui,
    theme: &Theme,
    view: &LayersView<'_>,
    row: &LayerRow<'_>,
    current: Option<LayerId>,
    compared: Option<LayerId>,
    commands: &mut Vec<Command>,
) {
    let name = file_name(row.source);
    let open = matches!(row.status, RowStatus::Open { .. });
    ui.horizontal(|ui| {
        right_to_left(ui, |ui| {
            close_button(ui, theme, row.id, name, commands);
            if let RowStatus::Open { points } = row.status {
                ui.label(egui::RichText::new(format_count(points)).weak())
                    .on_hover_text("Points in the file");
            }
            if !view.comparing
                && open
                && row.role.is_none()
                && let Some(a) = current
            {
                let compare = small_button(
                    ui,
                    "Compare",
                    &format!("Compare with {name}"),
                    "Compare the cloud shown (A) with this one (B)",
                );
                if compare.clicked() {
                    commands.push(Command::ComparePair(PerCloud { a, b: row.id }));
                }
            }
            rest_left_to_right(ui, |ui| {
                ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
                match row.status {
                    RowStatus::Opening => {
                        spinner(ui, theme, theme.fonts.body_size);
                        ui.add(egui::Label::new(format!("Opening {name}")).truncate())
                            .on_hover_text(row.source);
                    }
                    RowStatus::Failed { .. } => {
                        ui.add(egui::Label::new(format!("Failed to open {name}")).truncate())
                            .on_hover_text(row.source);
                    }
                    RowStatus::Open { .. } if view.comparing => {
                        compared_row(ui, view, row, name, current, compared, commands);
                    }
                    RowStatus::Open { .. } => {
                        let shown = row.role == Some(CloudSlot::A);
                        if ui.radio(shown, name).on_hover_text(row.source).clicked() && !shown {
                            commands.push(Command::ShowLayer(row.id));
                        }
                    }
                }
            });
        });
    });
}

/// The start of an open cloud's row while comparing: A's and B's
/// checkboxes, or buttons comparing it as A or B, then its name.
fn compared_row(
    ui: &mut egui::Ui,
    view: &LayersView<'_>,
    row: &LayerRow<'_>,
    name: &str,
    current: Option<LayerId>,
    compared: Option<LayerId>,
    commands: &mut Vec<Command>,
) {
    match row.role {
        Some(slot) => {
            let mut shown = view.visible[slot];
            let toggle = Command::ToggleLayer(slot);
            if ui
                .checkbox(&mut shown, slot.label())
                .on_hover_text(toggle.title())
                .changed()
            {
                commands.push(toggle);
            }
        }
        None => {
            if let (Some(a), Some(b)) = (current, compared) {
                for (slot, pair) in [
                    (CloudSlot::A, PerCloud { a: row.id, b }),
                    (CloudSlot::B, PerCloud { a, b: row.id }),
                ] {
                    let label = slot.label();
                    let button = small_button(
                        ui,
                        label,
                        &format!("Compare {name} as {label}"),
                        &format!("Compare this cloud as {label}, in place of the one that is"),
                    );
                    if button.clicked() {
                        commands.push(Command::ComparePair(pair));
                    }
                }
            }
        }
    }
    ui.add(egui::Label::new(name).truncate())
        .on_hover_text(row.source);
}

/// One raster layer, as the Layers section shows it and changes it.
pub(crate) struct RasterRow {
    pub(crate) id: LayerId,
    /// The path or URL it was opened from.
    pub(crate) source: String,
    pub(crate) status: RasterStatus,
    /// How it's drawn: the row's controls change these.
    pub(crate) options: RasterOptions,
    /// The height it's drawn flat at unless given one, in the file's
    /// coordinates.
    pub(crate) default_height: f64,
    /// Its profile line's colour, if it's heights.
    pub(crate) profile_color: Option<egui::Color32>,
}

/// Where a raster layer is up to.
pub(crate) enum RasterStatus {
    Opening,
    Open {
        /// Heights (a DSM, say), rather than an image.
        heights: bool,
    },
    Failed(String),
}

/// One row per raster, after the clouds': a checkbox showing or hiding it
/// with its file name (the full source on hover) and an X that closes it,
/// and under a shown one, its opacity, whether heights are drawn flat, and
/// the height it's drawn flat at. Later rasters are drawn over earlier
/// ones. Closing pushes [`Command::CloseLayer`] to `commands`; the rest
/// changes `rows`.
pub(crate) fn raster_rows_ui(
    ui: &mut egui::Ui,
    theme: &Theme,
    rows: &mut [RasterRow],
    commands: &mut Vec<Command>,
) {
    for row in rows {
        ui.push_id(("raster", row.id.0), |ui| {
            raster_row(ui, theme, row, commands)
        });
    }
}

fn raster_row(ui: &mut egui::Ui, theme: &Theme, row: &mut RasterRow, commands: &mut Vec<Command>) {
    let name = file_name(&row.source).to_owned();
    ui.horizontal(|ui| {
        right_to_left(ui, |ui| {
            close_button(ui, theme, row.id, &name, commands);
            rest_left_to_right(ui, |ui| {
                ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
                match row.status {
                    RasterStatus::Opening => {
                        spinner(ui, theme, theme.fonts.body_size);
                        ui.add(egui::Label::new(format!("Opening {name}")).truncate())
                            .on_hover_text(&row.source);
                    }
                    RasterStatus::Failed(_) => {
                        ui.add(egui::Label::new(format!("Failed to open {name}")).truncate())
                            .on_hover_text(&row.source);
                    }
                    RasterStatus::Open { .. } => {
                        ui.checkbox(&mut row.options.shown, name.as_str())
                            .on_hover_text(&row.source);
                    }
                }
            });
        });
    });
    match &row.status {
        RasterStatus::Failed(error) => {
            ui.add(egui::Label::new(egui::RichText::new(error).color(theme.colors.error)).wrap());
        }
        RasterStatus::Open { heights } if row.options.shown => {
            let options = &mut row.options;
            prop_row(ui, "Opacity", |ui| {
                ui.add(
                    NumberField::new(&mut options.opacity, 0.0..=1.0, "Opacity")
                        .step(0.1)
                        .precision(0.01),
                )
            });
            if *heights {
                prop_control(ui, "draw_flat", |ui| {
                    ui.checkbox(&mut options.draw_flat, "Draw flat")
                        .on_hover_text(
                            "Draw the heights flat, coloured by height, rather than as a surface \
                         at them",
                        );
                });
                let color = row.profile_color.unwrap_or(egui::Color32::GRAY);
                prop_control(ui, "profile", |ui| {
                    ui.horizontal(|ui| {
                        ui.checkbox(&mut options.profile, "Profile line")
                            .on_hover_text(
                                "In a line subcloud, draw the heights along the line's centre \
                                 as a line in this colour, over the points",
                            );
                        transect::swatch(ui, color, ui.spacing().interact_size.y);
                    });
                });
            }
            if !*heights || options.draw_flat {
                let mut set = options.height.is_some();
                prop_control(ui, "set_height", |ui| {
                    ui.checkbox(&mut set, "Set height").on_hover_text(
                        "Draw it flat at a height of your choosing, rather than just below \
                         the cloud shown",
                    );
                });
                let mut height = options.height.unwrap_or(row.default_height);
                if set {
                    let around = height - 100.0..=height + 100.0;
                    prop_row(ui, "Height (m)", |ui| {
                        ui.add(
                            NumberField::new(&mut height, -1e7..=1e7, "Height (m)")
                                .drag_range(around)
                                .step(1.0)
                                .precision(0.01),
                        )
                    });
                }
                options.height = set.then_some(height);
            }
        }
        _ => {}
    }
}

/// A small text button showing `text`, named `label` for screen readers and
/// UI tests, with `hover` on hover.
fn small_button(ui: &mut egui::Ui, text: &str, label: &str, hover: &str) -> egui::Response {
    let response = ui.add(egui::Button::new(text).small());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, label));
    response.on_hover_text(hover)
}

/// Lays out what `add` adds from the right edge leftwards.
fn right_to_left(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), add);
}

/// Lays out what `add` adds from the left of the space left in a
/// [`right_to_left`] row.
fn rest_left_to_right(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), add);
}

/// A small X that closes the layer `id`, called `name`.
fn close_button(
    ui: &mut egui::Ui,
    theme: &Theme,
    id: LayerId,
    name: &str,
    commands: &mut Vec<Command>,
) {
    let side = ui.spacing().interact_size.y;
    let label = format!("Close {name}");
    if icon_button(ui, theme, side, Icon::Close, &label)
        .on_hover_text(label.as_str())
        .clicked()
    {
        commands.push(Command::CloseLayer(id));
    }
}
