//! The Projection section, with the grid drawn in orthographic views. The
//! views from each side, and Reset, are on the 3D view's gizmo, in the
//! command palette and on shortcuts.

use eframe::egui;

use crate::camera::{OrbitCamera, Projection};
use crate::config::ranges;

use super::widgets::{NumberField, prop_control, prop_row, segmented};
use crate::app::commands::Command;
use crate::app::settings::GridSettings;

/// What the grid is, for its checkbox's tooltip.
const GRID_HINT: &str = "In orthographic views, draw a grid behind the points as a scale: \
    light lines every Minor metres and slightly stronger ones every Major metres, on whole \
    metres of the file's coordinates. In top and side views it faces you; in a tilted view it \
    lies flat at the height of the point you orbit around. Lines too close together to see \
    fade out as you zoom out.";

/// The Projection section's contents, for `camera`, the 3D view's, and the
/// grid's controls while it's orthographic. Picking a projection, and
/// turning the grid on or off, ask for a command.
pub(crate) fn view_ui(
    ui: &mut egui::Ui,
    camera: &mut OrbitCamera,
    grid: &mut GridSettings,
    commands: &mut Vec<Command>,
) {
    let options = [
        (Projection::Perspective, "Perspective"),
        (Projection::Orthographic, "Orthographic"),
    ];
    // No row label: the section's header already says Projection.
    prop_control(ui, "projection", |ui| {
        let shown = options.map(|(projection, label)| (label, camera.projection() == projection));
        // A click on the option already selected still counts: the camera
        // needs to hear the user chose it.
        if let Some(index) = segmented(ui, &shown) {
            commands.push(Command::SetProjection(options[index].0));
        }
    });
    prop_control(ui, "auto_orthographic", |ui| {
        ui.checkbox(&mut camera.auto_orthographic, "Orthographic for axis views")
            .on_hover_text(
                "Snapping to top, front, etc. switches to orthographic; \
                 orbiting away switches back to perspective.",
            );
    });
    // Only drawn in orthographic, so only there to change.
    if camera.projection() == Projection::Orthographic {
        grid_ui(ui, grid, commands);
    }
}

/// The grid's controls: whether it's drawn, then its spacings and strength
/// while it is. The checkbox asks for a command; the rest change `grid`.
pub(crate) fn grid_ui(ui: &mut egui::Ui, grid: &mut GridSettings, commands: &mut Vec<Command>) {
    let mut enabled = grid.enabled;
    let checkbox = prop_control(ui, "grid_enabled", |ui| {
        ui.checkbox(&mut enabled, "Grid").on_hover_text(GRID_HINT)
    });
    if checkbox.changed() {
        commands.push(Command::ToggleGrid);
    }
    if !grid.enabled {
        return;
    }
    for (value, name, hint) in [
        (
            &mut grid.minor,
            "Minor (m)",
            "Metres between the light lines",
        ),
        (
            &mut grid.major,
            "Major (m)",
            "Metres between the slightly stronger lines",
        ),
    ] {
        prop_row(ui, name, |ui| {
            ui.add(
                NumberField::new(value, ranges::GRID_SPACING, name)
                    .step(0.1)
                    .precision(0.01)
                    .logarithmic(),
            )
        })
        .on_hover_text(hint);
    }
    prop_row(ui, "Line strength", |ui| {
        ui.add(
            NumberField::new(&mut grid.strength, ranges::GRID_STRENGTH, "Line strength")
                .step(0.1)
                .precision(0.01),
        )
    })
    .on_hover_text("How strongly the grid's lines are drawn");
}
