//! The survey points panel, docked along the foot of the main area: the
//! current layer's settings, and a table of its points to show, hide,
//! select and zoom to. The table only lays out the rows in view, so it
//! stays smooth with thousands of points.

use std::ops::RangeInclusive;

use eframe::egui::{self, Align, Layout, Sense};

use crate::theme::Theme;

use super::commands::Command;
use super::panels::{NumberField, choice_combo};
use super::survey::{PointRef, Survey};

/// The markers' diameters the size field allows, in logical pixels.
const MARKER_SIZES: RangeInclusive<f32> = 2.0..=40.0;
/// The table's columns' widths, in points: the visible tick, each
/// coordinate and the Zoom to button. The ID takes the rest.
const TICK_WIDTH: f32 = 28.0;
const NUMBER_WIDTH: f32 = 120.0;
const ZOOM_WIDTH: f32 = 72.0;
/// The ID column's narrowest.
const MIN_ID_WIDTH: f32 = 80.0;
/// The gap between a right-aligned cell and the next column, in points.
const CELL_GAP: f32 = 10.0;

/// Draws the panel, if there's a layer and it isn't hidden. Returns its
/// height, gaps included, or 0 when it isn't shown. `can_zoom` says whether
/// Zoom to can run (a cloud is open); the buttons push
/// [`Command::ZoomToPoint`] to `commands`.
pub(crate) fn survey_panel(
    ui: &mut egui::Ui,
    theme: &Theme,
    survey: &mut Survey,
    can_zoom: bool,
    commands: &mut Vec<Command>,
) -> f32 {
    if !survey.shows_panel() {
        return 0.0;
    }
    survey.current = survey.current.min(survey.layers.len() - 1);
    let response = egui::Panel::bottom("survey_points")
        .frame(theme.panel_frame())
        .show_separator_line(false)
        .resizable(true)
        .default_size(250.0)
        .min_size(120.0)
        .show(ui, |ui| {
            let remove = layer_controls(ui, survey);
            ui.add_space(theme.spacing.box_padding);
            point_table(ui, theme, survey, can_zoom, commands);
            if remove {
                survey.remove(survey.current);
            }
        });
    response.response.rect.height()
}

/// The panel's header: its title, the layer and how it's drawn. Returns
/// whether Remove layer was clicked.
fn layer_controls(ui: &mut egui::Ui, survey: &mut Survey) -> bool {
    let mut remove = false;
    let layer_names: Vec<String> = survey.layers.iter().map(|l| l.name.clone()).collect();
    let current = &mut survey.current;
    // The title, the layer and its count on one line...
    ui.horizontal(|ui| {
        ui.heading("Survey points");
        if layer_names.len() > 1 {
            let label = ui.label("Layer");
            ui.allocate_ui(egui::vec2(180.0, ui.spacing().interact_size.y), |ui| {
                choice_combo(ui, "survey_layer", layer_names[*current].as_str(), |ui| {
                    for (index, name) in layer_names.iter().enumerate() {
                        let option = egui::Button::selectable(*current == index, name);
                        if ui.add(option).clicked() {
                            *current = index;
                        }
                    }
                })
                .labelled_by(label.id)
            });
        } else {
            ui.strong(&layer_names[0]);
        }
        let layer = &survey.layers[*current];
        let points = layer.points.len();
        let hidden = layer.points.iter().filter(|point| !point.visible).count();
        let mut count = format!("{points} point{}", if points == 1 { "" } else { "s" });
        if hidden > 0 {
            count += &format!(", {hidden} hidden");
        }
        if layer.skipped > 0 {
            let rows = if layer.skipped == 1 { "row" } else { "rows" };
            count += &format!(", {} {rows} skipped", layer.skipped);
        }
        ui.weak(count)
            .on_hover_text("Rows are skipped when their X, Y or Z isn't a number");
    });
    // ...and how it's drawn on the next.
    let layer = &mut survey.layers[*current];
    ui.horizontal_wrapped(|ui| {
        let label = ui.label("Colour");
        ui.color_edit_button_srgb(&mut layer.color)
            .labelled_by(label.id)
            .on_hover_text("The markers' colour");
        let label = ui.label("Marker size");
        ui.allocate_ui(egui::vec2(96.0, ui.spacing().interact_size.y), |ui| {
            ui.add(
                NumberField::new(&mut layer.marker_size, MARKER_SIZES, "Marker size")
                    .step(1.0)
                    .precision(0.5),
            )
            .labelled_by(label.id)
            .on_hover_text("The markers' diameter, in pixels");
        });
        ui.checkbox(&mut layer.show_labels, "Show labels")
            .on_hover_text("Each marker's ID beside it");
        ui.checkbox(&mut layer.draw_on_top, "Draw on top")
            .on_hover_text(
                "Draw the markers over the cloud. Off, the cloud hides markers it's in front of",
            );
        ui.checkbox(&mut layer.visible, "Visible")
            .on_hover_text("Draw this layer's markers");

        ui.separator();
        if ui.button("Show all").clicked() {
            layer
                .points
                .iter_mut()
                .for_each(|point| point.visible = true);
        }
        if ui.button("Hide all").clicked() {
            layer
                .points
                .iter_mut()
                .for_each(|point| point.visible = false);
        }
        remove = ui
            .button("Remove layer")
            .on_hover_text("Take these points off the view")
            .clicked();
    });
    remove
}

/// The current layer's points, a row each: whether it's drawn, its ID and
/// coordinates, and Zoom to. A click selects a row; a double-click zooms to
/// it.
fn point_table(
    ui: &mut egui::Ui,
    theme: &Theme,
    survey: &mut Survey,
    can_zoom: bool,
    commands: &mut Vec<Command>,
) {
    let layer_index = survey.current;
    let row_height = ui.spacing().interact_size.y;
    let width = ui.available_width();
    let id_width = (width - TICK_WIDTH - 3.0 * NUMBER_WIDTH - ZOOM_WIDTH).max(MIN_ID_WIDTH);
    let widths = [
        TICK_WIDTH,
        id_width,
        NUMBER_WIDTH,
        NUMBER_WIDTH,
        NUMBER_WIDTH,
        ZOOM_WIDTH,
    ];

    // The header, lined up with the rows.
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, row_height), Sense::hover());
    let mut header = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(rect)
            .layout(Layout::left_to_right(Align::Center)),
    );
    // The cells are exactly their widths, edge to edge.
    header.spacing_mut().item_spacing.x = 0.0;
    let titles = ["", "ID", "Easting", "Northing", "Height", ""];
    for (column, (title, width)) in titles.into_iter().zip(widths).enumerate() {
        let align = if (2..=4).contains(&column) {
            Align::Max
        } else {
            Align::Min
        };
        cell(&mut header, width, align, |ui| {
            ui.label(egui::RichText::new(title).weak());
        });
    }

    let spacing = ui.spacing().item_spacing.y;
    let mut scroll = egui::ScrollArea::vertical()
        .id_salt(("survey_table", layer_index))
        .auto_shrink([false, false]);
    if survey.scroll_to_selected {
        survey.scroll_to_selected = false;
        if let Some(selected) = survey.selected.filter(|at| at.layer == layer_index) {
            // In the middle of the table, as far as it can be.
            let top = selected.index as f32 * (row_height + spacing);
            let offset = top - (ui.available_height() - row_height) / 2.0;
            scroll = scroll.vertical_scroll_offset(offset.max(0.0));
        }
    }
    let selected = survey.selected;
    let layer = &mut survey.layers[layer_index];
    let mut clicked = None;
    let count = layer.points.len();
    scroll.show_rows(ui, row_height, count, |ui, rows| {
        for index in rows {
            let point = &mut layer.points[index];
            let at = PointRef {
                layer: layer_index,
                index,
            };
            let is_selected = selected == Some(at);
            // The row first, so the tick and the button over it get their
            // own clicks.
            let (rect, row) = ui.allocate_exact_size(egui::vec2(width, row_height), Sense::click());
            row.widget_info(|| {
                egui::WidgetInfo::selected(
                    egui::WidgetType::SelectableLabel,
                    true,
                    is_selected,
                    &point.id,
                )
            });
            if is_selected {
                ui.painter().rect_filled(
                    rect,
                    theme.shape.widget_radius,
                    theme.colors.active.gamma_multiply(0.35),
                );
            } else if row.hovered() {
                ui.painter()
                    .rect_filled(rect, theme.shape.widget_radius, theme.colors.hover);
            }
            if row.double_clicked() && can_zoom {
                commands.push(Command::ZoomToPoint(at));
            } else if row.clicked() {
                clicked = Some(at);
            }

            let mut cells = ui.new_child(
                egui::UiBuilder::new()
                    .id_salt(("survey_row", index))
                    .max_rect(rect)
                    .layout(Layout::left_to_right(Align::Center)),
            );
            cells.spacing_mut().item_spacing.x = 0.0;
            let id = point.id.clone();
            cell(&mut cells, widths[0], Align::Center, |ui| {
                let tick = ui.add(egui::Checkbox::without_text(&mut point.visible));
                // Named for the point, as every row has one.
                tick.widget_info(|| {
                    egui::WidgetInfo::selected(
                        egui::WidgetType::Checkbox,
                        true,
                        point.visible,
                        format!("Show {id}"),
                    )
                });
                tick.on_hover_text("Draw this point");
            });
            // Painted, not a label: the row itself is named by the ID.
            cell(&mut cells, widths[1], Align::Min, |ui| {
                let (rect, _) = ui.allocate_exact_size(ui.available_size(), Sense::hover());
                let font = egui::TextStyle::Body.resolve(ui.style());
                let color = ui.visuals().text_color();
                ui.painter().with_clip_rect(rect).text(
                    rect.left_center(),
                    egui::Align2::LEFT_CENTER,
                    &id,
                    font,
                    color,
                );
            });
            for (column, value) in point.position.into_iter().enumerate() {
                cell(&mut cells, widths[2 + column], Align::Max, |ui| {
                    let text = egui::RichText::new(format!("{value:.3}")).monospace();
                    ui.add(egui::Label::new(text).selectable(false));
                });
            }
            cell(&mut cells, widths[5], Align::Max, |ui| {
                let zoom = ui.add_enabled(can_zoom, egui::Button::new("Zoom to"));
                // Named for the point, as every row has one.
                zoom.widget_info(|| {
                    egui::WidgetInfo::labeled(
                        egui::WidgetType::Button,
                        can_zoom,
                        format!("Zoom to {id}"),
                    )
                });
                if zoom
                    .on_hover_text("Look closely at this point in Explore mode")
                    .on_disabled_hover_text("Open a cloud to zoom to its points")
                    .clicked()
                {
                    commands.push(Command::ZoomToPoint(at));
                }
            });
        }
    });
    if let Some(at) = clicked {
        survey.select(at, false);
    }
}

/// A cell `width` wide filling the row's height, its contents aligned
/// `align` across it.
fn cell(ui: &mut egui::Ui, width: f32, align: Align, add_contents: impl FnOnce(&mut egui::Ui)) {
    let size = egui::vec2(width, ui.available_height());
    let layout = match align {
        Align::Max => Layout::right_to_left(Align::Center),
        Align::Center => Layout::centered_and_justified(egui::Direction::LeftToRight),
        Align::Min => Layout::left_to_right(Align::Center),
    };
    ui.allocate_ui_with_layout(size, layout, |ui| {
        ui.set_min_size(size);
        // A little in from the next column.
        if align == Align::Max {
            ui.add_space(CELL_GAP);
        }
        add_contents(ui);
    });
}
