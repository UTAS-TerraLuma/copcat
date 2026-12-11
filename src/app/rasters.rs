//! Raster layers: GeoTIFFs and COGs drawn in the 3D view with the clouds,
//! such as an orthomosaic under the points or a DSM as a surface.
//!
//! A raster opens on a thread of its own, then its tiles stream in on
//! worker threads ([`TileLoader`]) as the views ask for them: each view adds
//! the tiles it's missing when it's drawn ([`prepare_view`]), most wanted
//! first, and the next frame hands them to the workers, replacing what they
//! were asked for before. Tiles that fail aren't asked for again.
//!
//! Rasters are drawn in the frame the clouds share. With no cloud open, the
//! first raster to open sets it, at its centre, and the view looks straight
//! down at it ([`raster_view`]). A raster isn't reprojected: if its EPSG
//! code differs from a cloud's, a warning says so and it's drawn anyway.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;

use eframe::egui;
use glam::Vec3;

use crate::camera::{OrbitCamera, ViewPreset};
use crate::classification::ClassMask;
use crate::cloud::{LayerId, PerCloud};
use crate::format::file_name;
use crate::gizmo;
use crate::grid::GridStyle;
use crate::heights::HeightKind;
use crate::raster::{Raster, RasterInfo};
use crate::raster_render::{RasterLayerDraw, Sheet};
use crate::raster_stream::{RasterKind, TileLoader};
use crate::raster_tiles::TileKey;
use crate::renderer::{PointColor, PointRenderer, PointStyle, Viewport};
use crate::subcloud::Footprint;
use crate::theme::Theme;

use super::ViewerApp;
use super::camera_input::camera_controls;
use super::layers::Layer;
use super::panels::{Fold, RasterRow, RasterStatus, folding_section, raster_rows_ui, view_ui};
use super::scene::{OVERLAY_MARGIN, ViewArea};
use super::settings::ViewSettings;
use super::toasts::Severity;
use super::transect;

pub(crate) use crate::raster_render::default_sheet_z;

/// Whether `source` is a raster to open as one: a `.tif` or `.tiff` file,
/// whatever the case, ignoring a URL's query and fragment.
pub(crate) fn is_raster_source(source: &str) -> bool {
    let path = source.split(['?', '#']).next().unwrap_or(source);
    let lower = path.to_ascii_lowercase();
    lower.ends_with(".tif") || lower.ends_with(".tiff")
}

/// A raster layer.
pub(crate) struct RasterLayer {
    /// The path or URL it was opened from.
    pub(crate) source: String,
    pub(crate) state: RasterState,
    pub(crate) options: RasterOptions,
    /// The clouds it's been found in a different CRS from, warned about
    /// once.
    warned: HashSet<LayerId>,
}

/// How a raster layer is drawn, as the Layers section sets it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct RasterOptions {
    pub(crate) shown: bool,
    /// 0 to 1.
    pub(crate) opacity: f32,
    /// The height a flat raster is drawn at, in the file's coordinates; by
    /// default just below the clouds shown, or at 0 without any.
    pub(crate) height: Option<f64>,
    /// Draw heights flat, coloured by height, rather than as a surface.
    pub(crate) draw_flat: bool,
    /// Draw heights' profile along a line subcloud: see
    /// [`super::transect`].
    pub(crate) profile: bool,
}

impl Default for RasterOptions {
    fn default() -> Self {
        Self {
            shown: true,
            opacity: 1.0,
            height: None,
            draw_flat: false,
            profile: true,
        }
    }
}

/// Where a raster is up to.
pub(crate) enum RasterState {
    /// Opened on the next frame.
    Waiting,
    /// Its header is being read.
    Opening(Receiver<Result<Raster, String>>),
    Open(Box<OpenRaster>),
    Failed(String),
}

/// An open raster and its tiles' loader.
pub(crate) struct OpenRaster {
    pub(crate) raster: Arc<Raster>,
    pub(crate) kind: RasterKind,
    loader: TileLoader,
    /// Tiles that couldn't be read, not asked for again.
    failed: HashSet<TileKey>,
    /// Tiles the views asked for this frame, most wanted first, for the
    /// workers next frame.
    wanted: Vec<TileKey>,
}

impl OpenRaster {
    pub(crate) fn info(&self) -> &RasterInfo {
        self.raster.info()
    }
}

impl RasterLayer {
    pub(crate) fn new(source: String) -> Self {
        Self {
            source,
            state: RasterState::Waiting,
            options: RasterOptions::default(),
            warned: HashSet::new(),
        }
    }

    pub(crate) fn open(&self) -> Option<&OpenRaster> {
        match &self.state {
            RasterState::Open(open) => Some(open),
            _ => None,
        }
    }
}

/// The ground `info` covers, and the box it's drawn in relative to
/// `origin`: flat at `z`, or over its heights if known.
fn local_box(info: &RasterInfo, origin: [f64; 3], z: (f32, f32)) -> (Vec3, Vec3) {
    let b = info.bounds;
    let local = |[x, y]: [f64; 2]| ((x - origin[0]) as f32, (y - origin[1]) as f32);
    let (x0, y0) = local(b.min);
    let (x1, y1) = local(b.max);
    (Vec3::new(x0, y0, z.0), Vec3::new(x1, y1, z.1))
}

/// The raster layers of `layers` to draw: those shown and open, in the
/// frame at `origin`, flat ones at `default_z` (relative to it) unless
/// given a height.
pub(crate) fn layer_draws(
    layers: &[Layer],
    origin: [f64; 3],
    default_z: f32,
) -> Vec<RasterLayerDraw<'_>> {
    layers
        .iter()
        .filter_map(|layer| {
            let raster = layer.raster()?;
            let open = raster.open()?;
            let options = raster.options;
            // Fully transparent, it would only hide the points behind it.
            if !options.shown || options.opacity <= 0.0 {
                return None;
            }
            let flat_z = options
                .height
                .map_or(default_z, |height| (height - origin[2]) as f32);
            let sheet = match open.kind {
                RasterKind::Heights if !options.draw_flat => Sheet::Surface,
                _ => Sheet::Flat(flat_z),
            };
            Some(RasterLayerDraw {
                id: layer.id,
                info: open.info(),
                kind: open.kind,
                origin,
                sheet,
                opacity: options.opacity.clamp(0.0, 1.0),
            })
        })
        .collect()
}

/// Chooses the tiles `viewport`'s next draw draws the rasters of `layers`
/// with (see [`layer_draws`]), and adds those missing to what their loaders
/// are asked for next frame. Returns whether every tile the view needs is
/// on the GPU (or failed).
#[expect(clippy::too_many_arguments, reason = "a view's every input")]
pub(crate) fn prepare_view(
    renderer: &mut PointRenderer,
    viewport: &mut Viewport,
    layers: &mut [Layer],
    origin: [f64; 3],
    default_z: f32,
    camera: &OrbitCamera,
    size: [u32; 2],
    clip: Option<Footprint>,
) -> bool {
    let wants = {
        let draws = layer_draws(layers, origin, default_z);
        renderer.prepare_rasters(viewport, &draws, camera, size, clip)
    };
    let mut complete = true;
    for (id, missing) in wants.missing {
        let Some(open) = layers
            .iter_mut()
            .find(|layer| layer.id == id)
            .and_then(Layer::open_raster_mut)
        else {
            continue;
        };
        for key in missing {
            if !open.failed.contains(&key) {
                complete = false;
                open.wanted.push(key);
            }
        }
    }
    complete
}

/// The point style of a view with no cloud in it: no points, the grid as
/// set, in the frame at `origin`.
pub(crate) fn rasters_only_style(
    settings: &ViewSettings,
    origin: [f64; 3],
    theme: &Theme,
) -> PointStyle {
    let [minor_color, major_color] = theme.grid_colors();
    let grid = &settings.grid;
    PointStyle {
        size_px: 1.0,
        adaptive: None,
        color: PerCloud::both(PointColor::Height),
        height: PerCloud::both(HeightKind::Elevation),
        edl: None,
        clip: None,
        background: theme.viewport_background(),
        difference: None,
        classes: ClassMask::ALL,
        dimension: None,
        grid: grid.enabled.then_some(GridStyle {
            minor: grid.minor,
            major: grid.major,
            minor_color,
            major_color,
            strength: grid.strength,
            origin,
        }),
        filters: Vec::new(),
        clouds: PerCloud::both(LayerId(u32::MAX)),
    }
}

/// What the view of rasters alone needs from the app.
pub(crate) struct RasterScene<'a> {
    pub(crate) renderer: &'a mut PointRenderer,
    pub(crate) viewport: &'a mut Viewport,
    pub(crate) layers: &'a mut [Layer],
    pub(crate) origin: [f64; 3],
    pub(crate) settings: &'a ViewSettings,
    pub(crate) theme: &'a Theme,
}

/// The 3D view with no cloud open: the rasters alone, driven as the
/// explore view is.
pub(crate) fn raster_view(ui: &mut egui::Ui, scene: RasterScene<'_>, camera: &mut OrbitCamera) {
    let area = ViewArea::allocate(ui);
    let input = camera_controls(ui, &area.response, camera, true, None);
    if input.reset {
        frame_on_rasters(camera, scene.layers, scene.renderer, scene.origin);
    }
    match input.under_pointer {
        Some(point) => camera.zoom_towards(point, input.pinch_px),
        None => camera.zoom(input.pinch_px),
    }
    let rect = egui::Rect::from_min_size(
        egui::pos2(
            area.rect.right() - OVERLAY_MARGIN - gizmo::SIZE,
            area.rect.top() + OVERLAY_MARGIN,
        ),
        egui::Vec2::splat(gizmo::SIZE),
    );
    let crs = scene
        .layers
        .iter()
        .filter_map(Layer::open_raster)
        .find_map(|open| open.info().crs);
    gizmo::show(ui, rect, camera, scene.theme.axis_colors(), crs);

    let default_z = default_sheet_z(None, scene.origin);
    prepare_view(
        scene.renderer,
        scene.viewport,
        scene.layers,
        scene.origin,
        default_z,
        camera,
        area.size_px,
        None,
    );
    let style = rasters_only_style(scene.settings, scene.origin, scene.theme);
    let texture_id = scene
        .renderer
        .render(scene.viewport, area.size_px, camera, &style, &[], &[]);
    area.paint(ui, texture_id, None, scene.theme);
}

/// Points `camera` straight down at the open rasters of `layers`.
fn frame_on_rasters(
    camera: &mut OrbitCamera,
    layers: &[Layer],
    renderer: &PointRenderer,
    origin: [f64; 3],
) {
    let boxes = layers.iter().filter_map(|layer| {
        let open = layer.open_raster()?;
        let z = renderer.raster_height_range(layer.id).unwrap_or((0.0, 0.0));
        let base = origin[2] as f32;
        Some(local_box(open.info(), origin, (z.0 - base, z.1 - base)))
    });
    if let Some((min, max)) = boxes.reduce(|(a0, a1), (b0, b1)| (a0.min(b0), a1.max(b1))) {
        camera.frame_bounds(min, max);
        camera.set_view(ViewPreset::Top);
    }
}

impl ViewerApp {
    /// Opens the raster at `source` as a layer, or shows it if it's open
    /// already (opening it again if it failed).
    pub(super) fn open_raster(&mut self, source: String) {
        self.palette.remember(&source);
        if let Some(raster) = self.layers.raster_from_mut(&source) {
            raster.options.shown = true;
            if matches!(raster.state, RasterState::Failed(_)) {
                raster.state = RasterState::Waiting;
            }
            return;
        }
        self.layers.add_raster(RasterLayer::new(source));
    }

    /// What the Layers section shows of each raster, in order.
    pub(super) fn raster_rows(&self) -> Vec<RasterRow> {
        let origin = self.layers.frame().unwrap_or_default();
        let low = self.clouds().map(|clouds| clouds.bounds().0.z);
        let default_height = origin[2] + f64::from(default_sheet_z(low, origin));
        let profile_colors = transect::profile_colors(self.layers.list());
        self.layers
            .iter()
            .filter_map(|layer| {
                let raster = layer.raster()?;
                let status = match &raster.state {
                    RasterState::Waiting | RasterState::Opening(_) => RasterStatus::Opening,
                    RasterState::Open(open) => RasterStatus::Open {
                        heights: open.kind == RasterKind::Heights,
                    },
                    RasterState::Failed(error) => RasterStatus::Failed(error.clone()),
                };
                Some(RasterRow {
                    id: layer.id,
                    source: raster.source.clone(),
                    status,
                    options: raster.options,
                    default_height,
                    profile_color: profile_colors.get(&layer.id).copied(),
                })
            })
            .collect()
    }

    /// Applies what the Layers section changed in `rows`.
    pub(super) fn apply_raster_rows(&mut self, rows: Vec<RasterRow>) {
        for row in rows {
            if let Some(raster) = self.layers.raster_mut(row.id) {
                raster.options = row.options;
            }
        }
    }

    /// The panel beside rasters seen with no cloud: the Layers section and
    /// the view's controls.
    pub(super) fn rasters_panel(&mut self, ui: &mut egui::Ui) {
        let mut rows = self.raster_rows();
        let theme = &self.theme;
        let commands = &mut self.pending;
        let camera = &mut self.camera;
        let grid = &mut self.settings.view.grid;
        egui::Panel::right("point_cloud")
            .frame(theme.panel_frame())
            .show_separator_line(false)
            .resizable(true)
            .default_size(340.0)
            .min_size(240.0)
            .show(ui, |ui| {
                ui.heading("Rasters");
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        let layers = Fold::new("layers", "Layers").default_open(true);
                        folding_section(ui, theme, layers, |ui| {
                            raster_rows_ui(ui, theme, &mut rows, commands);
                        });
                        let projection = Fold::new("projection", "Projection").default_open(true);
                        folding_section(ui, theme, projection, |ui| {
                            view_ui(ui, camera, grid, commands);
                        });
                    });
            });
        self.apply_raster_rows(rows);
    }

    /// Shows every raster if none is shown, else hides them all.
    pub(super) fn toggle_rasters(&mut self) {
        let any_shown = self
            .layers
            .iter()
            .filter_map(Layer::raster)
            .any(|raster| raster.options.shown);
        for raster in self.layers.rasters_mut() {
            raster.options.shown = !any_shown;
        }
    }

    /// Whether any open raster is heights, which can have a profile line.
    pub(super) fn has_height_rasters(&self) -> bool {
        self.layers
            .iter()
            .filter_map(Layer::open_raster)
            .any(|open| open.kind == RasterKind::Heights)
    }

    /// Ticks every height raster's profile line if none is ticked, else
    /// unticks them all.
    pub(super) fn toggle_profile_lines(&mut self) {
        let is_heights = |raster: &RasterLayer| {
            raster
                .open()
                .is_some_and(|open| open.kind == RasterKind::Heights)
        };
        let any_on = self
            .layers
            .iter()
            .filter_map(Layer::raster)
            .any(|raster| is_heights(raster) && raster.options.profile);
        for raster in self.layers.rasters_mut() {
            if is_heights(raster) {
                raster.options.profile = !any_on;
            }
        }
    }

    /// Opens the rasters waiting to, takes in those that have opened and
    /// the tiles read since the last frame, asks for the tiles the views
    /// wanted, and warns about rasters in another CRS from a cloud's.
    pub(super) fn poll_rasters(&mut self, ctx: &egui::Context) {
        let ids: Vec<LayerId> = self
            .layers
            .iter()
            .filter(|layer| layer.raster().is_some())
            .map(|layer| layer.id)
            .collect();
        for id in ids {
            self.poll_raster(ctx, id);
        }
        self.frame_rasters_alone();
        self.warn_about_crs();
        // With no cloud, the ramp's range is the rasters' heights.
        if self.layers.clouds().is_none()
            && let Some(origin) = self.layers.frame()
        {
            let range = self
                .layers
                .iter()
                .filter(|layer| layer.raster().is_some())
                .filter_map(|layer| self.renderer.raster_height_range(layer.id))
                .reduce(|(a0, a1), (b0, b1)| (a0.min(b0), a1.max(b1)));
            if let Some((low, high)) = range {
                let base = origin[2] as f32;
                self.renderer.set_z_range([low - base, high - base]);
            }
        }
    }

    fn poll_raster(&mut self, ctx: &egui::Context, id: LayerId) {
        let renderer = &mut self.renderer;
        let Some(raster) = self.layers.raster_mut(id) else {
            return;
        };
        raster.state = match std::mem::replace(&mut raster.state, RasterState::Waiting) {
            RasterState::Waiting => {
                let (sender, receiver) = mpsc::channel();
                let (source, ctx) = (raster.source.clone(), ctx.clone());
                thread::spawn(move || {
                    let result = Raster::open(&source).map_err(|e| e.to_string());
                    // The layer may have closed meanwhile.
                    let _ = sender.send(result);
                    ctx.request_repaint();
                });
                RasterState::Opening(receiver)
            }
            RasterState::Opening(receiver) => match receiver.try_recv() {
                Ok(Ok(opened_raster)) => {
                    let raster = Arc::new(opened_raster);
                    let kind = RasterKind::of(raster.info());
                    let wake = ctx.clone();
                    let loader = TileLoader::spawn(raster.clone(), kind, move || {
                        wake.request_repaint();
                    });
                    RasterState::Open(Box::new(OpenRaster {
                        raster,
                        kind,
                        loader,
                        failed: HashSet::new(),
                        wanted: Vec::new(),
                    }))
                }
                Ok(Err(error)) => RasterState::Failed(error),
                Err(TryRecvError::Empty) => RasterState::Opening(receiver),
                Err(TryRecvError::Disconnected) => {
                    RasterState::Failed("the thread opening it crashed".to_owned())
                }
            },
            RasterState::Open(mut open) => {
                while let Some(tile) = open.loader.try_recv() {
                    match tile.result {
                        Ok(data) => renderer.insert_raster_tile(id, tile.key, &data),
                        Err(error) => {
                            eprintln!("copcat: raster tile {:?} failed: {error}", tile.key);
                            open.failed.insert(tile.key);
                        }
                    }
                }
                open.loader.want(std::mem::take(&mut open.wanted));
                RasterState::Open(open)
            }
            failed @ RasterState::Failed(_) => failed,
        };
    }

    /// Points the camera straight down at the open rasters, as when the
    /// first opened with no cloud.
    pub(super) fn look_down_at_rasters(&mut self) {
        if let Some(origin) = self.layers.frame() {
            frame_on_rasters(&mut self.camera, self.layers.list(), &self.renderer, origin);
        }
    }

    /// With no frame yet and no cloud open or opening to set it, the first
    /// open raster sets it, at its centre, and the camera looks down at it.
    fn frame_rasters_alone(&mut self) {
        if self.layers.frame().is_some() || self.layers.any_cloud_coming() {
            return;
        }
        let Some(info) = self
            .layers
            .iter()
            .find_map(Layer::open_raster)
            .map(OpenRaster::info)
        else {
            return;
        };
        let b = info.bounds;
        let centre = [
            (b.min[0] + b.max[0]) / 2.0,
            (b.min[1] + b.max[1]) / 2.0,
            0.0,
        ];
        self.layers.set_frame(centre);
        frame_on_rasters(&mut self.camera, self.layers.list(), &self.renderer, centre);
    }

    /// Warns, once for each pair, about each open raster whose EPSG code
    /// differs from an open cloud's.
    fn warn_about_crs(&mut self) {
        let clouds: Vec<(LayerId, u32, String)> = self
            .layers
            .sessions()
            .filter_map(|session| {
                let epsg = session.info.epsg?;
                Some((session.id, epsg, file_name(&session.info.source).to_owned()))
            })
            .collect();
        let mut warnings = Vec::new();
        for raster in self.layers.rasters_mut() {
            let Some(raster_epsg) = raster.open().and_then(|open| open.info().epsg) else {
                continue;
            };
            for (cloud, cloud_epsg, cloud_name) in &clouds {
                if raster_epsg != *cloud_epsg && raster.warned.insert(*cloud) {
                    warnings.push(format!(
                        "{} is in EPSG:{raster_epsg} but {cloud_name} is in EPSG:{cloud_epsg}, \
                         so they may not line up: rasters aren't reprojected",
                        file_name(&raster.source)
                    ));
                }
            }
        }
        for warning in warnings {
            self.user_config.messages.push(Severity::Warn, warning);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_raster_source_should_go_by_the_extension() {
        assert!(is_raster_source("C:\\data\\ortho.tif"));
        assert!(is_raster_source("dsm.TIFF"));
        assert!(is_raster_source("https://example.com/a/ortho.tif?sig=abc"));
        assert!(!is_raster_source("cloud.copc.laz"));
        assert!(!is_raster_source("https://example.com/tif/cloud.copc.laz"));
    }

    #[test]
    fn a_raster_should_start_shown_and_opaque() {
        let layer = RasterLayer::new("ortho.tif".to_owned());
        assert!(layer.options.shown);
        assert_eq!(layer.options.opacity, 1.0);
        assert!(layer.open().is_none());
    }
}
