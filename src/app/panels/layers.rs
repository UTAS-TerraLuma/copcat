//! The Layers section: the primary cloud and the one compared with it, each
//! shown or hidden, and the comparison cloud while it opens or if it
//! failed to.

use eframe::egui;

use crate::cloud::{CloudInfo, CloudSlot, PerCloud};
use crate::format::{file_name, format_count};
use crate::theme::Theme;

use super::status::spinner;
use crate::app::commands::Command;
use crate::app::tool_strip::{Icon, icon_button};

/// Where the comparison cloud is up to, as the Layers section shows it.
pub(crate) enum Comparison<'a> {
    Opening { source: &'a str },
    Open(&'a CloudInfo),
    Failed { source: &'a str, error: &'a str },
}

/// One row per cloud: a checkbox that shows or hides it, its file name
/// (the full source on hover) and how many points it has. The comparison
/// cloud's row has a button that closes it. Pushes what's asked for to
/// `commands`.
pub(crate) fn layers_ui(
    ui: &mut egui::Ui,
    theme: &Theme,
    primary: &CloudInfo,
    comparison: &Comparison<'_>,
    visible: PerCloud<bool>,
    commands: &mut Vec<Command>,
) {
    layer_row(ui, theme, CloudSlot::A, visible.a, primary, commands);
    match *comparison {
        Comparison::Open(info) => layer_row(ui, theme, CloudSlot::B, visible.b, info, commands),
        Comparison::Opening { source } => {
            ui.horizontal(|ui| {
                spinner(ui, theme, theme.fonts.body_size);
                right_to_left(ui, |ui| {
                    close_button(ui, theme, commands);
                    rest_left_to_right(ui, |ui| {
                        let opening = format!("Opening {}", file_name(source));
                        ui.add(egui::Label::new(opening).truncate())
                            .on_hover_text(source);
                    });
                });
            });
        }
        Comparison::Failed { source, error } => {
            ui.horizontal(|ui| {
                ui.label(CloudSlot::B.label());
                right_to_left(ui, |ui| {
                    close_button(ui, theme, commands);
                    rest_left_to_right(ui, |ui| {
                        let failed = format!("Failed to open {}", file_name(source));
                        ui.add(egui::Label::new(failed).truncate())
                            .on_hover_text(source);
                    });
                });
            });
            ui.add(egui::Label::new(egui::RichText::new(error).color(theme.colors.error)).wrap());
        }
    }
}

/// The row for the open cloud in `slot`, described by `info`.
fn layer_row(
    ui: &mut egui::Ui,
    theme: &Theme,
    slot: CloudSlot,
    visible: bool,
    info: &CloudInfo,
    commands: &mut Vec<Command>,
) {
    ui.horizontal(|ui| {
        let mut shown = visible;
        let toggle = Command::ToggleLayer(slot);
        if ui
            .checkbox(&mut shown, slot.label())
            .on_hover_text(toggle.title())
            .changed()
        {
            commands.push(toggle);
        }
        right_to_left(ui, |ui| {
            if slot == CloudSlot::B {
                close_button(ui, theme, commands);
            } else {
                // Where B's close button is, so the counts line up.
                let side = ui.spacing().interact_size.y;
                ui.allocate_exact_size(egui::Vec2::splat(side), egui::Sense::hover());
            }
            ui.label(egui::RichText::new(format_count(info.total_points)).weak())
                .on_hover_text("Points in the file");
            rest_left_to_right(ui, |ui| {
                ui.add(egui::Label::new(file_name(&info.source)).truncate())
                    .on_hover_text(&info.source);
            });
        });
    });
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

/// A small X that closes the comparison cloud.
fn close_button(ui: &mut egui::Ui, theme: &Theme, commands: &mut Vec<Command>) {
    let close = Command::CloseComparison;
    let side = ui.spacing().interact_size.y;
    if icon_button(ui, theme, side, Icon::Close, close.title())
        .on_hover_text(close.title())
        .clicked()
    {
        commands.push(close);
    }
}
