//! The Diagnostics section: how streaming is going, timings and the debug
//! node bounds. Hidden until asked for with
//! [`Command::ToggleDiagnostics`].

use eframe::egui;

use crate::cloud::CloudInfo;
use crate::format::format_count;
use crate::renderer::PointRenderer;

use crate::theme::Theme;

use super::widgets::{
    Fold, folding_section, legend_color, mono, prop_control, stat_grid, stat_row, stat_row_with,
};
use crate::app::clouds::Clouds;
use crate::app::commands::Command;
use crate::app::session::{FAILED_COLOR, FETCHING_COLOR, LOADED_COLOR, QUEUED_COLOR, Session};
use crate::app::settings::DiagnosticsSettings;

/// A folding section, open while `settings.visible`. Opening or closing it
/// asks for [`Command::ToggleDiagnostics`]. The streaming numbers add up
/// both clouds while one is compared; the timings are the primary cloud's.
pub(crate) fn diagnostics_ui(
    ui: &mut egui::Ui,
    theme: &Theme,
    clouds: Clouds<'_>,
    renderer: &PointRenderer,
    settings: &mut DiagnosticsSettings,
    commands: &mut Vec<Command>,
) {
    let visible = settings.visible;
    let fold = Fold::new("diagnostics", "Diagnostics").open(visible);
    let shown = folding_section(ui, theme, fold, |ui| {
        streaming_stats(ui, clouds, renderer);
        timings(ui, &clouds.a.info);
        bounds_ui(ui, settings);
    });
    if shown.header.clicked() {
        commands.push(Command::ToggleDiagnostics);
    }
}

/// The sum of `count` over the open clouds.
fn total(clouds: Clouds<'_>, count: impl Fn(&Session) -> usize) -> usize {
    clouds.all().map(count).sum()
}

fn streaming_stats(ui: &mut egui::Ui, clouds: Clouds<'_>, renderer: &PointRenderer) {
    let selected = total(clouds, |session| session.selection.keys.len());
    let drawn = total(clouds, |session| {
        session
            .selection
            .keys
            .iter()
            .filter(|key| session.is_loaded(renderer, key))
            .count()
    });
    let selected_points: u64 = clouds.all().map(|session| session.selection.points).sum();

    stat_grid(ui, "streaming_stats", |ui| {
        stat_row(
            ui,
            "Points drawn",
            mono(format!(
                "{} of {}",
                format_count(clouds.drawn_points(renderer)),
                format_count(selected_points)
            )),
        )
        .on_hover_text("Points drawn, of those selected for the view");
        stat_row(ui, "Nodes drawn", mono(format!("{drawn} of {selected}")))
            .on_hover_text("Nodes drawn, of those selected for the view");
        stat_row(
            ui,
            "Nodes in file",
            mono(total(clouds, |session| session.octree.node_count()).to_string()),
        );
        stat_row(
            ui,
            "Requested",
            mono(format!(
                "{} ({} downloading)",
                total(clouds, |session| session.requested.len()),
                total(clouds, |session| session.fetching.len())
            )),
        )
        .on_hover_text("Nodes waiting to load, and how many of those are downloading");
        stat_row(
            ui,
            "GPU cache",
            mono(format!(
                "{} in {} nodes",
                format_count(renderer.resident_points()),
                renderer.node_count()
            )),
        )
        .on_hover_text("Points kept on the GPU, and the nodes they're in");

        if let Some(error) = last_error(clouds) {
            let error_color = ui.visuals().error_fg_color;
            stat_row_with(ui, egui::RichText::new("Failed").color(error_color), |ui| {
                let failed = mono(format!(
                    "{} nodes",
                    total(clouds, |session| session.failed.len())
                ));
                ui.horizontal(|ui| ui.add(egui::Label::new(failed).truncate()))
                    .inner
            })
            .on_hover_text("Nodes that failed to load. Retry in the status bar asks again.");
            stat_row_with(
                ui,
                egui::RichText::new("Last error").color(error_color),
                |ui| ui.add(egui::Label::new(error).wrap()),
            );
        }
    });
}

/// Why a node most recently failed, in either cloud.
fn last_error(clouds: Clouds<'_>) -> Option<&str> {
    clouds
        .all()
        .filter_map(|session| session.last_error.as_deref())
        .next()
}

fn timings(ui: &mut egui::Ui, info: &CloudInfo) {
    let [ox, oy, oz] = info.octree_centre;
    stat_grid(ui, "cloud_timings", |ui| {
        stat_row(ui, "Centre", mono(format!("{ox:.2}, {oy:.2}, {oz:.2}")))
            .on_hover_text("The octree's centre: X, Y and Z");
        stat_row(
            ui,
            "Open time",
            mono(format!("{:.2} s", info.open_time.as_secs_f64())),
        );
    });
}

/// The debug node bounds, and their legend.
fn bounds_ui(ui: &mut egui::Ui, settings: &mut DiagnosticsSettings) {
    prop_control(ui, "show_bounds", |ui| {
        ui.checkbox(&mut settings.show_bounds, "Show node bounds")
            .on_hover_text("Draw the octree cube of each node that's wanted or downloading");
    });
    if settings.show_bounds {
        prop_control(ui, "bounds_options", |ui| {
            ui.checkbox(&mut settings.show_loaded_bounds, "Include loaded nodes");
            ui.horizontal_wrapped(|ui| {
                for (label, color) in [
                    ("downloading", FETCHING_COLOR),
                    ("queued", QUEUED_COLOR),
                    ("loaded", LOADED_COLOR),
                    ("failed", FAILED_COLOR),
                ] {
                    ui.colored_label(legend_color(color), format!("■ {label}"));
                }
            });
        });
    }
}
