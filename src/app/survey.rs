//! Survey points over the cloud: the layers added this session, the point
//! selected, and the commands that add a layer and zoom to a point.
//!
//! Layers keep their points in the file's coordinates, so they stay when
//! another cloud is opened, and are put in each cloud's local coordinates
//! as they're drawn. The import dialog is in
//! [`survey_import`](super::survey_import), the markers over the 3D view in
//! [`survey_overlay`](super::survey_overlay) and the table in
//! [`survey_panel`](super::survey_panel).

use std::path::Path;

use eframe::egui;

use crate::survey_points::{self, SurveyLayer, SurveyPoint, Table};

use super::survey_import::{ImportDialog, ImportOutcome};
use super::toasts::Severity;
use super::{Mode, ViewerApp};

/// How much Zoom to shows around a point: half the view's height at it, in
/// metres.
pub(crate) const ZOOM_HALF_HEIGHT: f32 = 5.0;

/// What the file dialog offers.
const FILE_FILTER: (&str, &[&str]) = ("Delimited text (*.csv, *.txt)", &["csv", "txt", "tsv"]);

/// The survey points added this session, and what the panel shows.
#[derive(Debug, Default)]
pub(crate) struct Survey {
    pub(crate) layers: Vec<SurveyLayer>,
    /// The layer the panel shows.
    pub(crate) current: usize,
    pub(crate) selected: Option<PointRef>,
    /// Hidden by [`Command::TogglePointsPanel`](super::commands::Command);
    /// shown again when a layer is added.
    pub(crate) panel_hidden: bool,
    /// The import dialog, while it's open.
    pub(crate) import: Option<ImportDialog>,
    /// Scroll the table to the selected point next frame, as when its
    /// marker is clicked.
    pub(crate) scroll_to_selected: bool,
    /// How tall the panel was last frame, 0 if it wasn't shown, so the
    /// toasts can sit above it.
    pub(crate) panel_height: f32,
}

/// A point in one of the layers: its layer's index and its own in that.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct PointRef {
    pub(crate) layer: usize,
    pub(crate) index: usize,
}

impl Survey {
    pub(crate) fn point(&self, at: PointRef) -> Option<&SurveyPoint> {
        self.layers.get(at.layer)?.points.get(at.index)
    }

    /// Whether the panel shows: once there's a layer, unless hidden.
    pub(crate) fn shows_panel(&self) -> bool {
        !self.layers.is_empty() && !self.panel_hidden
    }

    /// Adds `layer` and shows it in the panel.
    pub(crate) fn add(&mut self, layer: SurveyLayer) {
        self.layers.push(layer);
        self.current = self.layers.len() - 1;
        self.panel_hidden = false;
    }

    /// Removes the layer at `index`, keeping the selection if it was in
    /// another layer.
    pub(crate) fn remove(&mut self, index: usize) {
        if index >= self.layers.len() {
            return;
        }
        self.layers.remove(index);
        self.selected = match self.selected {
            Some(at) if at.layer == index => None,
            Some(at) if at.layer > index => Some(PointRef {
                layer: at.layer - 1,
                ..at
            }),
            other => other,
        };
        if self.current >= index && self.current > 0 {
            self.current -= 1;
        }
    }

    /// Selects `at` and shows its layer in the panel, scrolling the table to
    /// it if `scroll`.
    pub(crate) fn select(&mut self, at: PointRef, scroll: bool) {
        self.selected = Some(at);
        self.current = at.layer;
        self.scroll_to_selected = scroll;
    }
}

impl ViewerApp {
    /// Asks which columns of the CSV file at `path` hold what, in the import
    /// dialog. A file that can't be read is reported in a toast.
    pub(super) fn add_points(&mut self, path: &str) {
        match Table::read(Path::new(path)) {
            Ok(table) => self.survey.import = Some(ImportDialog::new(path, table)),
            Err(error) => self.user_config.messages.push(
                Severity::Error,
                format!("Couldn't add survey points: {error}"),
            ),
        }
    }

    /// Points the Explore camera at the survey point `at` from where it
    /// looks now, close enough to see the cloud a few metres around, and
    /// selects it.
    pub(super) fn zoom_to_point(&mut self, at: PointRef) {
        let (Some(session), Some(point)) = (self.layers.current_session(), self.survey.point(at))
        else {
            return;
        };
        let target = survey_points::to_local(point, session.info.origin);
        self.mode = Mode::Explore;
        self.tool.cancel();
        // Not `frame_sphere`, which would turn the clip planes down to the
        // few metres around the point and cut off the cloud beyond.
        self.camera.target = target;
        self.camera.set_half_height(ZOOM_HALF_HEIGHT);
        self.survey.select(at, true);
    }

    /// Draws the import dialog, if it's open, adding the layer it makes.
    pub(super) fn survey_import_ui(&mut self, ctx: &egui::Context) {
        let Some(dialog) = &mut self.survey.import else {
            return;
        };
        match dialog.show(ctx, &self.theme) {
            None => {}
            Some(ImportOutcome::Cancel) => self.survey.import = None,
            Some(ImportOutcome::Add(layer)) => {
                if layer.skipped > 0 {
                    let rows = if layer.skipped == 1 { "row" } else { "rows" };
                    self.user_config.messages.push(
                        Severity::Info,
                        format!(
                            "Skipped {} {rows} of {} whose X, Y or Z isn't a number",
                            layer.skipped, layer.name
                        ),
                    );
                }
                self.survey.add(layer);
                self.survey.import = None;
            }
        }
    }
}

/// Asks for a CSV file of survey points, blocking until the dialog closes.
pub(crate) fn pick_points_file() -> Option<String> {
    let (name, extensions) = FILE_FILTER;
    rfd::FileDialog::new()
        .add_filter(name, extensions)
        .add_filter("All files", &["*"])
        .pick_file()
        .map(|path| path.display().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layer(name: &str) -> SurveyLayer {
        let point = SurveyPoint {
            id: "p".to_owned(),
            position: [0.0; 3],
            visible: true,
        };
        SurveyLayer::new(name, vec![point.clone(), point], 0)
    }

    #[test]
    fn panel_should_show_once_a_layer_is_added() {
        let mut survey = Survey::default();
        assert!(!survey.shows_panel());
        survey.panel_hidden = true;
        survey.add(layer("a"));
        assert!(survey.shows_panel(), "adding a layer shows it");
        assert_eq!(survey.current, 0);
    }

    #[test]
    fn remove_should_keep_a_selection_in_a_later_layer() {
        let mut survey = Survey::default();
        for name in ["a", "b", "c"] {
            survey.add(layer(name));
        }
        survey.select(PointRef { layer: 2, index: 1 }, false);
        survey.remove(0);
        assert_eq!(survey.selected, Some(PointRef { layer: 1, index: 1 }));
        assert_eq!(survey.current, 1);
        survey.remove(1);
        assert_eq!(survey.selected, None);
        assert_eq!(survey.current, 0);
        assert_eq!(survey.layers[0].name, "b");
    }
}
