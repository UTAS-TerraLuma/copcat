//! The viewer window: the app's state machine, the per-frame layout and the
//! command dispatcher.
//!
//! The pieces live in submodules:
//! - [`commands`]: every [`Command`] the user can give, with ids, titles and
//!   shortcuts, and the [`Keymap`](commands::Keymap).
//! - [`settings`]: what the user can tweak, as plain data.
//! - [`session`]: an open cloud, its loader and per-frame LOD.
//! - [`layers`]: the open layers (clouds and rasters), which cloud is shown
//!   or which two are compared, and opening, switching and closing them.
//! - [`rasters`]: raster layers, their tiles streaming in, and the view of
//!   rasters with no cloud.
//! - [`clouds`]: the clouds drawn (the one shown, or the two compared),
//!   together.
//! - [`scene`]: drawing the 3D views, Explore mode's included.
//! - [`camera_input`]: mouse control of a 3D view's camera, about the point
//!   under the pointer; [`hover`], picking that point and its hover card.
//! - [`subcloud_mode`]: Subcloud mode's map panel and 3D view.
//! - [`subcloud_tool`]: drawing a subcloud on the explore view.
//! - [`measure_tool`]: measuring distances and heights over either mode's
//!   3D view, and the Measurements section.
//! - [`transect`]: height rasters' profile lines along a line subcloud.
//! - [`export_ui`]: the Save image section and its job.
//! - [`open_ui`]: the menu bar (File, Open and View), and opening a file.
//! - [`settings_window`]: the Settings window: the theme, the default
//!   rendering settings and the settings files.
//! - [`tool_strip`]: the tools floating over the 3D view, and icon buttons.
//! - [`connectors`]: data sources (STAC catalogs) to browse to
//!   clouds in, and [`feed`], their listings fetched in the background.
//! - [`palette`]: the command palette (Ctrl+P) and quick open (Ctrl+O).
//! - [`panels`]: the settings panel's sections and the status bar.
//! - [`user_config`]: the settings files applied, and the settings commands.
//! - [`toasts`]: messages floating above the status bar.
//! - [`survey`]: survey points over the cloud, read from CSV files: the
//!   layers and the selected point; [`survey_import`], the dialog choosing
//!   a file's columns; [`survey_overlay`], their markers over the 3D view;
//!   and [`survey_panel`], the table of them along the foot of the window.

mod camera_input;
mod clouds;
mod commands;
mod connectors;
mod export_ui;
mod feed;
mod hover;
mod layers;
mod measure_tool;
mod open_ui;
mod palette;
mod panels;
mod rasters;
mod scene;
mod session;
mod settings;
mod settings_window;
mod subcloud_mode;
mod subcloud_tool;
mod survey;
mod survey_import;
mod survey_overlay;
mod survey_panel;
mod thumbnails;
mod toasts;
mod tool_strip;
pub(crate) mod transect;
mod user_config;

use std::mem;

use eframe::egui;

use crate::cache::{self, Caches};
use crate::camera::OrbitCamera;
use crate::cloud::{CloudSlot, LayerId, PerCloud};
use crate::config::Locations;
use crate::dimensions::{ScalarDimension, ValueRange};
use crate::heights::{HeightKind, HeightSettings};
use crate::lod::{self, Octree};
use crate::renderer::{DimensionStyle, PointRenderer};
use crate::subcloud::{self, Footprint, Subcloud};
use crate::theme::Theme;

use clouds::Clouds;
use commands::{Command, Keymap};
use connectors::ConnectorHub;
use export_ui::{ExportContext, ExportJob, ImageExport, export_ui};
use layers::{CloudState, Layers};
use measure_tool::{MeasureTool, measurements_ui};
use palette::{Palette, PaletteMode};
use panels::{
    CloudFacts, FILTERS_HINT, Fold, HeightsAction, LayersView, cloud_summary, diagnostics_ui,
    filters_ui, folding_section, heights_ui, layers_ui, prop_control, raster_rows_ui, rendering_ui,
    save_defaults_button, section, spinner, status_bar, view_ui,
};
use scene::{Scene, Viewports, explore_view};
use settings::Settings;
use subcloud_mode::{Reframe, SubcloudMode};
use subcloud_tool::SubcloudTool;
use survey::Survey;
use survey_panel::survey_panel;
use user_config::UserConfig;

pub struct ViewerApp {
    /// The open clouds, which is shown (or which two are compared), and the
    /// frame every view is in.
    layers: Layers,
    renderer: PointRenderer,
    viewports: Viewports,
    /// The Explore mode camera.
    camera: OrbitCamera,
    settings: Settings,
    mode: Mode,
    /// Kept while in Explore mode, so switching back returns to the same
    /// subcloud. Created when the first subcloud is drawn on a cloud.
    subcloud: Option<SubcloudMode>,
    /// The subcloud tool picked in Explore mode, if any.
    tool: SubcloudTool,
    /// The measure tool, and the measurements made, in either mode.
    measure: MeasureTool,
    export: ImageExport,
    /// Where the heights of clouds opened from now on are read from: as the
    /// command line said, or as the last Reload in the Z position section.
    heights: HeightSettings,
    /// Where the current cloud's heights are read from, as edited in the Z
    /// position section until Reload applies it.
    heights_draft: HeightSettings,
    /// The UI's colours, fonts and spacing, as applied to the egui context.
    theme: Theme,
    /// Which shortcut runs which command.
    keymap: Keymap,
    /// The settings files, and problems found in them.
    user_config: UserConfig,
    /// Commands asked for this frame, by buttons and shortcuts. They run
    /// together once the frame is laid out, when the 3D view's size is known.
    pending: Vec<Command>,
    /// The command palette, and the sources opened this session.
    palette: Palette,
    /// Makes the data sources' listings, and keeps them for the session.
    connector_hub: ConnectorHub,
    /// The data sources, as of the last time the settings were read.
    sources: Vec<connectors::DataSource>,
    /// Whether the Settings window is showing. Closed by its X.
    settings_window_open: bool,
    /// The 3D view's size in physical pixels, as of the last frame with a
    /// cloud open.
    view_size_px: [u32; 2],
    /// Survey points added from CSV files, kept when another cloud opens.
    survey: Survey,
    /// The dimension being coloured by, if any, and its range.
    dimension: DimensionState,
}

/// What colouring by a dimension needs, worked out once a frame.
#[derive(Default)]
pub(crate) struct DimensionState {
    /// What the views draw: `None` unless colouring by a dimension.
    pub(crate) style: Option<DimensionStyle>,
    /// The range estimated from the values loaded, and their extent.
    pub(crate) values: Option<ValueRange>,
    /// What `values` was estimated from: the dimension, and each shown
    /// cloud and the version of its sample.
    estimated_from: Option<(ScalarDimension, SampleVersions)>,
}

/// Each shown cloud of A and B, and the version of its dimension sample.
type SampleVersions = PerCloud<Option<(LayerId, u64)>>;

/// What the main area shows. Switched from the command palette, by drawing a
/// subcloud, or by closing it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Mode {
    /// The whole cloud in one 3D view.
    Explore,
    /// A subcloud drawn in Explore mode: a map to edit its line, circle or
    /// square on, and a 3D view of just the points above it.
    Subcloud,
}

impl ViewerApp {
    /// `sources` start opening immediately, the first shown and the others
    /// opened beside it, and `compare_source` is compared with the first.
    /// Settings are read from the files at `config_locations`, or none if
    /// `None`.
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        sources: Vec<String>,
        compare_source: Option<String>,
        heights: HeightSettings,
        config_locations: Option<Locations>,
    ) -> Result<Self, &'static str> {
        let render_state = cc
            .wgpu_render_state
            .as_ref()
            .ok_or("the wgpu renderer is not available")?;
        #[cfg(windows)]
        crate::windows_dpi::defer_dpi_changes_while_dragging(cc);
        let renderer = PointRenderer::new(render_state);
        let theme = Theme::default();
        theme.apply(&cc.egui_ctx);
        let viewports = Viewports {
            main: renderer.create_viewport(),
            map: renderer.create_viewport(),
        };
        // Kept beside the settings, so a viewer without settings (tests)
        // keeps nothing on disk.
        let caches = config_locations
            .as_ref()
            .and_then(|locations| locations.user_dir.as_deref())
            .map(|dir| Caches::in_config_dir(dir, cache::system_clock()));
        let mut palette = Palette::default();
        palette.set_thumbnail_cache(caches.as_ref().map(|caches| caches.thumbnails.clone()));
        let mut app = Self {
            layers: Layers::default(),
            renderer,
            viewports,
            mode: Mode::Explore,
            subcloud: None,
            tool: SubcloudTool::default(),
            measure: MeasureTool::default(),
            camera: OrbitCamera::default(),
            settings: Settings::default(),
            export: ImageExport::default(),
            heights_draft: heights.clone(),
            heights,
            theme,
            keymap: Keymap::default(),
            user_config: UserConfig::new(config_locations),
            pending: Vec::new(),
            palette,
            connector_hub: ConnectorHub::new(cc.egui_ctx.clone(), caches, cache::system_clock()),
            sources: Vec::new(),
            settings_window_open: false,
            view_size_px: [1, 1],
            survey: Survey::default(),
            dimension: DimensionState::default(),
        };
        app.load_user_config(&cc.egui_ctx);
        // Rasters are drawn with whichever cloud is shown: the first cloud,
        // wherever the rasters are in the list.
        let (rasters, clouds): (Vec<String>, Vec<String>) = sources
            .iter()
            .filter_map(|source| open_ui::clean_source(source))
            .partition(|source| rasters::is_raster_source(source));
        for raster in rasters {
            app.open_raster(raster);
        }
        let mut sources = clouds.into_iter();
        if let Some(first) = sources.next() {
            app.open_source(first);
            app.open_in_background(sources);
            if let Some(compare) = compare_source.as_deref().and_then(open_ui::clean_source) {
                app.compare_with_source(compare);
            }
        }
        Ok(app)
    }

    /// The profile lines drawn in the subcloud view, for tests.
    pub(crate) fn transect_profiles(&self) -> Vec<transect::ProfileReport> {
        self.subcloud
            .as_ref()
            .map(|mode| mode.profiles.report())
            .unwrap_or_default()
    }

    /// The clouds drawn, once the current one is open.
    pub(crate) fn clouds(&self) -> Option<Clouds<'_>> {
        self.layers.clouds()
    }

    /// Applies whatever the loader threads have sent since the last frame.
    fn poll_loader(&mut self, ctx: &egui::Context) {
        self.poll_layers(ctx);
        self.poll_rasters(ctx);
        // The shown heights' range grows as nodes arrive.
        if let Some(clouds) = self.clouds() {
            let (min, max) = clouds.bounds();
            self.renderer.set_z_range([min.z, max.z]);
        }
        self.update_dimension();
    }

    /// Decodes the dimension being coloured by, if any, into the nodes of
    /// the clouds that have it (and nothing into the others'), as well as
    /// the dimensions filtered by, and works out the colouring's range: as
    /// set, or from the values loaded so far.
    fn update_dimension(&mut self) {
        // Filters set for clouds since closed, of dimensions none of those
        // open has, would do nothing but take up a place.
        if let Some(clouds) = self.clouds() {
            let filterable = clouds.filterable();
            self.settings
                .view
                .filters
                .retain(|filter| filterable.contains(&filter.dimension));
        }
        let wanted = self
            .clouds()
            .and_then(|clouds| clouds.dimension(&self.settings.view));
        if let Some(mut clouds) = self.layers.clouds_mut() {
            clouds.decode(wanted.as_ref(), &self.settings.view.filters);
        }
        let (Some(dimension), Some(clouds)) = (wanted, self.clouds()) else {
            self.dimension = DimensionState::default();
            return;
        };
        let estimated_from = Some((dimension.clone(), clouds.dimension_samples_version()));
        if self.dimension.estimated_from != estimated_from {
            self.dimension.values = clouds.dimension_range(&dimension);
            self.dimension.estimated_from = estimated_from;
        }
        let range = self
            .settings
            .view
            .dimension_range
            .or(self.dimension.values.map(|values| values.auto))
            // Nothing loaded yet: every node is drawn grey until it is.
            .unwrap_or([0.0, 1.0]);
        self.dimension.style = Some(DimensionStyle { dimension, range });
    }
    /// Keeps the subcloud map's bounds on the clouds shown.
    fn fit_map_to_clouds(&mut self) {
        let Some(bounds) = self.clouds().map(|clouds| clouds.bounds()) else {
            return;
        };
        if let Some(subcloud_mode) = &mut self.subcloud {
            subcloud_mode.map.set_bounds(bounds);
        }
    }

    /// The 3D view's camera: Subcloud mode's while it's showing, else
    /// Explore's.
    fn active_camera(&mut self) -> &mut OrbitCamera {
        match (self.mode, &mut self.subcloud) {
            (Mode::Subcloud, Some(subcloud_mode)) => &mut subcloud_mode.camera,
            _ => &mut self.camera,
        }
    }

    /// Whether `command` can do anything right now. A command palette can
    /// grey out the rest.
    pub(crate) fn can_run(&self, command: &Command) -> bool {
        let is_open = self.layers.current_session().is_some();
        let comparing = self.layers.compared().is_some();
        let several = self.layers.open_count() > 1;
        match command {
            Command::OpenSource(_)
            | Command::OpenFileDialog
            | Command::OpenUrlDialog
            | Command::BrowseSources
            | Command::ToggleDiagnostics
            | Command::Settings(_)
            | Command::PreviewTheme(_)
            | Command::SetTheme(_)
            | Command::ShowCommands
            | Command::QuickOpen
            | Command::Connector(_)
            // Settings, which the settings window sets as defaults with no
            // cloud open.
            | Command::ToggleEdl
            | Command::ToggleGrid
            | Command::ToggleHoverInfo
            | Command::SetColorMode(_)
            // Survey points are kept in the file's coordinates, so can be
            // added before a cloud is open.
            | Command::AddPointsDialog
            | Command::AddPointsFromPath
            | Command::AddPoints(_) => true,
            Command::TogglePointsPanel => !self.survey.layers.is_empty(),
            Command::ClearFilters => !self.settings.view.filters.is_empty(),
            Command::ZoomToPoint(at) => is_open && self.survey.point(*at).is_some(),
            Command::SaveImage => {
                !self.export.is_busy()
                    && self
                        .clouds()
                        .is_some_and(|clouds| clouds.shown().next().is_some())
            }
            Command::CompareSource(_) | Command::CompareWithFile | Command::CompareWithUrl => {
                is_open
            }
            Command::CloseComparison => comparing,
            Command::ToggleLayer(CloudSlot::A) => is_open,
            Command::ToggleLayer(CloudSlot::B) => self.clouds().is_some_and(|c| c.b.is_some()),
            Command::ShowLayer(id) => self.layers.session(*id).is_some(),
            Command::NextLayer | Command::PreviousLayer | Command::PickLayer => {
                is_open && several
            }
            Command::CloseLayer(id) => self.layers.get(*id).is_some(),
            Command::ToggleRasters => self.layers.has_rasters(),
            Command::ToggleProfileLines => self.has_height_rasters(),
            Command::CloseCurrentLayer => self.layers.current().is_some(),
            Command::ComparePair(pair) => {
                pair.a != pair.b
                    && self.layers.session(pair.a).is_some()
                    && self.layers.get(pair.b).is_some()
            }
            Command::PickComparison => is_open && several,
            // The command line always draws A, and B only with it.
            Command::CopyCommandLine => is_open && self.layers.visible.a,
            // There's nothing to return to until a subcloud has been drawn.
            Command::SetMode(Mode::Subcloud) => is_open && self.subcloud.is_some(),
            Command::CancelSubcloudTool => self.tool.is_active(),
            Command::CloseSubcloud => self.subcloud.is_some(),
            // On, it can always be put down.
            Command::MeasureTool => is_open || self.measure.is_on(),
            Command::ClearMeasurements => !self.measure.measurements.is_empty(),
            Command::SetMode(Mode::Explore) | Command::SubcloudTool(_) => is_open,
            // Rasters alone are seen in a 3D view too.
            Command::SetView(_)
            | Command::SetProjection(_)
            | Command::ToggleProjection
            | Command::ResetView => is_open || self.rasters_alone(),
            Command::RetryFailedNodes => self
                .layers
                .sessions()
                .any(|session| !session.failed.is_empty()),
        }
    }

    /// Does what `command` asks, if it can be done now. Every button,
    /// menu item and shortcut goes through here.
    pub(crate) fn run(&mut self, ctx: &egui::Context, command: Command) {
        if !self.can_run(&command) {
            return;
        }
        match command {
            Command::OpenSource(source) => {
                if let Some(source) = open_ui::clean_source(&source) {
                    self.open_source(source);
                }
            }
            Command::OpenFileDialog => {
                if let Some(source) = open_ui::pick_file() {
                    self.run(ctx, Command::OpenSource(source));
                }
            }
            Command::OpenUrlDialog => self.palette.ask(palette::OPEN_URL_PROMPT),
            Command::BrowseSources => self.browse_sources(),
            Command::CompareSource(source) => {
                if let Some(source) = open_ui::clean_source(&source) {
                    self.compare_with_source(source);
                }
            }
            Command::CompareWithFile => {
                if let Some(source) = open_ui::pick_file() {
                    self.run(ctx, Command::CompareSource(source));
                }
            }
            Command::CompareWithUrl => self.palette.ask(palette::COMPARE_URL_PROMPT),
            Command::CloseComparison => self.close_comparison(),
            Command::ToggleLayer(slot) => {
                let visible = &mut self.layers.visible;
                visible[slot] = !visible[slot];
                self.fit_map_to_clouds();
            }
            Command::ShowLayer(id) => self.show_layer(id),
            Command::NextLayer => self.step_layer(1),
            Command::PreviousLayer => self.step_layer(-1),
            Command::PickLayer => self.pick_layer(),
            Command::CloseLayer(id) => self.close_layer(id),
            Command::ToggleRasters => self.toggle_rasters(),
            Command::ToggleProfileLines => self.toggle_profile_lines(),
            Command::CloseCurrentLayer => {
                if let Some(id) = self.layers.current() {
                    self.close_layer(id);
                }
            }
            Command::ComparePair(pair) => self.compare_pair(pair),
            Command::PickComparison => self.pick_comparison(),
            Command::SetMode(mode) => {
                self.mode = mode;
                self.tool.cancel();
            }
            Command::SubcloudTool(shape) => {
                // Drawn on the explore view, so go back to it.
                self.mode = Mode::Explore;
                let line_width = self
                    .subcloud
                    .as_ref()
                    .map_or(subcloud::DEFAULT_WIDTH, |mode| mode.subcloud.line.width);
                self.tool.pick(shape, line_width);
                self.measure.stop();
            }
            Command::MeasureTool => {
                if self.measure.is_on() {
                    self.measure.stop();
                } else {
                    // A click can't both measure and draw.
                    self.tool.cancel();
                    self.measure.start();
                }
            }
            Command::ClearMeasurements => self.measure.clear(),
            Command::CancelSubcloudTool => self.tool.cancel(),
            Command::CloseSubcloud => {
                // The explore camera was left where it was.
                self.subcloud = None;
                self.mode = Mode::Explore;
                self.tool.cancel();
            }
            Command::SetView(preset) => self.active_camera().set_view(preset),
            Command::SetProjection(projection) => {
                self.active_camera().set_projection(projection);
            }
            Command::ToggleProjection => {
                let camera = self.active_camera();
                camera.set_projection(camera.projection().toggled());
            }
            Command::ResetView => self.reset_view(),
            Command::ToggleEdl => {
                let view = &mut self.settings.view;
                view.edl_enabled = !view.edl_enabled;
            }
            Command::ToggleGrid => {
                let grid = &mut self.settings.view.grid;
                grid.enabled = !grid.enabled;
            }
            Command::ToggleHoverInfo => {
                let view = &mut self.settings.view;
                view.hover_info = !view.hover_info;
            }
            Command::SetColorMode(mode) => self.settings.view.color_mode = mode,
            Command::ClearFilters => self.settings.view.filters.clear(),
            Command::SaveImage => self.save_image(ctx),
            Command::CopyCommandLine => self.copy_render_command(ctx),
            Command::RetryFailedNodes => {
                for session in self.layers.sessions_mut() {
                    session.retry_failed();
                }
            }
            Command::ToggleDiagnostics => {
                let diagnostics = &mut self.settings.diagnostics;
                diagnostics.visible = !diagnostics.visible;
            }
            Command::Settings(command) => self.run_settings_command(ctx, command),
            Command::PreviewTheme(id) => self.show_theme(ctx, id),
            Command::SetTheme(id) => self.set_theme(ctx, id),
            Command::ShowCommands => self.palette.open(PaletteMode::Commands),
            Command::QuickOpen => self.palette.open(PaletteMode::Open),
            Command::Connector(command) => self.run_connector_command(command),
            Command::AddPointsDialog => {
                if let Some(path) = survey::pick_points_file() {
                    self.run(ctx, Command::AddPoints(path));
                }
            }
            Command::AddPointsFromPath => self.palette.ask(palette::ADD_POINTS_PROMPT),
            Command::AddPoints(path) => self.add_points(&path),
            Command::TogglePointsPanel => {
                self.survey.panel_hidden = !self.survey.panel_hidden;
            }
            Command::ZoomToPoint(at) => self.zoom_to_point(at),
        }
        // The change shows next frame.
        ctx.request_repaint();
    }

    /// Points the 3D view at the clouds shown, or side-on at the subcloud,
    /// as a double-click on it does.
    fn reset_view(&mut self) {
        let bounds = self.clouds().map(|clouds| clouds.bounds());
        match (self.mode, &mut self.subcloud, bounds) {
            (Mode::Subcloud, Some(subcloud_mode), _) => {
                subcloud_mode.reframe = Some(Reframe::Aim);
            }
            (_, _, Some((min, max))) => self.camera.frame_bounds(min, max),
            _ => self.look_down_at_rasters(),
        }
    }

    /// Whether the 3D view shows rasters with no cloud: none is shown or
    /// opening, and a raster has set the frame.
    fn rasters_alone(&self) -> bool {
        self.layers.current().is_none()
            && self.layers.has_rasters()
            && self.layers.frame().is_some()
    }

    /// The cloud's settings, docked on the right like an inspector.
    fn settings_panel(&mut self, ui: &mut egui::Ui) -> Option<HeightsAction> {
        let can_copy = self.can_run(&Command::CopyCommandLine);
        let mut raster_rows = self.raster_rows();
        let clouds = self.layers.clouds()?;
        let session = clouds.a;
        let applied_heights = &self.layers.current_cloud()?.heights;
        // The Layers section shows once a second cloud is opened, so the
        // panel is just as it was for one cloud.
        let layers_view = (self.layers.len() > 1).then(|| LayersView {
            // The clouds'; the rasters' follow them.
            rows: self.layers.rows(),
            comparing: self.layers.compared().is_some(),
            visible: self.layers.visible,
        });
        let in_subcloud = self.mode == Mode::Subcloud;
        // The view controls act on whichever 3D view is showing.
        let camera = match (self.mode, &mut self.subcloud) {
            (Mode::Subcloud, Some(subcloud_mode)) => &mut subcloud_mode.camera,
            _ => &mut self.camera,
        };
        let export_context = ExportContext {
            max_size: self.renderer.max_image_size(),
            progress: clouds.export_progress(&self.renderer),
            in_subcloud,
            can_copy,
        };
        let theme = &self.theme;
        let dimension = &self.dimension;
        let settings = &mut self.settings;
        let commands = &mut self.pending;
        let measure = &mut self.measure;
        let keymap = &self.keymap;
        let user_file = self.user_config.user_file_name();
        let mut heights_action = None;
        // Side panels are laid out before the central panel, so a size that
        // follows the view shows the last frame's, which is the same unless
        // the window is being resized.
        egui::Panel::right("point_cloud")
            .frame(theme.panel_frame())
            .show_separator_line(false)
            .resizable(true)
            .default_size(340.0)
            .min_size(240.0)
            .show(ui, |ui| {
                ui.heading("Point cloud");
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        section(ui, theme, |ui| cloud_summary(ui, &session.info));
                        if let Some(layers_view) = &layers_view {
                            let layers = Fold::new("layers", "Layers").default_open(true);
                            folding_section(ui, theme, layers, |ui| {
                                layers_ui(ui, theme, layers_view, commands);
                                raster_rows_ui(ui, theme, &mut raster_rows, commands);
                            });
                        }
                        let cloud = CloudFacts::of(clouds, dimension);
                        let rendering = Fold::new("rendering", "Rendering").default_open(true);
                        folding_section(ui, theme, rendering, |ui| {
                            rendering_ui(
                                ui,
                                &mut settings.view,
                                Some(&cloud),
                                theme.difference_colors(),
                                commands,
                            );
                            prop_control(ui, "save_defaults", |ui| {
                                save_defaults_button(ui, true, user_file.as_deref(), commands);
                            });
                        });
                        let filters = Fold::new("filters", "Filters").default_open(true);
                        folding_section(ui, theme, filters, |ui| {
                            filters_ui(ui, &mut settings.view.filters, &cloud);
                        })
                        .header
                        .on_hover_text(FILTERS_HINT);
                        let projection = Fold::new("projection", "Projection").default_open(true);
                        folding_section(ui, theme, projection, |ui| {
                            view_ui(ui, camera, &mut settings.view.grid, commands);
                        });
                        if !measure.measurements.listed().is_empty() {
                            let fold = Fold::new("measurements", "Measurements").default_open(true);
                            folding_section(ui, theme, fold, |ui| {
                                measurements_ui(ui, theme, measure, commands);
                            });
                        }
                        let z_position = Fold::new("z_position", "Z position");
                        heights_action = folding_section(ui, theme, z_position, |ui| {
                            heights_ui(ui, session, &mut self.heights_draft, applied_heights)
                        })
                        .body
                        .flatten();
                        let save_image = Fold::new("save_image", "Save image");
                        folding_section(ui, theme, save_image, |ui| {
                            export_ui(
                                ui,
                                &self.export,
                                &mut settings.export,
                                export_context,
                                keymap,
                                commands,
                            );
                        });
                        diagnostics_ui(
                            ui,
                            theme,
                            clouds,
                            &self.renderer,
                            &mut settings.diagnostics,
                            commands,
                        );
                        controls_help(ui, theme, in_subcloud);
                    });
            });
        self.apply_raster_rows(raster_rows);
        heights_action
    }
}

/// How to drive the 3D view, in the faintest text at the foot of the panel.
fn controls_help(ui: &mut egui::Ui, theme: &Theme, in_subcloud: bool) {
    // On the panel rather than in a box, so it can be the faintest text.
    let help = |text: &str| egui::RichText::new(text).color(theme.colors.text_tertiary);
    ui.label(help(
        "Drag: orbit\nRight-drag: pan\nScroll: zoom\nDouble-click: reset view\n\
         Gizmo: click an axis to look along it\n\
         7 / 1 / 3: top / front / right (Ctrl: opposite)\n\
         5: perspective / orthographic",
    ));
    if in_subcloud {
        ui.label(help(
            "Ctrl+scroll: slide the subcloud forward (towards its round handle) or back\n\
             Ctrl+Shift+scroll: slide it right or left",
        ));
    }
}

impl eframe::App for ViewerApp {
    /// The gutter, showing between the panels.
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        self.theme.colors.gutter.to_normalized_gamma_f32()
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.poll_loader(ui.ctx());

        // Digits typed into text fields, or the palette, aren't shortcuts.
        if !ui.ctx().text_edit_focused() && !self.palette.is_open() {
            let pressed = ui.input_mut(|input| self.keymap.consume(input));
            self.pending.extend(pressed);
        }

        // Panels are separated by gaps, not lines.
        let mut asked = Vec::new();
        egui::Panel::top("menu_bar")
            .frame(self.theme.header_frame())
            .show_separator_line(false)
            .show(ui, |ui| {
                open_ui::menu_bar(ui, &self.keymap, |c| self.can_run(c), &mut asked)
            });
        egui::Panel::bottom("status_bar")
            .frame(self.theme.status_bar_frame())
            .show_separator_line(false)
            .resizable(false)
            .exact_size(self.theme.status_bar_height())
            .show(ui, |ui| {
                status_bar(ui, &self.layers, &self.renderer, &self.theme, &mut asked);
            });
        self.pending.extend(asked);

        // Subcloud mode's map. Side panels have to be laid out before the
        // central panel, but the map is only drawn after it, once the nodes
        // for both views have been chosen.
        let is_open = self.layers.current_session().is_some();
        let map_frame = match (is_open, self.mode, &mut self.subcloud) {
            (true, Mode::Subcloud, Some(subcloud_mode)) => {
                let panel = egui::Panel::left("subcloud_map")
                    .frame(self.theme.panel_frame())
                    .show_separator_line(false)
                    .resizable(true)
                    .default_size(380.0)
                    .min_size(200.0)
                    .show(ui, |ui| {
                        subcloud_mode.map_panel(ui, &self.theme, &mut self.pending)
                    });
                Some(panel.inner)
            }
            _ => None,
        };

        let heights_action = if self.layers.clouds().is_some() {
            self.settings_panel(ui)
        } else {
            if self.layers.has_rasters() {
                self.rasters_panel(ui);
            }
            None
        };
        // Under the 3D view only, between the side panels.
        self.survey.panel_height = survey_panel(
            ui,
            &self.theme,
            &mut self.survey,
            is_open,
            &mut self.pending,
        );

        let export_view = self.export.job.as_ref().map(ExportJob::view);
        let image_aspect = (!self.settings.export.match_view).then(|| {
            let [width, height] = self.settings.export.size;
            width as f32 / height as f32
        });

        let mut retry_with_auto_heights = false;
        let mut drawn = None;
        // The 3D view fills its panel edge to edge, keeping only the gap
        // between panels; the text states are padded.
        let shown = Shown::of(&self.layers);
        let frame = match shown {
            Shown::View | Shown::Rasters(_) => {
                egui::Frame::NONE.outer_margin(self.theme.panel_outer_margin())
            }
            _ => self.theme.panel_frame().fill(self.theme.colors.viewport),
        };
        let central = egui::CentralPanel::default()
            .frame(frame)
            .show(ui, |ui| match &shown {
                // Blank: the menu bar opens a cloud.
                Shown::Nothing => {}
                Shown::Opening(source) => {
                    ui.horizontal(|ui| {
                        spinner(ui, &self.theme, self.theme.fonts.body_size);
                        ui.label(format!("Loading {source}"));
                    });
                }
                Shown::View => {
                    let clouds = self.layers.clouds_mut().expect("the current cloud is open");
                    let mut scene = Scene {
                        renderer: &mut self.renderer,
                        viewports: &mut self.viewports,
                        clouds,
                        settings: &self.settings.view,
                        map_style: &self.settings.map,
                        diagnostics: &self.settings.diagnostics,
                        export_view: export_view.as_ref(),
                        image_aspect,
                        theme: &self.theme,
                        survey: &mut self.survey,
                        dimension: self.dimension.style.as_ref(),
                    };
                    match (self.mode, &mut self.subcloud) {
                        (Mode::Subcloud, Some(subcloud_mode)) => {
                            subcloud_mode.view(
                                ui,
                                &mut scene,
                                map_frame,
                                &mut self.measure,
                                &mut self.pending,
                            );
                        }
                        _ => {
                            drawn = explore_view(
                                ui,
                                &mut scene,
                                &mut self.camera,
                                &mut self.tool,
                                &mut self.measure,
                                &mut self.pending,
                            );
                        }
                    }
                }
                Shown::Rasters(origin) => {
                    let scene = rasters::RasterScene {
                        renderer: &mut self.renderer,
                        viewport: &mut self.viewports.main,
                        layers: self.layers.list_mut(),
                        origin: *origin,
                        settings: &self.settings.view,
                        theme: &self.theme,
                    };
                    rasters::raster_view(ui, scene, &mut self.camera);
                }
                Shown::Failed {
                    source,
                    error,
                    bad_heights,
                } => {
                    ui.colored_label(
                        ui.visuals().error_fg_color,
                        format!("Failed to load {source}"),
                    );
                    ui.label(error.as_str());
                    if *bad_heights && ui.button("Open with automatic heights").clicked() {
                        retry_with_auto_heights = true;
                    }
                }
            });
        if let Some(subcloud) = drawn {
            self.open_subcloud(subcloud);
        }
        if retry_with_auto_heights {
            self.reload_current(HeightSettings::default());
        }

        if self.layers.current_session().is_some() {
            let pixels_per_point = ui.ctx().pixels_per_point();
            // The panel's rect includes the gap kept around the view.
            let view_rect = central.response.rect - self.theme.panel_outer_margin();
            let view_size = view_rect.size() * pixels_per_point;
            self.view_size_px = [view_size.x, view_size.y].map(|side| side.round() as u32);
            if self.settings.export.match_view {
                let max_image_size = self.renderer.max_image_size();
                self.settings.export.size =
                    self.view_size_px.map(|side| side.clamp(1, max_image_size));
            }
        }

        match heights_action {
            Some(HeightsAction::Show(kind)) => self.show_height(kind),
            Some(HeightsAction::Reload) => self.reload_current(self.heights_draft.clone()),
            None => {}
        }

        self.settings_window_ui(ui.ctx());
        self.survey_import_ui(ui.ctx());
        self.palette_ui(ui.ctx());
        for command in mem::take(&mut self.pending) {
            self.run(ui.ctx(), command);
        }

        self.finish_export(ui.ctx());
        self.show_toasts(ui.ctx());
    }
}

impl ViewerApp {
    /// The messages, floating over the bottom-left of the main area just
    /// above the status bar, or the survey points panel if it's showing.
    /// Drawn last, so ones added this frame show.
    fn show_toasts(&mut self, ctx: &egui::Context) {
        let spacing = &self.theme.spacing;
        // In line with the status bar's text, and clear of the view's edge.
        let left = spacing.panel_gap / 2.0 + spacing.panel_padding;
        let bottom = self.theme.status_bar_height()
            + self.survey.panel_height
            + spacing.panel_gap / 2.0
            + spacing.panel_padding;
        self.user_config
            .messages
            .show(ctx, &self.theme, left, bottom);
    }

    /// Shows just the points inside a newly drawn `subcloud`, in Subcloud
    /// mode. The Explore camera stays where it was, for coming back.
    fn open_subcloud(&mut self, subcloud: Subcloud) {
        let Some(clouds) = self.clouds() else {
            return;
        };
        let bounds = clouds.bounds();
        // Shared by both clouds.
        let origin = clouds.a.info.origin;
        match &mut self.subcloud {
            Some(subcloud_mode) => subcloud_mode.replace(subcloud),
            None => {
                self.subcloud = Some(SubcloudMode::new(subcloud, bounds, origin));
            }
        }
        self.mode = Mode::Subcloud;
    }

    /// Switches the points to `kind` heights, moving each camera to follow.
    /// The compared cloud switches too, if it has that height.
    fn show_height(&mut self, kind: HeightKind) {
        let Some(session) = self.layers.current_session_mut() else {
            return;
        };
        let from = session.shown;
        follow_height(&mut self.camera, &session.octree, from, kind);
        if let Some(subcloud_mode) = &mut self.subcloud {
            follow_height(&mut subcloud_mode.camera, &session.octree, from, kind);
        }
        session.show_height(kind);
        if let Some(compared) = self.layers.compared()
            && let Some(compared) = self.layers.session_mut(compared)
        {
            compared.show_height(compared.height_like(kind));
        }
        self.fit_map_to_clouds();
        // Its camera was placed for the other height.
        self.export.job = None;
    }
}

/// What the main area shows, from the current cloud.
enum Shown {
    /// No cloud is open: the menu bar opens one.
    Nothing,
    /// The current cloud is being opened, from this source.
    Opening(String),
    /// The 3D view of the clouds drawn.
    View,
    /// The 3D view of raster layers with no cloud, in the frame at this
    /// origin.
    Rasters([f64; 3]),
    Failed {
        source: String,
        error: String,
        bad_heights: bool,
    },
}

impl Shown {
    fn of(layers: &Layers) -> Self {
        let Some(cloud) = layers.current_cloud() else {
            return match layers.frame() {
                Some(origin) if layers.has_rasters() => Self::Rasters(origin),
                _ => Self::Nothing,
            };
        };
        match &cloud.state {
            CloudState::Waiting | CloudState::Opening(_) => Self::Opening(cloud.source.clone()),
            CloudState::Open(_) => Self::View,
            CloudState::Failed { error, bad_heights } => Self::Failed {
                source: cloud.source.clone(),
                error: error.clone(),
                bad_heights: *bad_heights,
            },
        }
    }
}

/// Moves `camera` up or down by how far `to` heights sit from `from` heights
/// around what it's looking at, so switching heights keeps it on the same
/// points. A camera over a hill drops by the hill's height, say, switching
/// from elevation to height above ground.
fn follow_height(camera: &mut OrbitCamera, octree: &Octree, from: HeightKind, to: HeightKind) {
    let around = Footprint::Circle {
        centre: camera.target.truncate(),
        radius: camera.half_height().max(1.0),
    };
    let lowest = |kind| {
        lod::z_range_under(octree, &around, octree.known_heights(kind))
            .or_else(|| octree.height_extent(kind))
            .map(|(low, _)| low)
    };
    if let (Some(from), Some(to)) = (lowest(from), lowest(to)) {
        camera.target.z += to - from;
    }
}
