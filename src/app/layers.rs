//! The open layers: every cloud opened this session, which one is shown (or
//! which two are compared), and the coordinate frame they share; and
//! opening, switching between, comparing and closing them.
//!
//! A layer is a point cloud ([`LayerKind::Cloud`]) or a raster
//! ([`LayerKind::Raster`], see [`super::rasters`]). Callers that want
//! clouds ask for them ([`Layer::cloud`], [`open_sessions`]); rasters are
//! never the cloud shown or compared, and are drawn, in the list's order,
//! with whichever clouds are.
//!
//! # Showing one, or comparing two
//!
//! One cloud is shown at a time: the current one. Comparing draws a second
//! one, B, with it (A), each of which can be hidden. Switching to another
//! cloud stops comparing.
//!
//! # One frame
//!
//! Every cloud is decoded relative to one origin, the frame's: the first
//! cloud's octree centre. Clouds of one site, such as surveys of the same
//! place on different dates, then line up exactly, so switching between
//! them can leave the camera where it is to show what changed. An `f32`
//! keeps a millimetre or so up to [`REFRAME_DISTANCE`] from the origin; when
//! the view switches to a cloud whose centre is further away than that, the
//! frame moves to that cloud's centre and every open cloud is opened again
//! in it (see [`ViewerApp::move_frame`]). Clouds of one site never pay
//! for that.
//!
//! # Clouds not shown
//!
//! Only the clouds drawn choose nodes, so they have the whole point budget.
//! The others' nodes stay on the GPU, in the cache every cloud shares
//! (three times the point budget), until they're the least recently drawn
//! and the room is needed. Switching back draws what's still cached at once
//! and streams the rest again.

use std::mem;
use std::sync::mpsc::TryRecvError;

use copc_streaming::VoxelKey;
use eframe::egui;
use glam::Vec3;

use crate::camera::OrbitCamera;
use crate::cloud::{CloudSlot, LayerId, LoadError, PerCloud};
use crate::format::file_name;
use crate::heights::{HeightKind, HeightSettings};
use crate::loader::{Event, Loader};

use super::clouds::{Clouds, CloudsMut};
use super::palette::{ItemAction, ListProvider, PaletteItem};
use super::rasters::{OpenRaster, RasterLayer, RasterState, is_raster_source};
use super::session::Session;
use super::toasts::Severity;
use super::{Command, Mode, ViewerApp};

/// How far a cloud's centre can be from the frame's origin, in metres,
/// before showing it moves the frame: an `f32` 10 km out is good to about a
/// millimetre.
pub(crate) const REFRAME_DISTANCE: f64 = 10_000.0;

/// An open layer.
pub(crate) struct Layer {
    pub(crate) id: LayerId,
    pub(crate) kind: LayerKind,
}

/// What a layer is.
pub(crate) enum LayerKind {
    Cloud(CloudLayer),
    /// A GeoTIFF or COG drawn with the clouds: see [`super::rasters`].
    Raster(RasterLayer),
}

impl Layer {
    /// The cloud, if this layer is one.
    pub(crate) fn cloud(&self) -> Option<&CloudLayer> {
        match &self.kind {
            LayerKind::Cloud(cloud) => Some(cloud),
            LayerKind::Raster(_) => None,
        }
    }

    fn cloud_mut(&mut self) -> Option<&mut CloudLayer> {
        match &mut self.kind {
            LayerKind::Cloud(cloud) => Some(cloud),
            LayerKind::Raster(_) => None,
        }
    }

    /// The raster, if this layer is one.
    pub(crate) fn raster(&self) -> Option<&RasterLayer> {
        match &self.kind {
            LayerKind::Raster(raster) => Some(raster),
            LayerKind::Cloud(_) => None,
        }
    }

    pub(crate) fn raster_mut(&mut self) -> Option<&mut RasterLayer> {
        match &mut self.kind {
            LayerKind::Raster(raster) => Some(raster),
            LayerKind::Cloud(_) => None,
        }
    }

    /// The open raster, if this layer is one and it's open.
    pub(crate) fn open_raster(&self) -> Option<&OpenRaster> {
        self.raster()?.open()
    }

    pub(crate) fn open_raster_mut(&mut self) -> Option<&mut OpenRaster> {
        match &mut self.raster_mut()?.state {
            RasterState::Open(open) => Some(open),
            _ => None,
        }
    }

    /// The open cloud, if this layer is one and it's open.
    pub(crate) fn session(&self) -> Option<&Session> {
        match &self.cloud()?.state {
            CloudState::Open(session) => Some(session),
            _ => None,
        }
    }

    fn session_mut(&mut self) -> Option<&mut Session> {
        match &mut self.cloud_mut()?.state {
            CloudState::Open(session) => Some(session),
            _ => None,
        }
    }
}

/// A point cloud layer.
pub(crate) struct CloudLayer {
    /// The path or URL it was opened from.
    pub(crate) source: String,
    /// Where its heights are read from. Each cloud has its own.
    pub(crate) heights: HeightSettings,
    pub(crate) state: CloudState,
    /// Show it once it opens: it was opened while another cloud was shown.
    show_on_open: bool,
    /// The height to draw it at once it opens, if it has it: the one it
    /// was drawn at before it was opened again.
    height: Option<HeightKind>,
}

/// Where a cloud is up to.
pub(crate) enum CloudState {
    /// Not opened yet: it's opened in the frame, so it waits for the first
    /// cloud to open and set it.
    Waiting,
    /// The loader thread is reading the header and hierarchy.
    Opening(Loader),
    /// Boxed because a session is much bigger than the other variants.
    Open(Box<Session>),
    /// It couldn't be opened, or its loader stopped.
    Failed {
        error: String,
        /// The heights couldn't be found where its settings said.
        bad_heights: bool,
    },
}

/// The open layers, which are shown, and the frame the clouds share.
pub(crate) struct Layers {
    list: Vec<Layer>,
    next_id: u32,
    /// The cloud shown, or A while comparing. A layer in `list` while it
    /// isn't empty.
    current: Option<LayerId>,
    /// The cloud compared with the current one (B), while comparing.
    compare: Option<LayerId>,
    /// Which of A and B are shown. A alone is drawn unless comparing.
    pub(crate) visible: PerCloud<bool>,
    /// The origin every cloud is decoded relative to, once the first has
    /// opened.
    frame: Option<[f64; 3]>,
}

impl Default for Layers {
    fn default() -> Self {
        Self {
            list: Vec::new(),
            next_id: 0,
            current: None,
            compare: None,
            visible: PerCloud::both(true),
            frame: None,
        }
    }
}

/// The open clouds of `layers`.
pub(crate) fn open_sessions(layers: &[Layer]) -> impl Iterator<Item = &Session> {
    layers.iter().filter_map(Layer::session)
}

/// The open clouds of `layers`, to change.
pub(crate) fn open_sessions_mut(layers: &mut [Layer]) -> impl Iterator<Item = &mut Session> {
    layers.iter_mut().filter_map(Layer::session_mut)
}

impl Layers {
    pub(crate) fn iter(&self) -> impl Iterator<Item = &Layer> {
        self.list.iter()
    }

    pub(crate) fn len(&self) -> usize {
        self.list.len()
    }

    pub(crate) fn get(&self, id: LayerId) -> Option<&Layer> {
        self.list.iter().find(|layer| layer.id == id)
    }

    fn get_mut(&mut self, id: LayerId) -> Option<&mut Layer> {
        self.list.iter_mut().find(|layer| layer.id == id)
    }

    pub(crate) fn cloud(&self, id: LayerId) -> Option<&CloudLayer> {
        self.get(id)?.cloud()
    }

    fn cloud_mut(&mut self, id: LayerId) -> Option<&mut CloudLayer> {
        self.get_mut(id)?.cloud_mut()
    }

    pub(crate) fn session(&self, id: LayerId) -> Option<&Session> {
        self.get(id)?.session()
    }

    pub(crate) fn session_mut(&mut self, id: LayerId) -> Option<&mut Session> {
        self.get_mut(id)?.session_mut()
    }

    /// The cloud shown, or A while comparing.
    pub(crate) fn current(&self) -> Option<LayerId> {
        self.current
    }

    /// The cloud compared with the current one, while comparing.
    pub(crate) fn compared(&self) -> Option<LayerId> {
        self.compare
    }

    /// The current cloud, once it's open.
    pub(crate) fn current_session(&self) -> Option<&Session> {
        self.session(self.current?)
    }

    pub(crate) fn current_session_mut(&mut self) -> Option<&mut Session> {
        self.session_mut(self.current?)
    }

    /// The current cloud's layer, open or not.
    pub(crate) fn current_cloud(&self) -> Option<&CloudLayer> {
        self.cloud(self.current?)
    }

    /// Every open cloud.
    pub(crate) fn sessions(&self) -> impl Iterator<Item = &Session> {
        open_sessions(&self.list)
    }

    pub(crate) fn sessions_mut(&mut self) -> impl Iterator<Item = &mut Session> {
        open_sessions_mut(&mut self.list)
    }

    /// How many clouds are open.
    pub(crate) fn open_count(&self) -> usize {
        self.sessions().count()
    }

    /// Every layer, in the Layers section's order.
    pub(crate) fn list(&self) -> &[Layer] {
        &self.list
    }

    /// Every layer, to change.
    pub(crate) fn list_mut(&mut self) -> &mut [Layer] {
        &mut self.list
    }

    /// The origin every layer is drawn relative to, once there is one.
    pub(crate) fn frame(&self) -> Option<[f64; 3]> {
        self.frame
    }

    /// Sets the frame's origin, for rasters with no cloud: see
    /// [`super::rasters`].
    pub(crate) fn set_frame(&mut self, origin: [f64; 3]) {
        self.frame = Some(origin);
    }

    /// Whether a cloud is open, opening or waiting to: it sets the frame,
    /// if none is set.
    pub(crate) fn any_cloud_coming(&self) -> bool {
        self.iter()
            .filter_map(Layer::cloud)
            .any(|cloud| !matches!(cloud.state, CloudState::Failed { .. }))
    }

    pub(crate) fn raster_mut(&mut self, id: LayerId) -> Option<&mut RasterLayer> {
        self.get_mut(id)?.raster_mut()
    }

    /// The raster layer opened from `source`, if any.
    pub(crate) fn raster_from_mut(&mut self, source: &str) -> Option<&mut RasterLayer> {
        self.list
            .iter_mut()
            .filter_map(Layer::raster_mut)
            .find(|raster| raster.source == source)
    }

    /// Every raster layer, to change.
    pub(crate) fn rasters_mut(&mut self) -> impl Iterator<Item = &mut RasterLayer> {
        self.list.iter_mut().filter_map(Layer::raster_mut)
    }

    /// Whether any layer is a raster.
    pub(crate) fn has_rasters(&self) -> bool {
        self.iter().any(|layer| layer.raster().is_some())
    }

    /// Adds a raster layer, after the others: drawn over them.
    pub(crate) fn add_raster(&mut self, raster: RasterLayer) -> LayerId {
        let id = LayerId(self.next_id);
        self.next_id += 1;
        self.list.push(Layer {
            id,
            kind: LayerKind::Raster(raster),
        });
        id
    }

    /// Whether any cloud is still being opened (or waiting to be).
    pub(crate) fn any_opening(&self) -> bool {
        self.iter()
            .filter_map(Layer::cloud)
            .any(|cloud| matches!(cloud.state, CloudState::Opening(_) | CloudState::Waiting))
    }

    /// The clouds drawn, once the current one is open.
    pub(crate) fn clouds(&self) -> Option<Clouds<'_>> {
        Clouds::of(&self.list, self.current?, self.compare, self.visible)
    }

    /// The clouds drawn, to change, once the current one is open.
    pub(crate) fn clouds_mut(&mut self) -> Option<CloudsMut<'_>> {
        let a = self.current?;
        self.session(a)?;
        Some(CloudsMut {
            b: self.compare.filter(|&b| self.session(b).is_some()),
            layers: &mut self.list,
            a,
            visible: self.visible,
        })
    }

    /// Adds a cloud to open from `source`, waiting for the frame.
    fn add_cloud(
        &mut self,
        source: String,
        heights: HeightSettings,
        show_on_open: bool,
    ) -> LayerId {
        let id = LayerId(self.next_id);
        self.next_id += 1;
        self.list.push(Layer {
            id,
            kind: LayerKind::Cloud(CloudLayer {
                source,
                heights,
                state: CloudState::Waiting,
                show_on_open,
                height: None,
            }),
        });
        id
    }

    /// The cloud opened (or opening) from `source`, other than `except`.
    /// One that failed counts too, to try again.
    fn find_source(&self, source: &str, except: Option<LayerId>) -> Option<LayerId> {
        self.iter()
            .filter(|layer| Some(layer.id) != except)
            .find(|layer| layer.cloud().is_some_and(|cloud| cloud.source == source))
            .map(|layer| layer.id)
    }

    /// The open cloud `step` places after the current one (before, if
    /// negative), going round the ends: what Next and Previous cloud show.
    pub(crate) fn step_from_current(&self, step: isize) -> Option<LayerId> {
        let open: Vec<LayerId> = self.sessions().map(|session| session.id).collect();
        let at = open.iter().position(|&id| Some(id) == self.current)?;
        let next = (at as isize + step).rem_euclid(open.len() as isize) as usize;
        Some(open[next]).filter(|&id| Some(id) != self.current)
    }

    /// The cloud to show in place of the one at `index`, just removed: the
    /// next open one, else the one before, else any cloud.
    fn neighbour(&self, index: usize) -> Option<LayerId> {
        let after = self.list[index.min(self.list.len())..].iter();
        let before = self.list[..index.min(self.list.len())].iter().rev();
        let mut candidates = after.chain(before).filter(|layer| layer.cloud().is_some());
        let open = candidates.clone().find(|layer| layer.session().is_some());
        open.or_else(|| candidates.next()).map(|layer| layer.id)
    }

    /// What the Layers section lists: each layer, what it's up to, and the
    /// part it plays in what's drawn.
    pub(crate) fn rows(&self) -> Vec<super::panels::LayerRow<'_>> {
        use super::panels::{LayerRow, RowStatus};
        self.iter()
            .filter_map(|layer| {
                let cloud = layer.cloud()?;
                let status = match &cloud.state {
                    CloudState::Waiting | CloudState::Opening(_) => RowStatus::Opening,
                    CloudState::Open(session) => RowStatus::Open {
                        points: session.info.total_points,
                    },
                    CloudState::Failed { error, .. } => RowStatus::Failed { error },
                };
                let role = if self.current == Some(layer.id) {
                    Some(CloudSlot::A)
                } else if self.compare == Some(layer.id) {
                    Some(CloudSlot::B)
                } else {
                    None
                };
                Some(LayerRow {
                    id: layer.id,
                    source: &cloud.source,
                    status,
                    role,
                })
            })
            .collect()
    }
}

/// Whether `bounds` (min and max corners, in the frame) overlap what
/// `camera` looks at, seen from above: the box around its target as tall
/// as the view, or a metre if it's closer.
pub(crate) fn in_view(camera: &OrbitCamera, (min, max): (Vec3, Vec3)) -> bool {
    let reach = camera.half_height().max(1.0);
    let target = camera.target;
    (0..2).all(|axis| target[axis] + reach >= min[axis] && target[axis] - reach <= max[axis])
}

/// How far apart two positions are, in metres.
fn distance(a: [f64; 3], b: [f64; 3]) -> f64 {
    a.iter()
        .zip(b)
        .map(|(a, b)| (a - b).powi(2))
        .sum::<f64>()
        .sqrt()
}

impl ViewerApp {
    /// Opens `source` beside the clouds open, and shows it once it's open.
    /// If it's open already, shows it now; if it failed, tries again.
    pub(super) fn open_source(&mut self, source: String) {
        if is_raster_source(&source) {
            self.open_raster(source);
            return;
        }
        self.palette.remember(&source);
        if let Some(id) = self.layers.find_source(&source, None) {
            self.show_or_retry(id);
            return;
        }
        // The first cloud is shown while it opens; another waits to be
        // shown until it's open, so the one shown stays until then.
        let first = self.layers.current_session().is_none();
        let id = self.layers.add_cloud(source, self.heights.clone(), !first);
        if first {
            self.show_layer(id);
        }
    }

    /// Opens `sources` beside the clouds open, without showing them: the
    /// command line's second and later clouds.
    pub(super) fn open_in_background(&mut self, sources: impl IntoIterator<Item = String>) {
        for source in sources {
            if is_raster_source(&source) {
                self.open_raster(source);
                continue;
            }
            self.palette.remember(&source);
            if self.layers.find_source(&source, None).is_none() {
                self.layers.add_cloud(source, self.heights.clone(), false);
            }
        }
    }

    /// Shows the cloud `id`, or opens it again if it failed.
    fn show_or_retry(&mut self, id: LayerId) {
        let Some(cloud) = self.layers.cloud_mut(id) else {
            return;
        };
        match cloud.state {
            CloudState::Open(_) => self.show_layer(id),
            CloudState::Failed { .. } => {
                cloud.show_on_open = true;
                self.reopen(id);
                if self.layers.current_session().is_none() {
                    self.show_layer(id);
                }
            }
            CloudState::Waiting | CloudState::Opening(_) => cloud.show_on_open = true,
        }
    }

    /// Opens `source` to compare with the current cloud: an open cloud
    /// other than the current one if it's from `source`, else a new one,
    /// even from the same file as the current cloud. Its heights are read
    /// from where clouds opened now read them.
    pub(super) fn compare_with_source(&mut self, source: String) {
        let Some(a) = self.layers.current() else {
            return;
        };
        self.palette.remember(&source);
        let b = match self.layers.find_source(&source, Some(a)) {
            Some(b) => b,
            None => self.layers.add_cloud(source, self.heights.clone(), false),
        };
        if matches!(
            self.layers.cloud(b).map(|cloud| &cloud.state),
            Some(CloudState::Failed { .. })
        ) {
            self.reopen(b);
        }
        self.compare_pair(PerCloud { a, b });
    }

    /// Compares the clouds `pair`: draws A and B, both shown. The camera
    /// stays where it is, unless A isn't in view.
    pub(super) fn compare_pair(&mut self, pair: PerCloud<LayerId>) {
        if pair.a == pair.b || self.layers.get(pair.b).is_none() {
            return;
        }
        if self.layers.current() != Some(pair.a) {
            self.show_layer(pair.a);
        }
        if self.layers.current() != Some(pair.a) {
            return;
        }
        let layers = &mut self.layers;
        layers.compare = Some(pair.b);
        layers.visible = PerCloud::both(true);
        self.pair_opened();
        self.fit_map_to_clouds();
    }

    /// Once both clouds compared are open: draws B at A's height if it has
    /// it, and warns if they don't overlap.
    fn pair_opened(&mut self) {
        let (Some(a), Some(b)) = (self.layers.current(), self.layers.compared()) else {
            return;
        };
        let Some(a) = self.layers.session(a) else {
            return;
        };
        let height = a.shown;
        let a_name = file_name(&a.info.source).to_owned();
        let Some(b) = self.layers.session_mut(b) else {
            return;
        };
        b.show_height(b.height_like(height));
        let overlaps = self
            .layers
            .clouds()
            .and_then(|clouds| Some(clouds.a.info.overlaps_xy(&clouds.b?.info)))
            .unwrap_or(true);
        if !overlaps {
            let b_name = self
                .layers
                .clouds()
                .and_then(|clouds| clouds.b)
                .map(|b| file_name(&b.info.source).to_owned())
                .unwrap_or_default();
            self.user_config.messages.push(
                Severity::Warn,
                format!(
                    "{a_name} and {b_name} don't overlap, so they may not be in the same \
                     coordinate system"
                ),
            );
        }
    }

    /// Stops comparing: shows A alone.
    pub(super) fn close_comparison(&mut self) {
        self.layers.compare = None;
        self.layers.visible = PerCloud::both(true);
        self.fit_map_to_clouds();
    }

    /// Shows the cloud `id` alone, stopping any comparison. The camera stays
    /// where it is if the cloud is in view, to show what changed between
    /// clouds of one place; otherwise it's framed on the cloud (moving the
    /// frame first if the cloud is far from it). A cloud still opening is
    /// shown once it's open.
    pub(super) fn show_layer(&mut self, id: LayerId) {
        if self.layers.get(id).is_none()
            || (self.layers.current() == Some(id) && self.layers.compared().is_none())
        {
            return;
        }
        let was_open = self.layers.current_session().is_some();
        let layers = &mut self.layers;
        layers.current = Some(id);
        layers.compare = None;
        layers.visible = PerCloud::both(true);
        if let Some(cloud) = layers.cloud_mut(id) {
            cloud.show_on_open = false;
            self.heights_draft = cloud.heights.clone();
        }
        // Its view was of what was shown.
        self.export.job = None;
        let Some(session) = self.layers.session(id) else {
            // Framed once it opens.
            return;
        };
        let bounds = session.octree.bounds();
        let centre = session.info.octree_centre;
        let far = self
            .layers
            .frame
            .is_some_and(|frame| distance(centre, frame) > REFRAME_DISTANCE);
        if was_open && in_view(&self.camera, bounds) {
            if let Some(session) = self.layers.session_mut(id) {
                // Left where it is, not framed on the cloud.
                session.frame_on_root = false;
            }
        } else {
            // Whatever subcloud there was is elsewhere.
            self.subcloud = None;
            self.mode = Mode::Explore;
            self.tool.cancel();
            if far {
                // Framed once it has opened again in the new frame.
                self.move_frame(centre);
            } else {
                self.camera.frame_bounds(bounds.0, bounds.1);
            }
        }
        self.fit_map_to_clouds();
    }

    /// Shows the open cloud `step` places from the current one.
    pub(super) fn step_layer(&mut self, step: isize) {
        if let Some(id) = self.layers.step_from_current(step) {
            self.show_layer(id);
        } else if self.layers.compared().is_some()
            && let Some(current) = self.layers.current()
        {
            self.show_layer(current);
        }
    }

    /// Closes the layer `id`. Closing the cloud shown shows another: B, if
    /// it was compared, else the next one.
    pub(super) fn close_layer(&mut self, id: LayerId) {
        let Some(index) = self.layers.list.iter().position(|layer| layer.id == id) else {
            return;
        };
        self.layers.list.remove(index);
        self.renderer.clear_cloud(id);
        self.renderer.clear_raster(id);
        let was_current = self.layers.current == Some(id);
        let partner = self.layers.compare;
        if partner == Some(id) {
            self.close_comparison();
        }
        if was_current {
            self.layers.current = None;
            self.layers.compare = None;
            // A cloud shown in place of another keeps the camera if it's in
            // view, as switching does.
            let next = partner.or_else(|| self.layers.neighbour(index));
            match next {
                Some(next) if self.layers.session(next).is_some() => {
                    self.layers.current = Some(next);
                    self.layers.visible = PerCloud::both(true);
                    if let Some(cloud) = self.layers.cloud(next) {
                        self.heights_draft = cloud.heights.clone();
                    }
                    let bounds = self.layers.session(next).map(|s| s.octree.bounds());
                    if let Some(bounds) = bounds
                        && !in_view(&self.camera, bounds)
                    {
                        self.subcloud = None;
                        self.mode = Mode::Explore;
                        self.camera.frame_bounds(bounds.0, bounds.1);
                    }
                    self.export.job = None;
                }
                Some(next) => self.show_layer(next),
                None => {}
            }
        }
        if self.layers.list.is_empty() {
            // The next cloud opened sets a new frame.
            self.layers = Layers::default();
            self.renderer.clear_nodes();
            self.subcloud = None;
            self.mode = Mode::Explore;
            self.tool.cancel();
            self.export.job = None;
        }
        self.fit_map_to_clouds();
    }

    /// Opens the cloud `id` again, in the frame: its heights or the frame
    /// changed. Its nodes are dropped and streamed again.
    pub(super) fn reopen(&mut self, id: LayerId) {
        if let Some(cloud) = self.layers.cloud_mut(id) {
            cloud.state = CloudState::Waiting;
        }
        self.renderer.clear_cloud(id);
    }

    /// Moves the frame to `origin`, opening every cloud again in it. The
    /// current cloud is framed once it has.
    fn move_frame(&mut self, origin: [f64; 3]) {
        self.layers.frame = Some(origin);
        let ids: Vec<LayerId> = self.layers.iter().map(|layer| layer.id).collect();
        for id in ids {
            let Some(cloud) = self.layers.cloud_mut(id) else {
                continue;
            };
            match &cloud.state {
                CloudState::Open(session) => cloud.height = Some(session.shown),
                CloudState::Opening(_) => {}
                CloudState::Waiting | CloudState::Failed { .. } => continue,
            }
            self.reopen(id);
        }
        // In the old frame's coordinates.
        self.subcloud = None;
        self.mode = Mode::Explore;
        self.tool.cancel();
        self.export.job = None;
    }

    /// Opens the current cloud again, reading its heights from where
    /// `heights` say. Clouds opened from now on read them from there too.
    pub(super) fn reload_current(&mut self, heights: HeightSettings) {
        let Some(id) = self.layers.current() else {
            return;
        };
        self.heights = heights.clone();
        self.heights_draft = heights.clone();
        if let Some(cloud) = self.layers.cloud_mut(id) {
            cloud.heights = heights;
            cloud.height = None;
        }
        self.reopen(id);
    }

    /// Starts the loaders of the clouds waiting to open: in the frame once
    /// there is one, else the first of them alone, which sets it.
    fn start_waiting(&mut self, ctx: &egui::Context) {
        let frame = self.layers.frame;
        let mut opening_alone = self
            .layers
            .iter()
            .filter_map(Layer::cloud)
            .any(|cloud| matches!(cloud.state, CloudState::Opening(_)))
            && frame.is_none();
        for layer in &mut self.layers.list {
            let Some(cloud) = layer.cloud_mut() else {
                continue;
            };
            if !matches!(cloud.state, CloudState::Waiting) {
                continue;
            }
            let (source, heights) = (cloud.source.clone(), cloud.heights.clone());
            let loader = match frame {
                Some(origin) => Loader::spawn_in_frame(source, heights, ctx.clone(), origin),
                None if !opening_alone => {
                    opening_alone = true;
                    Loader::spawn(source, heights, ctx.clone())
                }
                None => continue,
            };
            cloud.state = CloudState::Opening(loader);
        }
    }

    /// Applies whatever the loader threads have sent since the last frame,
    /// and starts those waiting to.
    pub(super) fn poll_layers(&mut self, ctx: &egui::Context) {
        self.start_waiting(ctx);
        let ids: Vec<LayerId> = self.layers.iter().map(|layer| layer.id).collect();
        for id in ids {
            self.poll_cloud(id);
        }
        // A cloud that just opened may have set the frame.
        self.start_waiting(ctx);
    }

    fn poll_cloud(&mut self, id: LayerId) {
        let Some(cloud) = self.layers.cloud_mut(id) else {
            return;
        };
        let mut opened = false;
        cloud.state = match mem::replace(&mut cloud.state, CloudState::Waiting) {
            CloudState::Opening(loader) => match loader.try_recv() {
                Ok(Event::Opened(cloud_opened)) => {
                    let mut session = Session::new(loader, *cloud_opened, id);
                    if let Some(height) = cloud.height.take()
                        && session.info.heights[height].is_some()
                    {
                        session.show_height(height);
                    }
                    opened = true;
                    CloudState::Open(Box::new(session))
                }
                Ok(Event::Failed(error)) => CloudState::Failed {
                    bad_heights: matches!(error, LoadError::Heights(_)),
                    error: error.to_string(),
                },
                // Node events only come after `Opened`, once the UI asks for nodes.
                Ok(Event::Fetching(_) | Event::Node { .. }) | Err(TryRecvError::Empty) => {
                    CloudState::Opening(loader)
                }
                Err(TryRecvError::Disconnected) => CloudState::Failed {
                    error: "the loader thread crashed".to_owned(),
                    bad_heights: false,
                },
            },
            CloudState::Open(mut session) => match session.receive(&mut self.renderer) {
                Ok(()) => CloudState::Open(session),
                Err(error) => {
                    self.renderer.clear_cloud(id);
                    CloudState::Failed {
                        error,
                        bad_heights: false,
                    }
                }
            },
            other => other,
        };
        if opened {
            self.cloud_opened(id);
        }
        // The shown height isn't in Z: frame the camera once the root node
        // says where the cloud is.
        if self.layers.current() == Some(id)
            && let Some(session) = self.layers.session_mut(id)
            && session.frame_on_root
            && session
                .octree
                .known_heights(session.shown)
                .contains_key(&VoxelKey::ROOT)
        {
            session.frame_on_root = false;
            let (min, max) = session.octree.bounds();
            self.camera.frame_bounds(min, max);
        }
    }

    /// Sets up the cloud `id`, just opened: the frame, if it's the first;
    /// the camera, if it's shown; and the comparison, if it's compared.
    fn cloud_opened(&mut self, id: LayerId) {
        let Some(session) = self.layers.session(id) else {
            return;
        };
        let origin = session.info.origin;
        let bounds = session.octree.bounds();
        let shape = session.octree.shape();
        let centre = session.info.octree_centre;
        let frame = *self.layers.frame.get_or_insert(origin);
        self.renderer.set_octree_shape(id, shape);
        let show = self
            .layers
            .cloud(id)
            .is_some_and(|cloud| cloud.show_on_open);
        if self.layers.current() == Some(id) && distance(centre, frame) > REFRAME_DISTANCE {
            // Opened in a frame a raster set, far from it: framed once it
            // has opened again in its own.
            self.move_frame(centre);
        } else if self.layers.current() == Some(id) {
            // Shown while it opened, with nothing to keep the camera on.
            self.camera.frame_bounds(bounds.0, bounds.1);
        } else if show {
            self.show_layer(id);
        } else if let Some(session) = self.layers.session_mut(id) {
            // The camera is on the cloud shown.
            session.frame_on_root = false;
        }
        if [self.layers.current(), self.layers.compared()].contains(&Some(id)) {
            self.pair_opened();
        }
        self.fit_map_to_clouds();
    }

    /// Lists the open clouds in the palette, to show one.
    pub(super) fn pick_layer(&mut self) {
        let current = self.layers.current();
        let items = self
            .layers
            .sessions()
            .map(|session| {
                PaletteItem::new(
                    file_name(&session.info.source),
                    ItemAction::Run(Command::ShowLayer(session.id)),
                )
                .with_detail(session.info.source.clone())
                .with_current(Some(session.id) == current)
            })
            .collect();
        self.palette.browse(Box::new(ListProvider {
            title: "Switch to cloud".to_owned(),
            items,
        }));
    }

    /// Lists the open clouds other than the current one in the palette, to
    /// compare it with one.
    pub(super) fn pick_comparison(&mut self) {
        let Some(a) = self.layers.current() else {
            return;
        };
        let compared = self.layers.compared();
        let items = self
            .layers
            .sessions()
            .filter(|session| session.id != a)
            .map(|session| {
                PaletteItem::new(
                    file_name(&session.info.source),
                    ItemAction::Run(Command::ComparePair(PerCloud { a, b: session.id })),
                )
                .with_detail(session.info.source.clone())
                .with_current(Some(session.id) == compared)
            })
            .collect();
        self.palette.browse(Box::new(ListProvider {
            title: "Compare with".to_owned(),
            items,
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layers_of(sources: &[&str]) -> Layers {
        let mut layers = Layers::default();
        for source in sources {
            layers.add_cloud((*source).to_owned(), HeightSettings::default(), false);
        }
        layers
    }

    #[test]
    fn add_cloud_should_give_each_layer_its_own_id() {
        let layers = layers_of(&["a.copc.laz", "a.copc.laz", "b.copc.laz"]);
        let ids: Vec<LayerId> = layers.iter().map(|layer| layer.id).collect();
        assert_eq!(ids, [LayerId(0), LayerId(1), LayerId(2)]);
    }

    #[test]
    fn find_source_should_skip_the_layer_excepted() {
        let layers = layers_of(&["a.copc.laz", "a.copc.laz"]);
        assert_eq!(layers.find_source("a.copc.laz", None), Some(LayerId(0)));
        assert_eq!(
            layers.find_source("a.copc.laz", Some(LayerId(0))),
            Some(LayerId(1))
        );
        assert_eq!(layers.find_source("b.copc.laz", None), None);
    }

    #[test]
    fn neighbour_should_prefer_the_next_layer_then_the_one_before() {
        let mut layers = layers_of(&["a", "b", "c"]);
        // As if "b" (index 1) had just been removed.
        layers.list.remove(1);
        assert_eq!(layers.neighbour(1), Some(LayerId(2)));
        layers.list.remove(1);
        assert_eq!(layers.neighbour(1), Some(LayerId(0)));
        layers.list.clear();
        assert_eq!(layers.neighbour(0), None);
    }

    #[test]
    fn step_from_current_should_need_an_open_cloud() {
        let mut layers = layers_of(&["a", "b"]);
        layers.current = Some(LayerId(0));
        // Neither is open yet.
        assert_eq!(layers.step_from_current(1), None);
    }

    #[test]
    fn in_view_should_compare_the_box_around_the_target_seen_from_above() {
        let mut camera = OrbitCamera::default();
        camera.target = Vec3::new(0.0, 0.0, 50.0);
        camera.set_half_height(10.0);
        let around = |x: f32| (Vec3::new(x, -5.0, 0.0), Vec3::new(x + 5.0, 5.0, 1.0));
        assert!(in_view(&camera, around(-2.0)));
        // The box reaches 10 m from the target, whatever the height.
        assert!(in_view(&camera, around(9.0)));
        assert!(!in_view(&camera, around(11.0)));
    }

    #[test]
    fn distance_should_be_euclidean() {
        assert_eq!(distance([0.0; 3], [3.0, 4.0, 0.0]), 5.0);
    }
}
