//! Renders point cloud nodes into an offscreen texture that egui displays as an image.
//!
//! Each frame runs up to five passes into the same colour texture:
//! 1. points (colour + depth),
//! 2. in orthographic views, the grid behind them ([`PointStyle::grid`]),
//!    only where no point was drawn and writing no depth, so the passes
//!    after it see the points alone,
//! 3. eye-dome lighting, which reads that depth and darkens the colour,
//!    then, if any raster layer is drawn, the rasters (see
//!    [`crate::raster_render`]) and the grid moved after them, over them,
//! 4. survey point markers that the clouds may hide, depth-tested against
//!    the points of every cloud drawn but not shaded by EDL; then the depth under each is read into
//!    a small texture of its own, and back to the CPU a frame or so later
//!    (see [`Viewport::set_markers`]),
//! 5. debug lines, depth-tested against the points but not shaded by EDL.
//!
//! Nodes of any number of open clouds are kept, by [`NodeId`], but at most
//! two clouds are drawn at once (see [`CloudSlot`]): [`PointStyle::clouds`]
//! says which is A and which B, and how each one's points are coloured is
//! in [`PointStyle`] per slot.
//!
//! To colour two clouds by where they differ ([`PointStyle::difference`]),
//! the points pass draws each cloud into a scratch target of its own, and a
//! fullscreen pass compares their depths (`difference.wgsl`) and writes the
//! colour and depth the other passes then use.
//!
//! The same passes can also run without a window (see [`PointRenderer::headless`])
//! and be read back as an image with [`PointRenderer::capture`].

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use copc_streaming::VoxelKey;
use eframe::egui;
use eframe::egui::mutex::RwLock;
use eframe::egui_wgpu::{self, wgpu};
use glam::{Mat4, Vec2, Vec3, Vec4};
use wgpu::util::DeviceExt;

use crate::camera::{OrbitCamera, Projection};
use crate::classification::{self, ClassMask};
use crate::cloud::{CloudSlot, LayerId, NodeId, PerCloud};
use crate::difference::DifferenceStyle;
use crate::dimensions::ScalarDimension;
use crate::filter::{FilterColumn, FilterDimension, MAX_FILTERS, PointFilter};
use crate::grid::{self, GridStyle};
use crate::heights::{HeightKind, PerHeight};
use crate::loader::NodeData;
use crate::lod;
use crate::pick::{self, PickHit, PickedPoint, PointPick};
use crate::raster_render::{RasterLayerDraw, RasterRenderer, RasterViewport, RasterWants};
use crate::raster_stream::TileData;
use crate::raster_tiles::TileKey;
use crate::subcloud::Footprint;

const COLOR_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
const DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
const VERTICES_PER_POINT: u32 = 6;

/// Must match `Uniforms` in `points.wgsl` byte for byte.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Uniforms {
    view_proj: [[f32; 4]; 4],
    viewport_size: [f32; 2],
    point_size: f32,
    z_min: f32,
    z_max: f32,
    /// Keeps the fields after it where `points.wgsl` has them. (RGB's
    /// scale, which was here, differs per cloud, so it's in
    /// [`NodeUniforms`].)
    _padding: f32,
    /// Pixels per metre at 1 m depth (perspective) or any depth
    /// (orthographic): see [`lod::pixel_scale`].
    pixel_scale: f32,
    /// [`AdaptiveSize::target_spacing_px`].
    target_spacing: f32,
    /// `(fill, min px, max px, on)`: [`AdaptiveSize`], used instead of
    /// `point_size` when `on` is positive.
    adaptive: [f32; 4],
    /// Points are only drawn inside all four, as `(normal, d)` with inside
    /// where `normal·p + d >= 0`. `(0, 0, 0, 1)` keeps everything.
    clip_planes: [[f32; 4]; 4],
    /// `(centre x, centre y, radius, on)`: when `on` is positive, points are
    /// only drawn inside this circle on the ground too.
    clip_circle: [f32; 4],
    /// RGB for each LAS class, then 1 if it's drawn or 0 if it's hidden
    /// ([`PointStyle::classes`]).
    class_colors: [[f32; 4]; 256],
}

/// What the shader needs to know about the node being drawn: where it is,
/// for adaptive point sizes, and what differs between its cloud and the
/// other. Must match `Node` in `points.wgsl`. One per drawn node, each at a
/// multiple of the device's uniform offset alignment in a buffer bound with
/// a dynamic offset.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct NodeUniforms {
    /// The centre of the node's cube, where its octants meet.
    centre: [f32; 3],
    /// Metres between the node's points.
    spacing: f32,
    /// [`lod::FinerBelow::spacing`] for the node: octants 0 to 3, then 4
    /// to 7.
    finest: [[f32; 4]; 2],
    /// Multiplies the node's RGB: see [`PointColor::Rgb`].
    color_scale: f32,
    /// 1 to draw the node's points grey, as having no value of the
    /// dimension coloured by; 0 otherwise.
    no_value: f32,
    /// The values of the dimension coloured by at the ends of the colour
    /// ramp, less the node's [`crate::dimensions::NodeScalar::offset`].
    scalar_range: [f32; 2],
    /// How many of `filters` apply to the node's points.
    filter_count: u32,
    /// Which of the frame's drawn nodes this is, counting from 1, as the
    /// pick pass reports it.
    pick_id: u32,
    /// Half the side of the node's cube: an octant's side.
    half_side: f32,
    /// Where WGSL puts `filters`: at a multiple of 16 bytes.
    _padding: u32,
    filters: [FilterUniform; MAX_FILTERS],
    /// [`lod::FinerBelow::cells`] for the node, each octant's `u64` as two
    /// `u32`s, low half first: octants 0 and 1 in the first `vec4`, and so on.
    finer_cells: [[u32; 4]; 4],
}

impl NodeUniforms {
    fn new(
        shape: &lod::OctreeShape,
        key: &VoxelKey,
        spacing: f32,
        finer: &lod::FinerBelow,
        color: PointColor,
        scalar: ScalarUniforms,
        filters: FilterUniforms,
    ) -> Self {
        let [a, b, c, d, e, f, g, h] = finer.spacing;
        let (min, max) = shape.node_cube(key);
        let halves = finer
            .cells
            .map(|cells| [cells as u32, (cells >> 32) as u32]);
        Self {
            centre: shape.node_centre(key).to_array(),
            spacing,
            finest: [[a, b, c, d], [e, f, g, h]],
            color_scale: color.scale(),
            no_value: if scalar.no_value { 1.0 } else { 0.0 },
            scalar_range: scalar.range,
            filter_count: filters.count,
            pick_id: 0,
            half_side: (max.x - min.x) / 2.0,
            _padding: 0,
            filters: filters.filters,
            finer_cells: std::array::from_fn(|i| {
                let [low, high] = [halves[2 * i], halves[2 * i + 1]];
                [low[0], low[1], high[0], high[1]]
            }),
        }
    }
}

/// One filter as the shader applies it to a node's points. Must match
/// `Filter` in `points.wgsl`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
struct FilterUniform {
    /// Which of the node's filter columns it tests.
    column: u32,
    /// [`crate::filter::Comparison::code`].
    comparison: u32,
    /// [`PointFilter::value`] less the column's offset in the node.
    value: f32,
    _padding: f32,
}

/// The filters that apply to a node: see [`NodeUniforms`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct FilterUniforms {
    /// How many of `filters` are used, from the start. 0 draws the node with
    /// the plain (unfiltered) pipelines.
    count: u32,
    filters: [FilterUniform; MAX_FILTERS],
}

impl FilterUniforms {
    /// `filters` (the first [`MAX_FILTERS`]) as they apply to a node with
    /// these filter `columns`. A filter of a dimension the node has no column
    /// of doesn't apply: its cloud doesn't have it, or the node hasn't been
    /// decoded with it yet.
    fn of(columns: &[FilterColumnInfo], filters: &[PointFilter]) -> Self {
        let mut uniforms = Self::default();
        for filter in filters.iter().take(MAX_FILTERS) {
            let Some(column) = columns
                .iter()
                .position(|column| column.dimension == filter.dimension)
            else {
                continue;
            };
            uniforms.filters[uniforms.count as usize] = FilterUniform {
                column: column as u32,
                comparison: filter.comparison.code(),
                // In f64, then relative to the column's offset, which keeps
                // an f32's precision for big values such as GPS times.
                value: (filter.value - columns[column].offset) as f32,
                _padding: 0.0,
            };
            uniforms.count += 1;
        }
        uniforms
    }
}

/// What one of a node's filter columns holds: see [`FilterColumn`].
#[derive(Clone, Debug, PartialEq)]
struct FilterColumnInfo {
    dimension: FilterDimension,
    offset: f64,
}

/// Each point's values of the dimensions in `columns` (at most
/// [`MAX_FILTERS`]), one `vec4` per point for the shader: column `i` in
/// component `i`, 0 in components with no column.
fn interleave_filter_values(columns: &[FilterColumn], count: usize) -> Vec<[f32; 4]> {
    let mut values = vec![[0.0; 4]; count];
    for (i, column) in columns.iter().take(MAX_FILTERS).enumerate() {
        for (point, value) in values.iter_mut().zip(&column.values) {
            point[i] = *value;
        }
    }
    values
}

/// How a node shows the dimension coloured by: see [`NodeUniforms`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct ScalarUniforms {
    no_value: bool,
    range: [f32; 2],
}

impl ScalarUniforms {
    /// For `node`, drawn `color` with `dimension` coloured by, if any.
    fn of(node: &NodeBuffer, color: PointColor, dimension: Option<&DimensionStyle>) -> Self {
        match color {
            PointColor::Dimension => match (node.scalar_of(dimension), dimension) {
                (Some(scalar), Some(style)) => Self {
                    no_value: false,
                    // In f64, then each end relative to the node's own
                    // offset, which keeps an f32's precision for big values.
                    range: style.range.map(|end| (end - scalar.offset) as f32),
                },
                // Not decoded with this dimension yet.
                _ => Self {
                    no_value: true,
                    range: [0.0, 1.0],
                },
            },
            PointColor::Missing => Self {
                no_value: true,
                range: [0.0, 1.0],
            },
            _ => Self::default(),
        }
    }
}

/// A clip plane every point is inside.
const NO_CLIP: Vec4 = Vec4::W;

/// The uniforms' clip planes and circle for `clip`.
fn clip_uniforms(clip: Option<Footprint>) -> ([[f32; 4]; 4], [f32; 4]) {
    let no_planes = [NO_CLIP.to_array(); 4];
    let no_circle = [0.0; 4];
    match clip {
        None => (no_planes, no_circle),
        Some(Footprint::Planes(planes)) => (planes.map(|plane| plane.to_array()), no_circle),
        Some(Footprint::Circle { centre, radius }) => {
            (no_planes, [centre.x, centre.y, radius, 1.0])
        }
    }
}

/// Must match `EdlUniforms` in `edl.wgsl`.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct EdlUniforms {
    near: f32,
    far: f32,
    strength: f32,
    radius_px: f32,
    /// A WGSL `u32` used as a bool, since `bool` can't go in a uniform.
    orthographic: u32,
    target_distance: f32,
    _padding: [f32; 2],
}

/// Must match `DifferenceUniforms` in `difference.wgsl`.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct DifferenceUniforms {
    near: f32,
    far: f32,
    /// A WGSL `u32` used as a bool.
    orthographic: u32,
    tolerance_px: f32,
    /// Negative matches any depth.
    depth_tolerance: f32,
    /// Where WGSL puts the colours: at a multiple of 16 bytes.
    _padding: [f32; 3],
    both: [f32; 4],
    a_only: [f32; 4],
    b_only: [f32; 4],
}

impl DifferenceUniforms {
    fn new(camera: &OrbitCamera, difference: &DifferenceStyle) -> Self {
        let (near, far) = camera.clip_planes();
        // Unconverted, like the background: the target isn't sRGB.
        let color = |[r, g, b]: [u8; 3]| [r, g, b, u8::MAX].map(|c| f32::from(c) / 255.0);
        let colors = &difference.colors;
        Self {
            near,
            far,
            orthographic: u32::from(camera.projection() == Projection::Orthographic),
            tolerance_px: difference.tolerance_px,
            depth_tolerance: difference.depth_tolerance.unwrap_or(-1.0),
            _padding: [0.0; 3],
            both: color(colors.both),
            a_only: color(colors.a_only),
            b_only: color(colors.b_only),
        }
    }
}

/// One end of a debug line segment. Must match `lines.wgsl`.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub struct LineVertex {
    pub position: [f32; 3],
    /// Straight (not premultiplied) RGBA.
    pub color: [f32; 4],
}

/// One disc drawn by the marker pass. Must match `markers.wgsl`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct MarkerDisc {
    /// In local coordinates, already pulled towards the camera by however
    /// much the cloud may cover it and still not hide it.
    pub position: [f32; 3],
    /// In physical pixels.
    pub diameter_px: f32,
    /// Straight (not premultiplied) RGBA, as sRGB bytes.
    pub color: [u8; 4],
}

/// A question for the depth the points left at one pixel: is the marker
/// `key` at `depth` (normalised device depth, 0 near to 1 far) in front of
/// them there? Answered a frame or so later by [`Viewport::marker_visible`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DepthProbe {
    pub key: u64,
    /// In the target's physical pixels, from its top left.
    pub pixel: [u32; 2],
    pub depth: f32,
}

/// Probes to a row of the texture they're read into (see `probes.wgsl`):
/// one 4-byte depth each, so a row is the 256 bytes a texture copy's rows
/// must be a multiple of.
const PROBES_PER_ROW: u32 = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT / 4;
const PROBE_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::R32Float;

/// One probe's vertex in `probes.wgsl`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
struct ProbeVertex {
    /// The centre of its texel, in NDC.
    texel: [f32; 2],
    pixel: [u32; 2],
}

/// The vertices that read `probes` into a texture `rows` tall, in order,
/// [`PROBES_PER_ROW`] to a row.
fn probe_vertices(probes: &[DepthProbe], rows: u32) -> Vec<ProbeVertex> {
    probes
        .iter()
        .enumerate()
        .map(|(index, probe)| {
            let index = index as u32;
            let (column, row) = (index % PROBES_PER_ROW, index / PROBES_PER_ROW);
            ProbeVertex {
                texel: [
                    (column as f32 + 0.5) / PROBES_PER_ROW as f32 * 2.0 - 1.0,
                    1.0 - (row as f32 + 0.5) / rows as f32 * 2.0,
                ],
                pixel: probe.pixel,
            }
        })
        .collect()
}

/// The 12 edges of a box as 24 line-list vertices.
pub fn box_lines(min: Vec3, max: Vec3, color: [f32; 4]) -> impl Iterator<Item = LineVertex> {
    // Corner `i` takes max on the axes whose bit is set: 1 = X, 2 = Y, 4 = Z.
    let corner = move |i: usize| LineVertex {
        position: Vec3::select(
            glam::BVec3::new(i & 1 != 0, i & 2 != 0, i & 4 != 0),
            max,
            min,
        )
        .to_array(),
        color,
    };
    // An edge joins two corners that differ in exactly one bit.
    (0..8).flat_map(move |i| {
        [1, 2, 4]
            .into_iter()
            .filter(move |bit| i & bit == 0)
            .flat_map(move |bit| [corner(i), corner(i | bit)])
    })
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PointColor {
    /// Viridis ramp over the cloud's height range.
    Height,
    /// The file's RGB. `scale` multiplies the unpacked 0..1 values: 1 for true
    /// 16-bit colour, 257 for files that store 0..255 in the 16-bit fields.
    Rgb { scale: f32 },
    /// A fixed colour per LAS class.
    Classification,
    /// The value of [`PointStyle::dimension`], on the viridis ramp over its
    /// range. A node not yet decoded with that dimension is drawn grey, like
    /// [`Self::Missing`], until it is.
    Dimension,
    /// Grey: the cloud doesn't have the dimension the other is coloured by.
    Missing,
}

impl PointColor {
    /// The file's RGB, stretching 0..255 stored in 16 bits to the full range
    /// unless some value so far has needed more than 8 bits.
    pub fn rgb(is_16_bit: bool) -> Self {
        Self::Rgb {
            scale: if is_16_bit { 1.0 } else { 257.0 },
        }
    }

    /// What the shader multiplies RGB by: 1 for the other colourings.
    fn scale(self) -> f32 {
        match self {
            Self::Height | Self::Classification | Self::Dimension | Self::Missing => 1.0,
            Self::Rgb { scale } => scale,
        }
    }
}

/// Whether colours use the 16-bit range LAS specifies, rather than 0..255.
/// Once any value has, [`PointColor::rgb`] should be told so.
pub(crate) fn uses_16_bit_color(colors: &[[u16; 4]]) -> bool {
    colors.iter().any(|[r, g, b, _]| (*r).max(*g).max(*b) > 255)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EdlSettings {
    /// How dark the shading gets. 1 matches Potree's default.
    pub strength: f32,
    /// How far away the neighbours are sampled, in physical pixels.
    pub radius_px: f32,
}

impl Default for EdlSettings {
    fn default() -> Self {
        Self {
            strength: 1.0,
            radius_px: 1.4,
        }
    }
}

/// Defaults for [`AdaptiveSize`], shared by the viewer and the command line.
pub const DEFAULT_FILL: f32 = 1.5;
pub const DEFAULT_MIN_POINT_PX: f32 = 1.0;
pub const DEFAULT_MAX_POINT_PX: f32 = 20.0;

/// Sizing each point by how far apart the points around it are on screen,
/// so the surface looks filled without heaps of overlap, close up or far
/// away.
///
/// A point's spacing is its node's spacing projected at the point's own
/// depth. Where finer nodes are drawn over it (the octree is additive),
/// it's halved once per level of refinement the LOD would have made there,
/// i.e. until it's within `target_spacing_px`, but never below the spacing
/// of the finest node actually drawn in that octant of its node, if that
/// node has points near it ([`lod::finest_spacing`]). Only points whose
/// own node is as dense around them as its level takes shrink
/// ([`lod::DENSE`]): around the others the data was sparser, all of it is
/// in their node, and the nodes below hold other things nearby, if any.
///
/// Lone points ([`lod::PointSpread::isolated`]) have no floor: there's no
/// surface around them to leave gaps in, and kept at their node's spacing
/// (which nothing finer drawn around them shrinks) they'd be drawn bigger
/// than every point on the surfaces near them. So they're drawn as the
/// LOD would have refined them: at most `fill` times the target spacing,
/// or as their node's other points where those are already finer than it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AdaptiveSize {
    /// Diameter as a multiple of the spacing. Circles on a square grid
    /// touch at 1 and cover it at about 1.4; scattered points need a bit
    /// more.
    pub fill: f32,
    /// Smallest and largest diameter, in physical pixels.
    pub min_px: f32,
    pub max_px: f32,
    /// The target spacing nodes were selected with, in physical pixels
    /// ([`lod::LodSettings::target_spacing_px`]).
    pub target_spacing_px: f32,
}

impl AdaptiveSize {
    /// The diameter in pixels of a point whose node's points are
    /// `spacing_px` apart on screen at its depth, where the finest drawn
    /// node with points near it has them `finest_px` apart (`spacing_px` if
    /// none finer is: see [`lod::FinerBelow::floor_at`]), with `flags`
    /// ([`lod::PointSpread::flags`]). `points.wgsl` does the same sums on
    /// the GPU; this copy is for testing them.
    #[cfg(test)]
    fn diameter_px(&self, spacing_px: f32, finest_px: f32, flags: u8) -> f32 {
        // Each refinement halves the spacing; the LOD refines until it's
        // within the target.
        let halvings = (spacing_px / self.target_spacing_px.max(1e-6))
            .log2()
            .ceil()
            .max(0.0);
        let refined = spacing_px * (-halvings).exp2();
        let floor = if flags & lod::LONE != 0 {
            0.0
        } else if flags & lod::DENSE != 0 {
            finest_px
        } else {
            spacing_px
        };
        let spacing = spacing_px.min(refined.max(floor));
        (self.fill * spacing).clamp(self.min_px, self.max_px)
    }

    /// The closest together points are worth loading, in pixels on screen,
    /// for this fill and smallest size. After a refinement, points are as
    /// little as half the target spacing apart; any closer than this and
    /// they'd be drawn at `min_px`, bigger than their spacing.
    pub fn finest_useful_spacing_px(fill: f32, min_px: f32) -> f32 {
        2.0 * min_px / fill.max(1e-6)
    }
}

/// How to draw the points this frame.
pub struct PointStyle {
    /// Diameter in physical pixels, unless `adaptive` is set.
    pub size_px: f32,
    /// Size points by their spacing on screen instead of `size_px`.
    pub adaptive: Option<AdaptiveSize>,
    /// How each cloud's points are coloured. Clouds can differ in RGB: one
    /// may have none, or store it in 8 bits.
    pub color: PerCloud<PointColor>,
    /// Which height to draw each cloud's points at. A cloud may not have
    /// the height the other is drawn at.
    pub height: PerCloud<HeightKind>,
    /// `None` turns eye-dome lighting off.
    pub edl: Option<EdlSettings>,
    /// Only draw points above this outline, such as a subcloud's.
    pub clip: Option<Footprint>,
    /// The colour behind the points, as sRGB bytes.
    pub background: [u8; 3],
    /// Colour by where the two clouds differ on screen instead of by
    /// `color`. `None` draws each cloud's points in their own colours.
    pub difference: Option<DifferenceStyle>,
    /// The classes drawn by clouds coloured by [`PointColor::Classification`],
    /// for both clouds alike; points of the others aren't drawn at all, so
    /// they leave no depth for eye-dome lighting or survey markers either.
    /// Clouds coloured otherwise draw every class.
    pub classes: ClassMask,
    /// The dimension clouds coloured by [`PointColor::Dimension`] show, and
    /// over what range.
    pub dimension: Option<DimensionStyle>,
    /// The grid drawn behind the points in an orthographic view; None
    /// draws none. Nothing is drawn in perspective either way.
    pub grid: Option<GridStyle>,
    /// Only points that pass all of these are drawn, however they're
    /// coloured, in both clouds; the others leave no depth behind, like
    /// hidden classes. Only the first [`MAX_FILTERS`] apply. A filter
    /// applies to a node only once it's loaded with the values of its
    /// dimension (see [`PointRenderer::has_node_with`]), so not at all in a
    /// cloud without that dimension.
    pub filters: Vec<PointFilter>,
    /// Which cloud is drawn as A and which as B: the slots `color`,
    /// `height` and `difference` refer to. The same cloud for both while
    /// only one is drawn.
    pub clouds: PerCloud<LayerId>,
}

impl PointStyle {
    /// The slot the nodes of `cloud` are drawn in: B only for the cloud
    /// drawn as B (and not also as A).
    fn slot_of(&self, cloud: LayerId) -> CloudSlot {
        if cloud == self.clouds.b && cloud != self.clouds.a {
            CloudSlot::B
        } else {
            CloudSlot::A
        }
    }
}

/// Colouring by a dimension: which, and the values at the ends of the
/// colour ramp (values outside it are clamped to its ends).
#[derive(Clone, Debug, PartialEq)]
pub struct DimensionStyle {
    pub dimension: ScalarDimension,
    pub range: [f64; 2],
}

/// An RGBA image read back from the GPU, rows top to bottom.
pub struct Image {
    pub width: u32,
    pub height: u32,
    /// 4 bytes per pixel, with no padding between rows.
    pub rgba: Vec<u8>,
}

pub struct PointRenderer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    /// Shows render targets as egui textures. `None` without a window.
    egui_renderer: Option<Arc<RwLock<egui_wgpu::Renderer>>>,
    /// Draws the points of nodes no filter applies to.
    point_pipelines: PointPipelines,
    /// Draws the points of nodes some filter applies to, dropping those
    /// that fail.
    filtered_point_pipelines: PointPipelines,
    /// Draw which point is where instead, for the pick pass: see
    /// [`Viewport::request_pick`].
    pick_pipelines: PerFilter<PickPipelines>,
    line_pipeline: wgpu::RenderPipeline,
    edl_pipeline: wgpu::RenderPipeline,
    marker_pipeline: wgpu::RenderPipeline,
    /// Draws the grid behind the points: see `grid.wgsl`.
    grid_pipeline: wgpu::RenderPipeline,
    /// The grid's uniforms, bound per viewport.
    grid_bind_group_layout: wgpu::BindGroupLayout,
    /// Reads the depth under markers; see `probes.wgsl`.
    probe_pipeline: wgpu::RenderPipeline,
    /// For the markers and probes to read the points' depth. Its bind group
    /// holds the depth texture, so it's rebuilt with the render target.
    depth_read_bind_group_layout: wgpu::BindGroupLayout,
    /// Compares the two clouds' depths: see [`PointStyle::difference`].
    difference_pipeline: wgpu::RenderPipeline,
    /// The difference pass reads both scratch depths, so its bind group is
    /// rebuilt with them.
    difference_bind_group_layout: wgpu::BindGroupLayout,
    /// Kept to build each viewport's bind group.
    bind_group_layout: wgpu::BindGroupLayout,
    /// Per-node uniforms, bound at a dynamic offset for each draw.
    node_bind_group_layout: wgpu::BindGroupLayout,
    /// Bytes from one node's uniforms to the next: their size rounded up to
    /// the device's uniform offset alignment (usually 256).
    node_stride: u64,
    /// Each open cloud's octree, for its nodes' centres and spacing.
    octree_shapes: HashMap<LayerId, lod::OctreeShape>,
    /// The EDL bind group includes the depth texture, so it's rebuilt with
    /// the render target.
    edl_bind_group_layout: wgpu::BindGroupLayout,
    /// GPU copies of loaded octree nodes, drawn or cached for later.
    nodes: HashMap<NodeId, NodeBuffer>,
    /// Total points across `nodes`.
    resident_points: u64,
    lines: Option<LineBuffer>,
    /// Heights mapped to the ends of the colour ramp.
    z_range: [f32; 2],
    class_colors: [[f32; 4]; 256],
    /// Counts `render` calls, to find the least recently drawn nodes.
    frame: u64,
    /// Raster layers' tiles, and what draws them: see [`raster_render`].
    rasters: RasterRenderer,
}

/// One image to draw into, with its own uniforms and textures. Each view on
/// screen (the 3D view, the subcloud map) owns one, and they share the
/// renderer's pipelines and loaded nodes.
///
/// Separate uniform buffers matter: `queue.write_buffer` only lands at the
/// next submit, so two views sharing one buffer would rely on each `render`
/// submitting before the next one writes.
pub struct Viewport {
    uniform_buffer: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
    /// Every drawn node's [`NodeUniforms`], grown when more are drawn.
    nodes: NodeUniformBuffer,
    edl_uniform_buffer: wgpu::Buffer,
    difference_uniform_buffer: wgpu::Buffer,
    /// [`grid::GridUniforms`], and the bind group that reads them.
    grid_uniform_buffer: wgpu::Buffer,
    grid_bind_group: wgpu::BindGroup,
    /// Created on the first `render`, and again when the size changes.
    target: Option<RenderTarget>,
    /// Each cloud's own image, for colouring by difference. Created on the
    /// first such frame, and again when the size changes.
    difference: Option<DifferenceTargets>,
    /// The target's colour texture as egui knows it. Kept across rebuilt
    /// targets, so the id egui is drawing stays valid.
    texture_id: Option<egui::TextureId>,
    /// Markers for the next draw, in drawing order; see [`Viewport::set_markers`].
    markers: Vec<MarkerDisc>,
    marker_buffer: Option<GrowingBuffer>,
    probes: Probes,
    picking: Picking,
    /// The raster tiles its next draw draws; see
    /// [`PointRenderer::prepare_rasters`].
    rasters: RasterViewport,
}

/// What the pick pass draws: per pixel, `(the node's pick id, the point's
/// index, the depth's bits, 1)`, or zeros where no point is. See `fs_pick`.
const PICK_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba32Uint;
/// Bytes of a picked point's values as copied back: position (12) at 0,
/// colour (8) at 16, class (4) at 24, value of a dimension (4) at 28, then
/// each extra height (4) from 32.
const PICKED_POINT_BYTES: u64 = 48;

/// One thing for nodes no filter applies to, one for the rest.
struct PerFilter<T> {
    plain: T,
    filtered: T,
}

impl<T> PerFilter<T> {
    fn get(&self, filtered: bool) -> &T {
        if filtered {
            &self.filtered
        } else {
            &self.plain
        }
    }
}

/// Finding the point drawn at one pixel: see [`Viewport::request_pick`].
/// Two read-backs, each a frame or so behind: which point is there (and how
/// deep), then that point's values from its node's buffers.
#[derive(Default)]
struct Picking {
    /// The pixel to pick in the next draw, if any.
    wanted: Option<[u32; 2]>,
    /// What the last pick drawn was asked under, so a still view isn't
    /// picked again.
    last_asked: Option<u64>,
    /// Drawn, and being copied back.
    drawn: Option<PickDrawn>,
    /// The values of the point found, being copied back.
    reading: Option<PickReading>,
    /// Made on the first pick.
    resources: Option<PickResources>,
    /// The last answer.
    answer: Option<PointPick>,
    /// The submission the pick, or its point's values, went to the GPU in.
    submitted: Option<wgpu::SubmissionIndex>,
}

/// A pick drawn and on its way back: what's needed to make sense of it.
struct PickDrawn {
    pixel: [u32; 2],
    size: [u32; 2],
    view_projection: Mat4,
    /// The frame's drawn nodes, in pick id order (from 1).
    nodes: Vec<NodeId>,
}

/// A picked point's values on their way back, and which of them it has.
struct PickReading {
    node: NodeId,
    index: u32,
    has_color: bool,
    /// The dimension its node was loaded with, and the offset taken off.
    scalar: Option<(ScalarDimension, f64)>,
    has_height: PerHeight<bool>,
}

/// The pick pass's own uniforms (its matrix blows the pixels round one up to
/// the whole target), target, and read-back buffers.
struct PickResources {
    uniform_buffer: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
    /// [`pick::PICK_SIDE_PX`] square of [`PICK_FORMAT`].
    color: wgpu::Texture,
    color_view: wgpu::TextureView,
    depth_view: wgpu::TextureView,
    ids_readback: wgpu::Buffer,
    ids_mapped: Arc<AtomicBool>,
    values_readback: wgpu::Buffer,
    values_mapped: Arc<AtomicBool>,
}

/// The depth read back under markers, to tell which the cloud hides.
#[derive(Default)]
struct Probes {
    /// Asked for the next draw.
    wanted: Vec<DepthProbe>,
    /// Read into `texture`, copied to `readback` and waiting for it to be
    /// mapped, if any.
    in_flight: Vec<DepthProbe>,
    vertices: Option<GrowingBuffer>,
    /// [`PROBES_PER_ROW`] wide, and how many rows tall.
    texture: Option<(wgpu::Texture, u32)>,
    /// As many rows as `texture`.
    readback: Option<wgpu::Buffer>,
    /// Set by the map callback once `readback` can be read.
    mapped: Arc<AtomicBool>,
    /// What the last probes copied were asked under (the probes and the
    /// nodes drawn), so a still frame doesn't probe again.
    last_asked: Option<u64>,
    /// The answers: whether each marker was in front of the points.
    visible: HashMap<u64, bool>,
}

/// A buffer reused across frames, grown when needed.
struct GrowingBuffer {
    buffer: wgpu::Buffer,
    /// In items, not bytes.
    capacity: usize,
}

impl Viewport {
    /// Draws `discs` in the next draw, after eye-dome lighting, hidden where
    /// the points are in front of them, and reads back the points' depth
    /// under each of `probes` to answer [`Viewport::marker_visible`] once
    /// the GPU is done. Nothing is drawn or copied for empty lists, so a view
    /// without markers renders as it always has.
    pub fn set_markers(&mut self, discs: Vec<MarkerDisc>, probes: Vec<DepthProbe>) {
        self.markers = discs;
        self.probes.wanted = probes;
    }

    /// Whether the marker `key` was in front of the points when last probed:
    /// `None` until an answer has come back.
    pub fn marker_visible(&self, key: u64) -> Option<bool> {
        self.probes.visible.get(&key).copied()
    }

    /// Whether probes are still on the GPU, so another frame will bring
    /// their answers.
    pub fn is_probing(&self) -> bool {
        !self.probes.in_flight.is_empty()
    }

    /// Finds the point drawn at `pixel` (physical pixels from the top left)
    /// in the next draw, and keeps finding it in later draws while the
    /// view changes, until asked for another pixel or `None`. The answer
    /// comes back a frame or so later, in [`Viewport::pick`]: the point
    /// nearest the eye whose disc covers the pixel's centre, of those drawn
    /// (so not of hidden classes, filtered out or outside the clip), or
    /// none.
    pub fn request_pick(&mut self, pixel: Option<[u32; 2]>) {
        self.picking.wanted = pixel;
    }

    /// The last pick's answer, if any has come back. Check it's still
    /// under the pointer with [`PointPick::under`]: the view may have moved
    /// since.
    pub fn pick(&self) -> Option<&PointPick> {
        self.picking.answer.as_ref()
    }

    /// Whether a pick is still on the GPU, so another frame will bring its
    /// answer.
    pub fn is_picking(&self) -> bool {
        self.picking.drawn.is_some() || self.picking.reading.is_some()
    }
}

struct NodeBuffer {
    positions: wgpu::Buffer,
    /// `None` when the file has no colour.
    colors: Option<wgpu::Buffer>,
    /// Each point's LAS class, and its flags above it: see [`class_bits`].
    classes: wgpu::Buffer,
    /// Heights to draw at instead of Z, from extra dimensions.
    heights: PerHeight<Option<wgpu::Buffer>>,
    /// The values of the dimension being coloured by when the node was
    /// loaded, if any.
    scalar: Option<ScalarBuffer>,
    /// The values of the dimensions being filtered by when the node was
    /// loaded, if any.
    filters: Option<FilterBuffer>,
    count: u32,
    /// [`lod::PointSpread::spacing`] of the node's points.
    spacing: f32,
    /// [`lod::PointSpread::occupancy`] of the node's points.
    occupancy: u64,
    last_drawn: u64,
}

/// Where a point's [`lod::PointSpread::flags`] are in its class bits on the
/// GPU: above the class, which takes the low 8. `points.wgsl` has the same.
const FLAGS_SHIFT: u32 = 8;

/// What a node's class buffer holds: each point's class, plus its
/// [`lod::PointSpread::flags`] from [`FLAGS_SHIFT`] up. Only a node with
/// flags set (most have some) needs a copy.
fn class_bits<'a>(classes: &'a [u32], flags: &[u8]) -> Cow<'a, [u32]> {
    if flags.iter().all(|flags| *flags == 0) {
        return Cow::Borrowed(classes);
    }
    let bits = classes
        .iter()
        .zip(flags)
        .map(|(class, flags)| class | u32::from(*flags) << FLAGS_SHIFT)
        .collect();
    Cow::Owned(bits)
}

/// A node's values of one dimension, on the GPU: see [`crate::dimensions::NodeScalar`].
struct ScalarBuffer {
    dimension: ScalarDimension,
    offset: f64,
    values: wgpu::Buffer,
}

/// A node's values of the dimensions filtered by, on the GPU: see
/// [`FilterColumn`].
struct FilterBuffer {
    /// What each component of `values` holds.
    columns: Vec<FilterColumnInfo>,
    /// [`interleave_filter_values`].
    values: wgpu::Buffer,
}

impl NodeBuffer {
    /// The node's values of `dimension`, if it was decoded with them.
    fn scalar_of(&self, dimension: Option<&DimensionStyle>) -> Option<&ScalarBuffer> {
        let dimension = &dimension?.dimension;
        self.scalar
            .as_ref()
            .filter(|scalar| scalar.dimension == *dimension)
    }

    /// What the node's filter columns hold: none if it was loaded without.
    fn filter_columns(&self) -> &[FilterColumnInfo] {
        self.filters
            .as_ref()
            .map_or(&[], |filters| &filters.columns)
    }
}

/// The eight pipelines that draw points: one per colouring, each with the
/// points at their Z or lifted to a separate height (see `points.wgsl`).
struct PointPipelines {
    height: wgpu::RenderPipeline,
    rgb: wgpu::RenderPipeline,
    class: wgpu::RenderPipeline,
    dimension: wgpu::RenderPipeline,
    /// The same, drawing points at a separate height buffer instead of Z.
    height_lifted: wgpu::RenderPipeline,
    rgb_lifted: wgpu::RenderPipeline,
    class_lifted: wgpu::RenderPipeline,
    dimension_lifted: wgpu::RenderPipeline,
}

/// Where each kind of value a point pipeline reads is bound: positions in
/// slot 0, the colouring's values in 1, lifted heights in 2, filter values
/// in 3 and classes in 4. Every pipeline reads the classes: besides the
/// class, which colouring by class needs, they flag lone points, which
/// adaptive sizes draw smaller (see [`class_bits`]).
struct PointBuffers<'a> {
    position: wgpu::VertexBufferLayout<'a>,
    color: wgpu::VertexBufferLayout<'a>,
    class: wgpu::VertexBufferLayout<'a>,
    scalar: wgpu::VertexBufferLayout<'a>,
    height: wgpu::VertexBufferLayout<'a>,
    filter: wgpu::VertexBufferLayout<'a>,
}

impl PointPipelines {
    /// The plain pipelines, or with `filtered` the `_filtered` ones, which
    /// also read filter values and drop the points that fail.
    fn new(
        device: &wgpu::Device,
        layout: &wgpu::PipelineLayout,
        shader: &wgpu::ShaderModule,
        buffers: &PointBuffers<'_>,
        filtered: bool,
    ) -> Self {
        let pipeline = |colouring: &str, values: Option<&wgpu::VertexBufferLayout>, lifted| {
            let variant = PointVariant {
                colouring,
                values,
                lifted,
                filtered,
                pick: false,
            };
            point_pipeline(device, layout, shader, buffers, variant)
        };
        Self {
            height: pipeline("height", None, false),
            rgb: pipeline("rgb", Some(&buffers.color), false),
            class: pipeline("class", None, false),
            dimension: pipeline("dimension", Some(&buffers.scalar), false),
            height_lifted: pipeline("height", None, true),
            rgb_lifted: pipeline("rgb", Some(&buffers.color), true),
            class_lifted: pipeline("class", None, true),
            dimension_lifted: pipeline("dimension", Some(&buffers.scalar), true),
        }
    }

    /// The pipeline for points coloured `color`, `lifted` or not. Colouring
    /// by a dimension needs the node's values of it (`has_scalar`); without
    /// them the height pipeline draws it grey (its uniforms say so; see
    /// [`ScalarUniforms`]).
    fn pick(&self, color: PointColor, lifted: bool, has_scalar: bool) -> &wgpu::RenderPipeline {
        match (color, lifted) {
            (PointColor::Dimension, false) if has_scalar => &self.dimension,
            (PointColor::Dimension, true) if has_scalar => &self.dimension_lifted,
            (PointColor::Height | PointColor::Dimension | PointColor::Missing, false) => {
                &self.height
            }
            (PointColor::Height | PointColor::Dimension | PointColor::Missing, true) => {
                &self.height_lifted
            }
            (PointColor::Rgb { .. }, false) => &self.rgb,
            (PointColor::Rgb { .. }, true) => &self.rgb_lifted,
            (PointColor::Classification, false) => &self.class,
            (PointColor::Classification, true) => &self.class_lifted,
        }
    }
}

/// Which of `points.wgsl`'s vertex entry points a point pipeline runs, and
/// whether it draws colours (`fs_main`) or which point is where
/// (`fs_pick`, into [`PICK_FORMAT`]).
struct PointVariant<'a> {
    colouring: &'a str,
    /// The colouring's values, bound in slot 1, if it reads any.
    values: Option<&'a wgpu::VertexBufferLayout<'a>>,
    lifted: bool,
    filtered: bool,
    pick: bool,
}

fn point_pipeline(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    buffers: &PointBuffers<'_>,
    variant: PointVariant<'_>,
) -> wgpu::RenderPipeline {
    let lifted_suffix = if variant.lifted { "_lifted" } else { "" };
    let filtered_suffix = if variant.filtered { "_filtered" } else { "" };
    let name = format!("{}{lifted_suffix}{filtered_suffix}", variant.colouring);
    // A slot with no buffer leaves the others where the shader expects them.
    let mut slots = vec![Some(buffers.position.clone()), variant.values.cloned()];
    if variant.lifted {
        slots.push(Some(buffers.height.clone()));
    }
    if variant.filtered {
        slots.resize(3, None);
        slots.push(Some(buffers.filter.clone()));
    }
    slots.resize(4, None);
    slots.push(Some(buffers.class.clone()));
    let (fragment, format, pick_suffix) = if variant.pick {
        ("fs_pick", PICK_FORMAT, "_pick")
    } else {
        ("fs_main", COLOR_FORMAT, "")
    };
    create_pipeline_into(
        device,
        PipelineConfig {
            label: &format!("{name}{pick_suffix}_pipeline"),
            layout,
            shader,
            vertex_entry: &format!("vs_{name}"),
            vertex_buffers: &slots,
            topology: wgpu::PrimitiveTopology::TriangleList,
            depth: Some(DepthTest {
                write: true,
                compare: wgpu::CompareFunction::Less,
            }),
            blend: None,
        },
        fragment,
        format,
    )
}

/// The pipelines the pick pass draws points with. Colour doesn't matter
/// there, only which points are drawn: colouring by class hides classes,
/// and the others draw every point, like the height pipeline does.
struct PickPipelines {
    height: wgpu::RenderPipeline,
    class: wgpu::RenderPipeline,
    height_lifted: wgpu::RenderPipeline,
    class_lifted: wgpu::RenderPipeline,
}

impl PickPipelines {
    fn new(
        device: &wgpu::Device,
        layout: &wgpu::PipelineLayout,
        shader: &wgpu::ShaderModule,
        buffers: &PointBuffers<'_>,
        filtered: bool,
    ) -> Self {
        let pipeline = |colouring: &str, values: Option<&wgpu::VertexBufferLayout>, lifted| {
            let variant = PointVariant {
                colouring,
                values,
                lifted,
                filtered,
                pick: true,
            };
            point_pipeline(device, layout, shader, buffers, variant)
        };
        Self {
            height: pipeline("height", None, false),
            class: pipeline("class", None, false),
            height_lifted: pipeline("height", None, true),
            class_lifted: pipeline("class", None, true),
        }
    }

    fn pick(&self, by_class: bool, lifted: bool) -> &wgpu::RenderPipeline {
        match (by_class, lifted) {
            (false, false) => &self.height,
            (true, false) => &self.class,
            (false, true) => &self.height_lifted,
            (true, true) => &self.class_lifted,
        }
    }
}

/// A viewport's per-node uniforms and the bind group that reads them.
struct NodeUniformBuffer {
    buffer: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
    /// How many nodes fit.
    capacity: usize,
}

/// Debug line vertices, reused across frames and grown when needed.
struct LineBuffer {
    buffer: wgpu::Buffer,
    capacity: usize,
}

/// The textures we draw into, recreated whenever the viewport size changes.
struct RenderTarget {
    size: [u32; 2],
    /// Kept, beside its view, to copy from in `capture`.
    color_texture: wgpu::Texture,
    color: wgpu::TextureView,
    depth: wgpu::TextureView,
    edl_bind_group: wgpu::BindGroup,
    /// `depth`, for the markers and their probes.
    depth_read_bind_group: wgpu::BindGroup,
    /// Whether `Viewport::texture_id` points at this target's colour yet.
    registered: bool,
}

/// What each cloud is drawn into on its own, to compare them.
struct DifferenceTargets {
    size: [u32; 2],
    /// Colour is drawn but not used: the point pipelines need somewhere to
    /// draw it.
    color: PerCloud<wgpu::TextureView>,
    depth: PerCloud<wgpu::TextureView>,
    /// Reads both depths.
    bind_group: wgpu::BindGroup,
}

impl PointRenderer {
    /// A renderer for the viewer window, whose images egui can show.
    pub fn new(render_state: &egui_wgpu::RenderState) -> Self {
        Self::with_device(
            render_state.device.clone(),
            render_state.queue.clone(),
            Some(render_state.renderer.clone()),
        )
    }

    /// A renderer without a window, which can only `capture`.
    pub fn headless(device: wgpu::Device, queue: wgpu::Queue) -> Self {
        Self::with_device(device, queue, None)
    }

    fn with_device(
        device: wgpu::Device,
        queue: wgpu::Queue,
        egui_renderer: Option<Arc<RwLock<egui_wgpu::Renderer>>>,
    ) -> Self {
        let device = &device;

        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("bind_group_layout"),
            entries: &[uniform_layout_entry(0, wgpu::ShaderStages::VERTEX)],
        });
        // A uniform buffer at a dynamic offset gives each draw its node's
        // values, and works on every backend and adapter (immediates need an
        // optional feature, which WebGPU and some GL drivers lack).
        let node_bind_group_layout =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("node_bind_group_layout"),
                entries: &[wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: true,
                        min_binding_size: wgpu::BufferSize::new(size_of::<NodeUniforms>() as u64),
                    },
                    count: None,
                }],
            });
        let node_stride = (size_of::<NodeUniforms>() as u64).next_multiple_of(u64::from(
            device.limits().min_uniform_buffer_offset_alignment,
        ));
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("point_pipeline_layout"),
            bind_group_layouts: &[Some(&bind_group_layout), Some(&node_bind_group_layout)],
            immediate_size: 0,
        });
        let line_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("line_pipeline_layout"),
            bind_group_layouts: &[Some(&bind_group_layout)],
            immediate_size: 0,
        });

        // One position (and colour) per *instance*: every point reuses the
        // same 6 quad vertices, so the GPU steps these buffers per point.
        let position_attributes = wgpu::vertex_attr_array![0 => Float32x3];
        let color_attributes = wgpu::vertex_attr_array![1 => Unorm16x4];
        let class_attributes = wgpu::vertex_attr_array![4 => Uint32];
        let scalar_attributes = wgpu::vertex_attr_array![1 => Float32];
        let height_attributes = wgpu::vertex_attr_array![2 => Float32];
        let filter_attributes = wgpu::vertex_attr_array![3 => Float32x4];
        let per_point = |array_stride: usize, attributes| wgpu::VertexBufferLayout {
            array_stride: array_stride as u64,
            step_mode: wgpu::VertexStepMode::Instance,
            attributes,
        };
        let point_buffers = PointBuffers {
            position: per_point(size_of::<[f32; 3]>(), &position_attributes),
            color: per_point(size_of::<[u16; 4]>(), &color_attributes),
            class: per_point(size_of::<u32>(), &class_attributes),
            scalar: per_point(size_of::<f32>(), &scalar_attributes),
            height: per_point(size_of::<f32>(), &height_attributes),
            filter: per_point(size_of::<[f32; 4]>(), &filter_attributes),
        };
        let points_shader = device.create_shader_module(wgpu::include_wgsl!("points.wgsl"));
        let point_pipelines =
            PointPipelines::new(device, &layout, &points_shader, &point_buffers, false);
        let filtered_point_pipelines =
            PointPipelines::new(device, &layout, &points_shader, &point_buffers, true);
        let pick_pipelines = PerFilter {
            plain: PickPipelines::new(device, &layout, &points_shader, &point_buffers, false),
            filtered: PickPipelines::new(device, &layout, &points_shader, &point_buffers, true),
        };

        let line_attributes = wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x4];
        let line_pipeline = create_pipeline(
            device,
            PipelineConfig {
                label: "line_pipeline",
                layout: &line_layout,
                shader: &device.create_shader_module(wgpu::include_wgsl!("lines.wgsl")),
                vertex_entry: "vs_main",
                vertex_buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: size_of::<LineVertex>() as u64,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &line_attributes,
                })],
                topology: wgpu::PrimitiveTopology::LineList,
                // Hidden behind points, but they don't hide each other.
                depth: Some(DepthTest {
                    write: false,
                    compare: wgpu::CompareFunction::LessEqual,
                }),
                blend: Some(wgpu::BlendState::ALPHA_BLENDING),
            },
        );

        let edl_bind_group_layout =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("edl_bind_group_layout"),
                entries: &[
                    uniform_layout_entry(0, wgpu::ShaderStages::FRAGMENT),
                    wgpu::BindGroupLayoutEntry {
                        binding: 1,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Texture {
                            // A depth format may be read as unfilterable float,
                            // which, unlike `Depth`, also works on the GL backend.
                            sample_type: wgpu::TextureSampleType::Float { filterable: false },
                            view_dimension: wgpu::TextureViewDimension::D2,
                            multisampled: false,
                        },
                        count: None,
                    },
                ],
            });
        let edl_pipeline = create_pipeline(
            device,
            PipelineConfig {
                label: "edl_pipeline",
                layout: &device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                    label: Some("edl_pipeline_layout"),
                    bind_group_layouts: &[Some(&edl_bind_group_layout)],
                    immediate_size: 0,
                }),
                shader: &device.create_shader_module(wgpu::include_wgsl!("edl.wgsl")),
                vertex_entry: "vs_main",
                vertex_buffers: &[],
                topology: wgpu::PrimitiveTopology::TriangleList,
                depth: None,
                blend: Some(MULTIPLY_BLEND),
            },
        );

        let depth_read_entry = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: false },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let difference_bind_group_layout =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("difference_bind_group_layout"),
                entries: &[
                    uniform_layout_entry(0, wgpu::ShaderStages::FRAGMENT),
                    depth_read_entry(1),
                    depth_read_entry(2),
                ],
            });
        let difference_pipeline = create_pipeline(
            device,
            PipelineConfig {
                label: "difference_pipeline",
                layout: &device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                    label: Some("difference_pipeline_layout"),
                    bind_group_layouts: &[Some(&difference_bind_group_layout)],
                    immediate_size: 0,
                }),
                shader: &device.create_shader_module(wgpu::include_wgsl!("difference.wgsl")),
                vertex_entry: "vs_main",
                vertex_buffers: &[],
                topology: wgpu::PrimitiveTopology::TriangleList,
                // Writes the nearer cloud's depth wherever either draws.
                depth: Some(DepthTest {
                    write: true,
                    compare: wgpu::CompareFunction::Always,
                }),
                blend: None,
            },
        );

        // The points' depth, for the markers and their probes to read.
        let depth_read_bind_group_layout =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("depth_read_bind_group_layout"),
                entries: &[depth_read_entry(0)],
            });

        let marker_attributes =
            wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32, 2 => Unorm8x4];
        let marker_pipeline = create_pipeline(
            device,
            PipelineConfig {
                label: "marker_pipeline",
                layout: &device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                    label: Some("marker_pipeline_layout"),
                    bind_group_layouts: &[
                        Some(&bind_group_layout),
                        Some(&depth_read_bind_group_layout),
                    ],
                    immediate_size: 0,
                }),
                shader: &device.create_shader_module(wgpu::include_wgsl!("markers.wgsl")),
                vertex_entry: "vs_main",
                vertex_buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: size_of::<MarkerDisc>() as u64,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &marker_attributes,
                })],
                topology: wgpu::PrimitiveTopology::TriangleList,
                // The shader tests the depth itself, reading it round each
                // pixel; drawn in order over each other.
                depth: None,
                blend: Some(wgpu::BlendState::ALPHA_BLENDING),
            },
        );

        let grid_bind_group_layout =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("grid_bind_group_layout"),
                entries: &[uniform_layout_entry(0, wgpu::ShaderStages::FRAGMENT)],
            });
        let grid_pipeline = create_pipeline(
            device,
            PipelineConfig {
                label: "grid_pipeline",
                layout: &device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                    label: Some("grid_pipeline_layout"),
                    bind_group_layouts: &[
                        Some(&grid_bind_group_layout),
                        Some(&depth_read_bind_group_layout),
                    ],
                    immediate_size: 0,
                }),
                shader: &device.create_shader_module(wgpu::include_wgsl!("grid.wgsl")),
                vertex_entry: "vs_main",
                vertex_buffers: &[],
                topology: wgpu::PrimitiveTopology::TriangleList,
                // The shader reads the depth itself, drawing only where no
                // point is, and leaves it as it is.
                depth: None,
                blend: Some(wgpu::BlendState::ALPHA_BLENDING),
            },
        );

        let probe_shader = device.create_shader_module(wgpu::include_wgsl!("probes.wgsl"));
        let probe_attributes = wgpu::vertex_attr_array![0 => Float32x2, 1 => Uint32x2];
        let probe_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("probe_pipeline"),
            layout: Some(
                &device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                    label: Some("probe_pipeline_layout"),
                    bind_group_layouts: &[Some(&depth_read_bind_group_layout)],
                    immediate_size: 0,
                }),
            ),
            vertex: wgpu::VertexState {
                module: &probe_shader,
                entry_point: Some("vs_main"),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: size_of::<ProbeVertex>() as u64,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &probe_attributes,
                })],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            },
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::PointList,
                ..wgpu::PrimitiveState::default()
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &probe_shader,
                entry_point: Some("fs_main"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: PROBE_FORMAT,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            }),
            multiview_mask: None,
            cache: None,
        });

        let rasters = RasterRenderer::new(
            device,
            &queue,
            &depth_read_bind_group_layout,
            COLOR_FORMAT,
            DEPTH_FORMAT,
        );
        Self {
            device: device.clone(),
            queue,
            egui_renderer,
            point_pipelines,
            filtered_point_pipelines,
            pick_pipelines,
            line_pipeline,
            edl_pipeline,
            marker_pipeline,
            grid_pipeline,
            grid_bind_group_layout,
            probe_pipeline,
            depth_read_bind_group_layout,
            difference_pipeline,
            difference_bind_group_layout,
            bind_group_layout,
            node_bind_group_layout,
            node_stride,
            octree_shapes: HashMap::new(),
            edl_bind_group_layout,
            nodes: HashMap::new(),
            resident_points: 0,
            lines: None,
            z_range: [0.0, 1.0],
            class_colors: classification::palette(),
            frame: 0,
            rasters,
        }
    }

    pub fn create_viewport(&self) -> Viewport {
        let device = &self.device;
        let uniform_buffer = create_uniform_buffer(device, "uniforms", size_of::<Uniforms>());
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("bind_group"),
            layout: &self.bind_group_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform_buffer.as_entire_binding(),
            }],
        });
        let grid_uniform_buffer =
            create_uniform_buffer(device, "grid_uniforms", size_of::<grid::GridUniforms>());
        let grid_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("grid_bind_group"),
            layout: &self.grid_bind_group_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: grid_uniform_buffer.as_entire_binding(),
            }],
        });
        Viewport {
            uniform_buffer,
            bind_group,
            grid_uniform_buffer,
            grid_bind_group,
            nodes: self.create_node_uniforms(64),
            edl_uniform_buffer: create_uniform_buffer(
                device,
                "edl_uniforms",
                size_of::<EdlUniforms>(),
            ),
            difference_uniform_buffer: create_uniform_buffer(
                device,
                "difference_uniforms",
                size_of::<DifferenceUniforms>(),
            ),
            target: None,
            difference: None,
            texture_id: None,
            markers: Vec::new(),
            marker_buffer: None,
            probes: Probes::default(),
            picking: Picking::default(),
            rasters: self.rasters.create_viewport(),
        }
    }

    /// The largest image `capture` can draw, each way.
    pub fn max_image_size(&self) -> u32 {
        self.device.limits().max_texture_dimension_2d
    }

    fn create_node_uniforms(&self, capacity: usize) -> NodeUniformBuffer {
        let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("node_uniforms"),
            size: self.node_stride * capacity as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("node_bind_group"),
            layout: &self.node_bind_group_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                // One node's worth, moved along by the dynamic offset.
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: &buffer,
                    offset: 0,
                    size: wgpu::BufferSize::new(size_of::<NodeUniforms>() as u64),
                }),
            }],
        });
        NodeUniformBuffer {
            buffer,
            bind_group,
            capacity,
        }
    }

    pub fn set_z_range(&mut self, z_range: [f32; 2]) {
        self.z_range = z_range;
    }

    /// Chooses the raster tiles `viewport`'s next draw draws `layers` with,
    /// seen by `camera` at `size` pixels and clipped to `clip`, and returns
    /// those still to load. An empty list draws none, as a view always has.
    pub fn prepare_rasters(
        &mut self,
        viewport: &mut Viewport,
        layers: &[RasterLayerDraw<'_>],
        camera: &OrbitCamera,
        size: [u32; 2],
        clip: Option<Footprint>,
    ) -> RasterWants {
        let size = [size[0].max(1), size[1].max(1)];
        self.rasters
            .prepare(&mut viewport.rasters, layers, camera, size, clip)
    }

    /// Uploads tile `key` of raster layer `layer`.
    pub fn insert_raster_tile(&mut self, layer: LayerId, key: TileKey, tile: &TileData) {
        self.rasters.insert_tile(layer, key, tile);
    }

    /// Drops raster layer `layer`'s tiles, for closing it.
    pub fn clear_raster(&mut self, layer: LayerId) {
        self.rasters.clear_layer(layer);
    }

    /// The lowest and highest height in raster layer `layer`'s loaded
    /// tiles, if it's heights and any have loaded.
    pub fn raster_height_range(&self, layer: LayerId) -> Option<(f32, f32)> {
        self.rasters.height_range(layer)
    }

    /// The octree of `cloud`, which adaptive point sizes are worked out
    /// from. Set it when a cloud opens.
    pub fn set_octree_shape(&mut self, cloud: LayerId, shape: lod::OctreeShape) {
        self.octree_shapes.insert(cloud, shape);
    }

    /// The octree of `cloud`, as set when it opened.
    fn octree_shape(&self, cloud: LayerId) -> lod::OctreeShape {
        self.octree_shapes.get(&cloud).copied().unwrap_or_default()
    }

    /// Whether node `id` is loaded with what's needed to draw it: the values
    /// of `dimension`, if it's being coloured by one, and of each of
    /// `filters`, the dimensions its cloud is filtered by. Until it is, it's
    /// drawn grey (colouring by a dimension) or with only the filters it has
    /// the values of.
    pub fn has_node_with(
        &self,
        id: &NodeId,
        dimension: Option<&ScalarDimension>,
        filters: &[FilterDimension],
    ) -> bool {
        self.nodes.get(id).is_some_and(|node| {
            let coloured = dimension.is_none_or(|dimension| {
                node.scalar
                    .as_ref()
                    .is_some_and(|scalar| scalar.dimension == *dimension)
            });
            let columns = node.filter_columns();
            let filtered = filters
                .iter()
                .all(|wanted| columns.iter().any(|column| column.dimension == *wanted));
            coloured && filtered
        })
    }

    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    pub fn resident_points(&self) -> u64 {
        self.resident_points
    }

    /// Uploads a node the loader decoded, replacing any previous copy.
    pub fn insert_node(&mut self, id: NodeId, data: &NodeData) {
        let points = &data.points;
        let positions = &points.positions;
        let device = &self.device;
        let upload = |label, contents: &[u8]| {
            device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some(label),
                contents,
                // COPY_SRC so a picked point's values can be read back.
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_SRC,
            })
        };
        let filters = (!data.filters.is_empty()).then(|| {
            let values = interleave_filter_values(&data.filters, positions.len());
            FilterBuffer {
                columns: data
                    .filters
                    .iter()
                    .take(MAX_FILTERS)
                    .map(|column| FilterColumnInfo {
                        dimension: column.dimension.clone(),
                        offset: column.offset,
                    })
                    .collect(),
                values: upload("node_filter_values", bytemuck::cast_slice(&values)),
            }
        });
        let node = NodeBuffer {
            positions: upload("node_positions", bytemuck::cast_slice(positions)),
            colors: data
                .colors
                .as_ref()
                .map(|colors| upload("node_colors", bytemuck::cast_slice(colors))),
            classes: upload(
                "node_classes",
                bytemuck::cast_slice(&class_bits(&data.classes, &data.spread.flags)),
            ),
            heights: points.extra_heights.map(|_, heights| {
                heights
                    .as_ref()
                    .map(|heights| upload("node_heights", bytemuck::cast_slice(heights)))
            }),
            scalar: data.scalar.as_ref().map(|scalar| ScalarBuffer {
                dimension: scalar.dimension.clone(),
                offset: scalar.offset,
                values: upload("node_scalar", bytemuck::cast_slice(&scalar.values)),
            }),
            filters,
            count: positions.len() as u32,
            spacing: data.spread.spacing,
            occupancy: data.spread.occupancy,
            // Count as just drawn, so a node isn't evicted before its first frame.
            last_drawn: self.frame,
        };
        self.resident_points += u64::from(node.count);
        if let Some(previous) = self.nodes.insert(id, node) {
            self.resident_points -= u64::from(previous.count);
        }
    }

    /// Drops every node, of every cloud.
    pub fn clear_nodes(&mut self) {
        self.nodes.clear();
        self.resident_points = 0;
    }

    /// Drops the nodes of `cloud`, for closing or reopening it.
    pub fn clear_cloud(&mut self, cloud: LayerId) {
        let resident = &mut self.resident_points;
        self.nodes.retain(|id, node| {
            let other = id.cloud != cloud;
            if !other {
                *resident -= u64::from(node.count);
            }
            other
        });
    }

    /// Frees the least recently drawn nodes of either cloud, except those
    /// in `keep`, until at most `max_points` are resident. Returns the
    /// evicted nodes.
    pub fn evict_to_budget(&mut self, max_points: u64, keep: &HashSet<NodeId>) -> Vec<NodeId> {
        if self.resident_points <= max_points {
            return Vec::new();
        }
        let cached = self
            .nodes
            .iter()
            .filter(|(id, _)| !keep.contains(id))
            .map(|(id, node)| CachedNode {
                id: *id,
                last_drawn: node.last_drawn,
                count: node.count,
            })
            .collect();
        let evicted = choose_evictions(cached, self.resident_points, max_points);
        for id in &evicted {
            if let Some(node) = self.nodes.remove(id) {
                self.resident_points -= u64::from(node.count);
            }
        }
        evicted
    }

    /// Draws the `visible` nodes that are loaded, then `lines` on top, into
    /// `viewport` at `size` physical pixels. Returns the texture to show.
    ///
    /// Panics if the renderer was made with `headless`.
    pub fn render(
        &mut self,
        viewport: &mut Viewport,
        size: [u32; 2],
        camera: &OrbitCamera,
        style: &PointStyle,
        visible: &[NodeId],
        lines: &[LineVertex],
    ) -> egui::TextureId {
        self.draw(viewport, size, camera, style, visible, lines);
        self.register_texture(viewport)
    }

    /// Draws like `render`, without lines, then reads the image back, waiting
    /// for the GPU. Errors if `size` is bigger than `max_image_size`.
    pub fn capture(
        &mut self,
        viewport: &mut Viewport,
        size: [u32; 2],
        camera: &OrbitCamera,
        style: &PointStyle,
        visible: &[NodeId],
    ) -> Result<Image, String> {
        let max = self.max_image_size();
        if size.iter().any(|&side| side == 0 || side > max) {
            return Err(format!(
                "can't render {} × {} pixels: each side must be 1 to {max}",
                size[0], size[1]
            ));
        }
        self.draw(viewport, size, camera, style, visible, &[]);
        let target = viewport.target.as_ref().expect("draw creates the target");
        self.read_back(&target.color_texture, size)
    }

    /// Copies a colour texture into memory, dropping the row padding the copy needs.
    fn read_back(
        &self,
        texture: &wgpu::Texture,
        [width, height]: [u32; 2],
    ) -> Result<Image, String> {
        let row_bytes = width * 4;
        let padded_row_bytes = row_bytes.next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("capture"),
            size: u64::from(padded_row_bytes) * u64::from(height),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("capture_encoder"),
            });
        encoder.copy_texture_to_buffer(
            texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded_row_bytes),
                    rows_per_image: None,
                },
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        self.queue.submit([encoder.finish()]);

        let slice = buffer.slice(..);
        // The callback runs inside `poll`, which blocks until the copy is done.
        slice.map_async(wgpu::MapMode::Read, |_| {});
        self.device
            .poll(wgpu::PollType::wait_indefinitely())
            .map_err(|e| format!("the GPU failed while reading back the image: {e}"))?;
        let mapped = slice
            .get_mapped_range()
            .map_err(|e| format!("couldn't read back the image: {e}"))?;
        let rgba = mapped
            .chunks_exact(padded_row_bytes as usize)
            .flat_map(|row| &row[..row_bytes as usize])
            .copied()
            .collect();
        Ok(Image {
            width,
            height,
            rgba,
        })
    }

    /// Points `viewport.texture_id` at its target's colour texture, which
    /// changes whenever the target is rebuilt.
    fn register_texture(&self, viewport: &mut Viewport) -> egui::TextureId {
        let egui_renderer = self
            .egui_renderer
            .as_ref()
            .expect("a headless renderer can't show images in egui");
        let target = viewport.target.as_mut().expect("draw creates the target");
        if let Some(id) = viewport.texture_id
            && target.registered
        {
            return id;
        }
        // The texture maps 1:1 to screen pixels, so no filtering is needed.
        let mut egui_renderer = egui_renderer.write();
        let id = match viewport.texture_id {
            Some(id) => {
                egui_renderer.update_egui_texture_from_wgpu_texture(
                    &self.device,
                    &target.color,
                    wgpu::FilterMode::Nearest,
                    id,
                );
                id
            }
            None => egui_renderer.register_native_texture(
                &self.device,
                &target.color,
                wgpu::FilterMode::Nearest,
            ),
        };
        target.registered = true;
        viewport.texture_id = Some(id);
        id
    }

    /// Draws the `visible` nodes that are loaded, then `lines` on top, into
    /// `viewport`'s target, rebuilt at `size` if needed.
    fn draw(
        &mut self,
        viewport: &mut Viewport,
        size: [u32; 2],
        camera: &OrbitCamera,
        style: &PointStyle,
        visible: &[NodeId],
        lines: &[LineVertex],
    ) {
        let size = [size[0].max(1), size[1].max(1)];
        // Take the target out, reuse or rebuild it, then put it back below.
        let target = match viewport.target.take() {
            Some(target) if target.size == size => target,
            _ => self.create_target(size, &viewport.edl_uniform_buffer),
        };

        self.frame += 1;
        for id in visible {
            if let Some(node) = self.nodes.get_mut(id) {
                node.last_drawn = self.frame;
            }
        }
        self.upload_lines(lines);
        self.read_probes(viewport);
        self.read_pick(&mut viewport.picking);
        self.upload_markers(viewport);
        self.write_uniforms(viewport, size, camera, style);
        let drawable: Vec<NodeId> = visible
            .iter()
            .filter(|id| self.nodes.get(id).is_some_and(|node| node.count > 0))
            .copied()
            .collect();
        let filtered = self.write_node_uniforms(viewport, &drawable, style);
        // Each node's uniforms are at its place in `drawable`.
        let draws: Vec<NodeDraw> = drawable
            .iter()
            .zip(filtered)
            .enumerate()
            .map(|(uniforms, (&id, filtered))| NodeDraw {
                id,
                slot: style.slot_of(id.cloud),
                uniforms,
                filtered,
            })
            .collect();

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("point_encoder"),
            });

        let background = background_color(style.background);
        if style.difference.is_some() {
            self.difference_passes(&mut encoder, viewport, &target, background, style, &draws);
        } else {
            let points_target = PointTarget {
                color: &target.color,
                depth: &target.depth,
                background,
            };
            self.point_pass(
                &mut encoder,
                viewport,
                points_target,
                PassColors {
                    colors: style.color,
                    dimension: style.dimension.as_ref(),
                },
                style.height,
                &draws,
            );
        }
        let picking = self.pick_pass(&mut encoder, viewport, size, camera, style, &draws);

        // After the points (or the difference pass, which writes their
        // depth), so it can draw only where none is, and before eye-dome
        // lighting, which then outlines the points over it as over the
        // background. With rasters, after them instead, over them.
        let rasters = viewport.rasters.has_draws();
        if !rasters {
            self.grid_pass(&mut encoder, viewport, &target, camera, size, style);
        }

        if style.edl.is_some() {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("edl_pass"),
                color_attachments: &[Some(color_attachment(&target.color, wgpu::LoadOp::Load))],
                depth_stencil_attachment: None,
                occlusion_query_set: None,
                timestamp_writes: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&self.edl_pipeline);
            pass.set_bind_group(0, &target.edl_bind_group, &[]);
            pass.draw(0..3, 0..1);
        }

        // After eye-dome lighting, which so neither shades them nor sees
        // them, as they leave the points' depth alone.
        if rasters {
            self.rasters.pass(
                &mut encoder,
                &mut viewport.rasters,
                &target.color,
                &target.depth_read_bind_group,
                size,
                camera,
                self.z_range,
                clip_uniforms(style.clip),
            );
            self.grid_pass(&mut encoder, viewport, &target, camera, size, style);
        }

        if let Some(marker_buffer) = viewport
            .marker_buffer
            .as_ref()
            .filter(|_| !viewport.markers.is_empty())
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("marker_pass"),
                color_attachments: &[Some(color_attachment(&target.color, wgpu::LoadOp::Load))],
                depth_stencil_attachment: None,
                occlusion_query_set: None,
                timestamp_writes: None,
                multiview_mask: None,
            });
            pass.set_bind_group(0, &viewport.bind_group, &[]);
            pass.set_bind_group(1, &target.depth_read_bind_group, &[]);
            pass.set_pipeline(&self.marker_pipeline);
            pass.set_vertex_buffer(0, marker_buffer.buffer.slice(..));
            pass.draw(0..VERTICES_PER_POINT, 0..viewport.markers.len() as u32);
        }
        // Before the line pass, which discards the depth.
        let probing =
            self.read_depth_under_probes(&mut encoder, viewport, &target, &drawable, style);

        if let Some(line_buffer) = self.lines.as_ref().filter(|_| !lines.is_empty()) {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("line_pass"),
                color_attachments: &[Some(color_attachment(&target.color, wgpu::LoadOp::Load))],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &target.depth,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Discard,
                    }),
                    stencil_ops: None,
                }),
                occlusion_query_set: None,
                timestamp_writes: None,
                multiview_mask: None,
            });
            pass.set_bind_group(0, &viewport.bind_group, &[]);
            pass.set_pipeline(&self.line_pipeline);
            pass.set_vertex_buffer(0, line_buffer.buffer.slice(..));
            pass.draw(0..lines.len() as u32, 0..1);
        }

        // egui submits its own work later on the same queue, so this draw is
        // guaranteed to finish before egui samples the texture.
        let submitted = self.queue.submit([encoder.finish()]);
        if probing && let Some(readback) = &viewport.probes.readback {
            let mapped = viewport.probes.mapped.clone();
            readback
                .slice(..)
                .map_async(wgpu::MapMode::Read, move |result| {
                    if result.is_ok() {
                        mapped.store(true, Ordering::Release);
                    }
                });
        }
        if picking && let Some(resources) = &viewport.picking.resources {
            map_when_done(&resources.ids_readback, &resources.ids_mapped);
            viewport.picking.submitted = Some(submitted);
        }
        viewport.target = Some(target);
    }

    /// Draws the grid where no point is, if `style` has one and the view is
    /// orthographic.
    fn grid_pass(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        viewport: &Viewport,
        target: &RenderTarget,
        camera: &OrbitCamera,
        size: [u32; 2],
        style: &PointStyle,
    ) {
        let grid = style
            .grid
            .as_ref()
            .and_then(|grid| grid::uniforms(camera, size, grid));
        let Some(uniforms) = grid else {
            return;
        };
        self.queue.write_buffer(
            &viewport.grid_uniform_buffer,
            0,
            bytemuck::bytes_of(&uniforms),
        );
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("grid_pass"),
            color_attachments: &[Some(color_attachment(&target.color, wgpu::LoadOp::Load))],
            depth_stencil_attachment: None,
            occlusion_query_set: None,
            timestamp_writes: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&self.grid_pipeline);
        pass.set_bind_group(0, &viewport.grid_bind_group, &[]);
        pass.set_bind_group(1, &target.depth_read_bind_group, &[]);
        pass.draw(0..3, 0..1);
    }

    /// Draws the nodes in `draws` that could reach the wanted pick's pixel
    /// into the one-pixel pick target, as `fs_pick` does, and copies that
    /// pixel to its read-back buffer: unless no pick is wanted, the last is
    /// still on its way back, or nothing has changed since it. Returns
    /// whether it drew one.
    fn pick_pass(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        viewport: &mut Viewport,
        size: [u32; 2],
        camera: &OrbitCamera,
        style: &PointStyle,
        draws: &[NodeDraw],
    ) -> bool {
        let picking = &viewport.picking;
        let Some(pixel) = picking.wanted.filter(|[x, y]| *x < size[0] && *y < size[1]) else {
            return false;
        };
        if picking.drawn.is_some() {
            return false;
        }
        let aspect = size[0] as f32 / size[1] as f32;
        let view_projection = camera.view_projection(aspect);
        let asked = pick_signature(pixel, size, view_projection, draws, style);
        if picking.last_asked == Some(asked) {
            return false;
        }
        if viewport.picking.resources.is_none() {
            viewport.picking.resources = Some(self.create_pick_resources());
        }
        let picking = &mut viewport.picking;
        picking.last_asked = Some(asked);
        let resources = picking.resources.as_ref().expect("made above");

        let mut uniforms = self.point_uniforms(size, camera, style);
        let side = pick::PICK_SIDE_PX;
        uniforms.view_proj =
            (pick::pixel_matrix(pixel, size, side) * view_projection).to_cols_array_2d();
        // The target's pixels are the view's, so a point `d` across is `d`.
        uniforms.viewport_size = [side as f32; 2];
        self.queue
            .write_buffer(&resources.uniform_buffer, 0, bytemuck::bytes_of(&uniforms));

        // Points are never drawn bigger than this, and the target reaches
        // this far past the pixel.
        let radius_px = style.adaptive.map_or(style.size_px, |size| size.max_px) / 2.0
            + pick::PICK_REACH_PX as f32;
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("pick_pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &resources.color_view,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
                depth_slice: None,
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &resources.depth_view,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(1.0),
                    store: wgpu::StoreOp::Discard,
                }),
                stencil_ops: None,
            }),
            occlusion_query_set: None,
            timestamp_writes: None,
            multiview_mask: None,
        });
        pass.set_bind_group(0, &resources.bind_group, &[]);
        for draw in draws {
            let Some(node) = self.nodes.get(&draw.id) else {
                continue;
            };
            let cloud = draw.id.cloud;
            // The difference pass draws every class, like colouring by height.
            let color = match style.difference {
                Some(_) => PointColor::Height,
                None => style.color[style.slot_of(cloud)],
            };
            // As in `point_pass`, which can't draw such a node in RGB.
            if matches!(color, PointColor::Rgb { .. }) && node.colors.is_none() {
                continue;
            }
            let lifted = node.heights[style.height[style.slot_of(cloud)]].as_ref();
            // A lifted node's points aren't at their Z, so aren't in its
            // box; the others are, and a node whose box is nowhere near the
            // pixel needn't be drawn.
            let near = lifted.is_some()
                || pick::box_may_cover(
                    view_projection,
                    size,
                    pixel,
                    self.octree_shape(cloud).node_cube(&draw.id.key),
                    radius_px,
                );
            if !near {
                continue;
            }
            let by_class = color == PointColor::Classification;
            let filter_values = node.filters.as_ref().filter(|_| draw.filtered);
            let pipelines = self.pick_pipelines.get(filter_values.is_some());
            pass.set_pipeline(pipelines.pick(by_class, lifted.is_some()));
            let offset = (draw.uniforms as u64 * self.node_stride) as u32;
            pass.set_bind_group(1, &viewport.nodes.bind_group, &[offset]);
            pass.set_vertex_buffer(0, node.positions.slice(..));
            pass.set_vertex_buffer(4, node.classes.slice(..));
            if let Some(heights) = lifted {
                pass.set_vertex_buffer(2, heights.slice(..));
            }
            if let Some(filters) = filter_values {
                pass.set_vertex_buffer(3, filters.values.slice(..));
            }
            pass.draw(0..VERTICES_PER_POINT, 0..node.count);
        }
        drop(pass);
        encoder.copy_texture_to_buffer(
            resources.color.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &resources.ids_readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT),
                    rows_per_image: None,
                },
            },
            resources.color.size(),
        );
        picking.drawn = Some(PickDrawn {
            pixel,
            size,
            view_projection,
            nodes: draws.iter().map(|draw| draw.id).collect(),
        });
        true
    }

    fn create_pick_resources(&self) -> PickResources {
        let device = &self.device;
        let uniform_buffer = create_uniform_buffer(device, "pick_uniforms", size_of::<Uniforms>());
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("pick_bind_group"),
            layout: &self.bind_group_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform_buffer.as_entire_binding(),
            }],
        });
        let side = pick::PICK_SIDE_PX;
        let color = self.create_texture(
            "pick_ids",
            [side, side],
            PICK_FORMAT,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        );
        let color_view = color.create_view(&wgpu::TextureViewDescriptor::default());
        let depth_view = self
            .create_texture(
                "pick_depth",
                [side, side],
                DEPTH_FORMAT,
                wgpu::TextureUsages::RENDER_ATTACHMENT,
            )
            .create_view(&wgpu::TextureViewDescriptor::default());
        let readback = |label, size| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            })
        };
        PickResources {
            uniform_buffer,
            bind_group,
            color,
            color_view,
            depth_view,
            // A row of the target, 16 bytes a pixel, fits in one aligned row.
            ids_readback: readback(
                "pick_ids_readback",
                u64::from(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT * side),
            ),
            ids_mapped: Arc::default(),
            values_readback: readback("pick_values_readback", PICKED_POINT_BYTES),
            values_mapped: Arc::default(),
        }
    }

    /// Takes in whatever of the last pick the GPU has finished with: the
    /// point's values, then which point it was, whose values it then asks
    /// for.
    fn read_pick(&self, picking: &mut Picking) {
        if picking.drawn.is_none() && picking.reading.is_none() {
            return;
        }
        // Waits for the submission with the pick in it, a frame ago, so
        // normally done already, and runs the map callbacks. (Only polling
        // isn't enough: on DX12 with WARP, which the UI tests use, nothing
        // submitted finishes until something waits for it.)
        let _ = match picking.submitted.take() {
            Some(index) => self.device.poll(wgpu::PollType::Wait {
                submission_index: Some(index),
                timeout: None,
            }),
            None => self.device.poll(wgpu::PollType::Poll),
        };
        let Some(resources) = &picking.resources else {
            return;
        };
        if picking.reading.is_some() && resources.values_mapped.swap(false, Ordering::Acquire) {
            let reading = picking.reading.take().expect("checked above");
            let point = {
                let slice = resources.values_readback.slice(..);
                slice
                    .get_mapped_range()
                    .ok()
                    .map(|bytes| picked_point(&reading, &bytes))
            };
            resources.values_readback.unmap();
            if let Some(hit) = picking
                .answer
                .as_mut()
                .and_then(|answer| answer.hit.as_mut())
                && hit.node == reading.node
                && hit.index == reading.index
            {
                hit.point = point;
            }
        }
        // The values buffer is free only once their last values are in.
        if picking.reading.is_none()
            && picking.drawn.is_some()
            && resources.ids_mapped.swap(false, Ordering::Acquire)
        {
            let drawn = picking.drawn.take().expect("checked above");
            let side = pick::PICK_SIDE_PX;
            let texels = {
                let slice = resources.ids_readback.slice(..);
                slice.get_mapped_range().ok().map(|bytes| {
                    let row = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT as usize;
                    (0..side as usize * side as usize)
                        .map(|i| {
                            let at = (i / side as usize) * row + (i % side as usize) * 16;
                            let words: &[u32] = bytemuck::cast_slice(&bytes[at..at + 16]);
                            [words[0], words[1], words[2], words[3]]
                        })
                        .collect::<Vec<_>>()
                })
            };
            resources.ids_readback.unmap();
            let hit = texels.and_then(|texels| {
                let [x, y] = pick::nearest_texel(&texels, side)?;
                let [pick_id, index, depth, _] = texels[(y * side + x) as usize];
                let node = *drawn.nodes.get((pick_id as usize).checked_sub(1)?)?;
                let reach = pick::PICK_REACH_PX as f32;
                let offset_px = Vec2::new(x as f32 - reach, y as f32 - reach);
                let [width, height] = drawn.size.map(|length| length.max(1) as f32);
                let seen_at = Vec2::new(drawn.pixel[0] as f32, drawn.pixel[1] as f32)
                    + Vec2::splat(0.5)
                    + offset_px;
                let ndc = pick::to_ndc(seen_at, Vec2::new(width, height));
                let surface = pick::unproject(drawn.view_projection, ndc, f32::from_bits(depth))?;
                Some(PickHit {
                    node,
                    index,
                    surface,
                    offset_px,
                    point: None,
                })
            });
            if let Some((reading, submitted)) = hit
                .as_ref()
                .and_then(|hit| self.read_point_values(resources, hit))
            {
                picking.reading = Some(reading);
                picking.submitted = Some(submitted);
            }
            picking.answer = Some(PointPick {
                pixel: drawn.pixel,
                hit,
            });
        }
    }

    /// Copies the values of the point `hit` from its node's buffers to the
    /// values read-back buffer, and asks for it to be mapped; `None` if its
    /// node has gone. Also gives the submission the copy went in.
    fn read_point_values(
        &self,
        resources: &PickResources,
        hit: &PickHit,
    ) -> Option<(PickReading, wgpu::SubmissionIndex)> {
        let node = self
            .nodes
            .get(&hit.node)
            .filter(|node| hit.index < node.count)?;
        let index = u64::from(hit.index);
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("pick_values_encoder"),
            });
        let target = &resources.values_readback;
        let mut copy = |source: &wgpu::Buffer, size: u64, to: u64| {
            encoder.copy_buffer_to_buffer(source, index * size, target, to, size);
        };
        copy(&node.positions, 12, 0);
        if let Some(colors) = &node.colors {
            copy(colors, 8, 16);
        }
        copy(&node.classes, 4, 24);
        if let Some(scalar) = &node.scalar {
            copy(&scalar.values, 4, 28);
        }
        for (i, kind) in HeightKind::ALL.into_iter().enumerate() {
            if let Some(heights) = &node.heights[kind] {
                copy(heights, 4, 32 + 4 * i as u64);
            }
        }
        let submitted = self.queue.submit([encoder.finish()]);
        map_when_done(target, &resources.values_mapped);
        let reading = PickReading {
            node: hit.node,
            index: hit.index,
            has_color: node.colors.is_some(),
            scalar: node
                .scalar
                .as_ref()
                .map(|scalar| (scalar.dimension.clone(), scalar.offset)),
            has_height: PerHeight::from_fn(|kind| node.heights[kind].is_some()),
        };
        Some((reading, submitted))
    }

    /// Waits for the GPU to finish the pick on its way back, values and
    /// all, and takes it in: for tests, which have no frame loop.
    #[cfg(test)]
    pub fn finish_picking(&self, viewport: &mut Viewport) {
        // At most three read-backs: an earlier pick's values, which point
        // this one is, then its values.
        for _ in 0..3 {
            if !viewport.is_picking() {
                return;
            }
            let _ = self.device.poll(wgpu::PollType::wait_indefinitely());
            self.read_pick(&mut viewport.picking);
        }
    }

    /// Takes in the answers to the last probes, if the GPU has finished
    /// with them.
    fn read_probes(&self, viewport: &mut Viewport) {
        let probes = &mut viewport.probes;
        if probes.in_flight.is_empty() {
            return;
        }
        // Runs the map callback if the copy is done, without waiting.
        let _ = self.device.poll(wgpu::PollType::Poll);
        let Some(readback) = &probes.readback else {
            return;
        };
        if !probes.mapped.swap(false, Ordering::Acquire) {
            return;
        }
        {
            let slice = readback.slice(..);
            if let Ok(mapped) = slice.get_mapped_range() {
                // Rows of PROBES_PER_ROW depths, end to end.
                let depths: &[f32] = bytemuck::cast_slice(&mapped);
                probes.visible = probes
                    .in_flight
                    .iter()
                    .zip(depths)
                    .map(|(probe, &points)| (probe.key, probe.depth <= points))
                    .collect();
            }
        }
        readback.unmap();
        probes.in_flight.clear();
    }

    /// Reads the points' depth under each wanted probe into the probe
    /// texture and copies that to the read-back buffer, unless the last
    /// probes are still being read or nothing has changed since them.
    /// Returns whether it read any.
    fn read_depth_under_probes(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        viewport: &mut Viewport,
        target: &RenderTarget,
        drawable: &[NodeId],
        style: &PointStyle,
    ) -> bool {
        let probes = &mut viewport.probes;
        if !probes.in_flight.is_empty() {
            return false;
        }
        let [width, height] = target.size;
        probes
            .wanted
            .retain(|probe| probe.pixel[0] < width && probe.pixel[1] < height);
        if probes.wanted.is_empty() {
            probes.last_asked = None;
            return false;
        }
        let asked = probes_signature(&probes.wanted, drawable, style);
        if probes.last_asked == Some(asked) {
            return false;
        }
        probes.last_asked = Some(asked);

        let count = probes.wanted.len();
        let rows = (count as u32).div_ceil(PROBES_PER_ROW);
        if probes.texture.as_ref().is_none_or(|(_, have)| *have < rows) {
            let rows = rows.next_power_of_two();
            let texture = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("marker_probes"),
                size: wgpu::Extent3d {
                    width: PROBES_PER_ROW,
                    height: rows,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: PROBE_FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            });
            probes.texture = Some((texture, rows));
            probes.readback = Some(self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("marker_probes_readback"),
                size: u64::from(rows) * u64::from(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT),
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            }));
        }
        let (texture, texture_rows) = probes.texture.as_ref().expect("made above");
        let vertices = probe_vertices(&probes.wanted, *texture_rows);
        if probes.vertices.as_ref().is_none_or(|b| b.capacity < count) {
            let capacity = count.next_power_of_two();
            let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("marker_probe_vertices"),
                size: (capacity * size_of::<ProbeVertex>()) as u64,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            probes.vertices = Some(GrowingBuffer { buffer, capacity });
        }
        let vertex_buffer = &probes.vertices.as_ref().expect("made above").buffer;
        self.queue
            .write_buffer(vertex_buffer, 0, bytemuck::cast_slice(&vertices));

        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("probe_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                    depth_slice: None,
                })],
                depth_stencil_attachment: None,
                occlusion_query_set: None,
                timestamp_writes: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&self.probe_pipeline);
            pass.set_bind_group(0, &target.depth_read_bind_group, &[]);
            pass.set_vertex_buffer(0, vertex_buffer.slice(..));
            pass.draw(0..count as u32, 0..1);
        }
        encoder.copy_texture_to_buffer(
            texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: probes.readback.as_ref().expect("made with the texture"),
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT),
                    rows_per_image: None,
                },
            },
            texture.size(),
        );
        probes.in_flight = std::mem::take(&mut probes.wanted);
        true
    }

    /// Puts the viewport's marker discs in its buffer, grown if needed.
    fn upload_markers(&self, viewport: &mut Viewport) {
        let markers = &viewport.markers;
        if markers.is_empty() {
            return;
        }
        if viewport
            .marker_buffer
            .as_ref()
            .is_none_or(|b| b.capacity < markers.len())
        {
            let capacity = markers.len().next_power_of_two();
            let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("markers"),
                size: (capacity * size_of::<MarkerDisc>()) as u64,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            viewport.marker_buffer = Some(GrowingBuffer { buffer, capacity });
        }
        if let Some(marker_buffer) = &viewport.marker_buffer {
            self.queue
                .write_buffer(&marker_buffer.buffer, 0, bytemuck::cast_slice(markers));
        }
    }

    /// Draws each cloud's `nodes` into its own scratch target, then
    /// compares them into `target`'s colour and depth (cleared to
    /// `background` first) with the difference pass.
    fn difference_passes(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        viewport: &mut Viewport,
        target: &RenderTarget,
        background: wgpu::Color,
        style: &PointStyle,
        nodes: &[NodeDraw],
    ) {
        let scratch = match viewport.difference.take() {
            Some(scratch) if scratch.size == target.size => scratch,
            _ => self.create_difference_targets(target.size, &viewport.difference_uniform_buffer),
        };
        for slot in CloudSlot::ALL {
            let of_cloud: Vec<NodeDraw> = nodes
                .iter()
                .filter(|draw| draw.slot == slot)
                .copied()
                .collect();
            let points_target = PointTarget {
                color: &scratch.color[slot],
                depth: &scratch.depth[slot],
                background: wgpu::Color::BLACK,
            };
            // Only the depth is compared, so the cheapest colouring, which
            // every node can be drawn with, does.
            self.point_pass(
                encoder,
                viewport,
                points_target,
                PassColors {
                    colors: PerCloud::both(PointColor::Height),
                    dimension: None,
                },
                style.height,
                &of_cloud,
            );
        }

        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("difference_pass"),
            color_attachments: &[Some(color_attachment(
                &target.color,
                wgpu::LoadOp::Clear(background),
            ))],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &target.depth,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(1.0),
                    // Kept for the EDL and line passes.
                    store: wgpu::StoreOp::Store,
                }),
                stencil_ops: None,
            }),
            occlusion_query_set: None,
            timestamp_writes: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&self.difference_pipeline);
        pass.set_bind_group(0, &scratch.bind_group, &[]);
        pass.draw(0..3, 0..1);
        drop(pass);
        viewport.difference = Some(scratch);
    }

    /// Clears `target` to its background and depth, then draws `nodes`
    /// into it, one draw call each, with `viewport`'s uniforms, each
    /// cloud's coloured as `colors` says and at the height `heights` says.
    /// Each node's [`NodeUniforms`] must already be in `viewport` at its
    /// index.
    ///
    /// The point pass on its own, so the points of each cloud can be drawn
    /// into a target of their own and the two compared.
    fn point_pass(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        viewport: &Viewport,
        target: PointTarget<'_>,
        PassColors { colors, dimension }: PassColors<'_>,
        heights: PerCloud<HeightKind>,
        nodes: &[NodeDraw],
    ) {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("point_pass"),
            color_attachments: &[Some(color_attachment(
                target.color,
                wgpu::LoadOp::Clear(target.background),
            ))],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: target.depth,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(1.0),
                    // Kept for the EDL and line passes.
                    store: wgpu::StoreOp::Store,
                }),
                stencil_ops: None,
            }),
            occlusion_query_set: None,
            timestamp_writes: None,
            multiview_mask: None,
        });
        pass.set_bind_group(0, &viewport.bind_group, &[]);
        // One draw per node keeps nodes independent, so loading or evicting
        // one never touches the others' buffers.
        for draw in nodes {
            let Some(node) = self.nodes.get(&draw.id) else {
                continue;
            };
            // Within the buffer's size, so it fits in a u32.
            let offset = (draw.uniforms as u64 * self.node_stride) as u32;
            pass.set_bind_group(1, &viewport.nodes.bind_group, &[offset]);
            // Every node of a cloud has the same buffers, so in practice
            // this picks the same pipeline for each of a cloud's nodes.
            let color = colors[draw.slot];
            let lifted = node.heights[heights[draw.slot]].as_ref();
            // Without values of the dimension, a node is drawn grey by the
            // height pipelines (its uniforms say so; see `ScalarUniforms`).
            let scalar = match color {
                PointColor::Dimension => node.scalar_of(dimension),
                _ => None,
            };
            // Only nodes some filter applies to pay for testing them.
            let filter_values = node.filters.as_ref().filter(|_| draw.filtered);
            let pipelines = match filter_values {
                Some(_) => &self.filtered_point_pipelines,
                None => &self.point_pipelines,
            };
            pass.set_pipeline(pipelines.pick(color, lifted.is_some(), scalar.is_some()));
            pass.set_vertex_buffer(0, node.positions.slice(..));
            pass.set_vertex_buffer(4, node.classes.slice(..));
            if let Some(filters) = filter_values {
                pass.set_vertex_buffer(3, filters.values.slice(..));
            }
            match color {
                PointColor::Height | PointColor::Missing | PointColor::Classification => {}
                PointColor::Rgb { .. } => {
                    // The RGB pipeline needs both buffers; a node without
                    // colour can't be drawn with it.
                    let Some(colors) = &node.colors else { continue };
                    pass.set_vertex_buffer(1, colors.slice(..));
                }
                PointColor::Dimension => {
                    if let Some(scalar) = scalar {
                        pass.set_vertex_buffer(1, scalar.values.slice(..));
                    }
                }
            }
            if let Some(heights) = lifted {
                pass.set_vertex_buffer(2, heights.slice(..));
            }
            pass.draw(0..VERTICES_PER_POINT, 0..node.count);
        }
    }

    /// Writes each node's [`NodeUniforms`] in the order they're drawn,
    /// growing the viewport's buffer if needed. Returns whether any filter
    /// applies to each node.
    fn write_node_uniforms(
        &self,
        viewport: &mut Viewport,
        drawable: &[NodeId],
        style: &PointStyle,
    ) -> Vec<bool> {
        if drawable.len() > viewport.nodes.capacity {
            viewport.nodes = self.create_node_uniforms(drawable.len().next_power_of_two());
        }
        let drawn: Vec<lod::DrawnNode> = drawable
            .iter()
            .map(|id| {
                let node = &self.nodes[id];
                lod::DrawnNode {
                    key: id.key,
                    spacing: node.spacing,
                    occupancy: node.occupancy,
                }
            })
            .collect();
        // Per cloud: the clouds' octrees are separate, so one's nodes never
        // make the other's points smaller.
        let finest = PerCloud {
            a: finest_spacing_of(style.clouds.a, drawable, &drawn),
            b: finest_spacing_of(style.clouds.b, drawable, &drawn),
        };
        let stride = self.node_stride as usize;
        let mut bytes = vec![0; drawable.len() * stride];
        let mut filtered = Vec::with_capacity(drawable.len());
        for (index, ((id, node), slot)) in drawable
            .iter()
            .zip(&drawn)
            .zip(bytes.chunks_exact_mut(stride))
            .enumerate()
        {
            let drawn_as = style.slot_of(id.cloud);
            let color = style.color[drawn_as];
            let buffer = &self.nodes[id];
            let filters = FilterUniforms::of(buffer.filter_columns(), &style.filters);
            filtered.push(filters.count > 0);
            let mut uniforms = NodeUniforms::new(
                &self.octree_shape(id.cloud),
                &node.key,
                node.spacing,
                &finest[drawn_as][&node.key],
                color,
                ScalarUniforms::of(buffer, color, style.dimension.as_ref()),
                filters,
            );
            // Its place in `drawable`, which the pick pass is given too.
            uniforms.pick_id = index as u32 + 1;
            slot[..size_of::<NodeUniforms>()].copy_from_slice(bytemuck::bytes_of(&uniforms));
        }
        if !bytes.is_empty() {
            self.queue.write_buffer(&viewport.nodes.buffer, 0, &bytes);
        }
        filtered
    }

    /// The point passes' uniforms for a view of `size` pixels.
    fn point_uniforms(&self, size: [u32; 2], camera: &OrbitCamera, style: &PointStyle) -> Uniforms {
        let aspect = size[0] as f32 / size[1] as f32;
        let (clip_planes, clip_circle) = clip_uniforms(style.clip);
        let adaptive = style
            .adaptive
            .map_or([0.0; 4], |size| [size.fill, size.min_px, size.max_px, 1.0]);
        Uniforms {
            view_proj: camera.view_projection(aspect).to_cols_array_2d(),
            viewport_size: [size[0] as f32, size[1] as f32],
            point_size: style.size_px,
            z_min: self.z_range[0],
            z_max: self.z_range[1],
            _padding: 0.0,
            pixel_scale: lod::pixel_scale(camera, size),
            target_spacing: style.adaptive.map_or(1.0, |size| size.target_spacing_px),
            adaptive,
            clip_planes,
            clip_circle,
            class_colors: style.classes.apply(&self.class_colors),
        }
    }

    fn write_uniforms(
        &self,
        viewport: &Viewport,
        size: [u32; 2],
        camera: &OrbitCamera,
        style: &PointStyle,
    ) {
        let uniforms = self.point_uniforms(size, camera, style);
        let queue = &self.queue;
        queue.write_buffer(&viewport.uniform_buffer, 0, bytemuck::bytes_of(&uniforms));

        if let Some(edl) = style.edl {
            let (near, far) = camera.clip_planes();
            let edl_uniforms = EdlUniforms {
                near,
                far,
                strength: edl.strength,
                radius_px: edl.radius_px,
                orthographic: u32::from(camera.projection() == Projection::Orthographic),
                target_distance: camera.distance,
                _padding: [0.0; 2],
            };
            queue.write_buffer(
                &viewport.edl_uniform_buffer,
                0,
                bytemuck::bytes_of(&edl_uniforms),
            );
        }
        if let Some(difference) = &style.difference {
            queue.write_buffer(
                &viewport.difference_uniform_buffer,
                0,
                bytemuck::bytes_of(&DifferenceUniforms::new(camera, difference)),
            );
        }
    }

    fn upload_lines(&mut self, lines: &[LineVertex]) {
        if lines.is_empty() {
            return;
        }
        if self.lines.as_ref().is_none_or(|l| l.capacity < lines.len()) {
            // Doubling avoids reallocating every frame while the count creeps up.
            let capacity = lines.len().next_power_of_two();
            let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("debug_lines"),
                size: (capacity * size_of::<LineVertex>()) as u64,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.lines = Some(LineBuffer { buffer, capacity });
        }
        if let Some(line_buffer) = &self.lines {
            self.queue
                .write_buffer(&line_buffer.buffer, 0, bytemuck::cast_slice(lines));
        }
    }

    /// A texture of `size` to draw into.
    fn create_texture(
        &self,
        label: &str,
        size: [u32; 2],
        format: wgpu::TextureFormat,
        usage: wgpu::TextureUsages,
    ) -> wgpu::Texture {
        self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d {
                width: size[0],
                height: size[1],
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage,
            view_formats: &[],
        })
    }

    fn create_difference_targets(
        &self,
        size: [u32; 2],
        uniforms: &wgpu::Buffer,
    ) -> DifferenceTargets {
        let view = |texture: wgpu::Texture| texture.create_view(&Default::default());
        let color = || {
            view(self.create_texture(
                "difference_color",
                size,
                COLOR_FORMAT,
                wgpu::TextureUsages::RENDER_ATTACHMENT,
            ))
        };
        // TEXTURE_BINDING so the difference pass can read them.
        let depth = || {
            view(self.create_texture(
                "difference_depth",
                size,
                DEPTH_FORMAT,
                wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            ))
        };
        let color = PerCloud {
            a: color(),
            b: color(),
        };
        let depth = PerCloud {
            a: depth(),
            b: depth(),
        };
        let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("difference_bind_group"),
            layout: &self.difference_bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: uniforms.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&depth.a),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(&depth.b),
                },
            ],
        });
        DifferenceTargets {
            size,
            color,
            depth,
            bind_group,
        }
    }

    fn create_target(&self, size: [u32; 2], edl_uniforms: &wgpu::Buffer) -> RenderTarget {
        let device = &self.device;
        let make_texture = |label, format, usage| self.create_texture(label, size, format, usage);
        // TEXTURE_BINDING so egui can show it, COPY_SRC so `capture` can read it.
        let color_texture = make_texture(
            "point_color",
            COLOR_FORMAT,
            wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
        );
        let color = color_texture.create_view(&wgpu::TextureViewDescriptor::default());
        // TEXTURE_BINDING so the EDL pass, and the markers' probes, can read
        // it.
        let depth = make_texture(
            "point_depth",
            DEPTH_FORMAT,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        )
        .create_view(&wgpu::TextureViewDescriptor::default());
        let depth_read_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("depth_read_bind_group"),
            layout: &self.depth_read_bind_group_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&depth),
            }],
        });
        let edl_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("edl_bind_group"),
            layout: &self.edl_bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: edl_uniforms.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&depth),
                },
            ],
        });

        RenderTarget {
            size,
            color_texture,
            color,
            depth,
            edl_bind_group,
            depth_read_bind_group,
            registered: false,
        }
    }
}

/// Tells one set of probes, drawn nodes (of either cloud), heights they're
/// drawn at, classes hidden and filters from another, so the same question
/// isn't asked of the GPU every frame of a still view.
fn probes_signature(probes: &[DepthProbe], drawable: &[NodeId], style: &PointStyle) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for probe in probes {
        (probe.key, probe.pixel, probe.depth.to_bits()).hash(&mut hasher);
    }
    drawable.hash(&mut hasher);
    (style.height.a, style.height.b, style.classes).hash(&mut hasher);
    for filter in &style.filters {
        (&filter.dimension, filter.comparison, filter.value.to_bits()).hash(&mut hasher);
    }
    hasher.finish()
}

/// Tells one pick from another: the pixel, the view, the nodes drawn and
/// how (which may have changed with a node reloaded with filter values),
/// and everything in the style that changes which points are drawn or how
/// big. The same pick isn't drawn again for a still view.
fn pick_signature(
    pixel: [u32; 2],
    size: [u32; 2],
    view_projection: Mat4,
    draws: &[NodeDraw],
    style: &PointStyle,
) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    (pixel, size).hash(&mut hasher);
    for value in view_projection.to_cols_array() {
        value.to_bits().hash(&mut hasher);
    }
    for draw in draws {
        (draw.id, draw.filtered).hash(&mut hasher);
    }
    (style.height.a, style.height.b, style.classes).hash(&mut hasher);
    for color in [style.color.a, style.color.b] {
        std::mem::discriminant(&color).hash(&mut hasher);
    }
    style.difference.is_some().hash(&mut hasher);
    style.size_px.to_bits().hash(&mut hasher);
    if let Some(adaptive) = style.adaptive {
        [
            adaptive.fill,
            adaptive.min_px,
            adaptive.max_px,
            adaptive.target_spacing_px,
        ]
        .map(f32::to_bits)
        .hash(&mut hasher);
    }
    format!("{:?}", style.clip).hash(&mut hasher);
    for filter in &style.filters {
        (&filter.dimension, filter.comparison, filter.value.to_bits()).hash(&mut hasher);
    }
    hasher.finish()
}

/// Maps `buffer` for reading once the GPU is done with what was submitted,
/// setting `mapped` then.
fn map_when_done(buffer: &wgpu::Buffer, mapped: &Arc<AtomicBool>) {
    let mapped = mapped.clone();
    buffer
        .slice(..)
        .map_async(wgpu::MapMode::Read, move |result| {
            if result.is_ok() {
                mapped.store(true, Ordering::Release);
            }
        });
}

/// A point's values from the bytes `read_point_values` copied back
/// ([`PICKED_POINT_BYTES`] of them).
fn picked_point(reading: &PickReading, bytes: &[u8]) -> PickedPoint {
    let word = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().expect("4 bytes"));
    let float = |at: usize| f32::from_bits(word(at));
    let half = |at: usize| u16::from_le_bytes(bytes[at..at + 2].try_into().expect("2 bytes"));
    PickedPoint {
        position: Vec3::new(float(0), float(4), float(8)),
        // Classes are stored widened to u32, with flags above the class (see
        // `class_bits`); LAS classes fit in a byte.
        class: (word(24) & 0xff) as u8,
        color: reading.has_color.then(|| [half(16), half(18), half(20)]),
        scalar: reading
            .scalar
            .clone()
            .map(|(dimension, offset)| (dimension, offset + f64::from(float(28)))),
        extra_heights: PerHeight::from_fn(|kind| {
            let at = 32 + 4 * HeightKind::ALL.iter().position(|k| *k == kind).unwrap_or(0);
            reading.has_height[kind].then(|| float(at))
        }),
    }
}

/// A node to draw in a point pass.
#[derive(Clone, Copy, Debug)]
struct NodeDraw {
    id: NodeId,
    /// Which of the clouds drawn it's in.
    slot: CloudSlot,
    /// Where its [`NodeUniforms`] are in the viewport's buffer, counted in
    /// nodes.
    uniforms: usize,
    /// Whether any filter applies to it, so it's drawn with the filtered
    /// pipelines.
    filtered: bool,
}

/// What a point pass draws into.
struct PointTarget<'a> {
    color: &'a wgpu::TextureView,
    depth: &'a wgpu::TextureView,
    /// What the colour is cleared to first.
    background: wgpu::Color,
}

/// How a point pass colours each cloud's points.
#[derive(Clone, Copy)]
struct PassColors<'a> {
    colors: PerCloud<PointColor>,
    /// The dimension clouds coloured by [`PointColor::Dimension`] show.
    dimension: Option<&'a DimensionStyle>,
}

/// [`lod::finest_spacing`] for the drawn nodes of `cloud`. `drawn` has one
/// entry per node in `ids`.
fn finest_spacing_of(
    cloud: LayerId,
    ids: &[NodeId],
    drawn: &[lod::DrawnNode],
) -> HashMap<VoxelKey, lod::FinerBelow> {
    let of_cloud: Vec<lod::DrawnNode> = ids
        .iter()
        .zip(drawn)
        .filter(|(id, _)| id.cloud == cloud)
        .map(|(_, node)| *node)
        .collect();
    lod::finest_spacing(&of_cloud)
}

/// A cached node, as [`choose_evictions`] weighs it.
#[derive(Clone, Copy, Debug)]
struct CachedNode {
    id: NodeId,
    /// The frame it was last drawn in.
    last_drawn: u64,
    count: u32,
}

/// Which of `candidates` to free, least recently drawn first (of either
/// cloud), to bring `resident` points down to `max_points`.
fn choose_evictions(
    mut candidates: Vec<CachedNode>,
    resident: u64,
    max_points: u64,
) -> Vec<NodeId> {
    candidates.sort_unstable_by_key(|node| node.last_drawn);
    let mut resident = resident;
    let mut evicted = Vec::new();
    for node in candidates {
        if resident <= max_points {
            break;
        }
        resident -= u64::from(node.count);
        evicted.push(node.id);
    }
    evicted
}

/// `result = destination × source`: the EDL pass outputs a shade factor that
/// darkens what's already drawn, leaving alpha alone.
const MULTIPLY_BLEND: wgpu::BlendState = wgpu::BlendState {
    color: wgpu::BlendComponent {
        src_factor: wgpu::BlendFactor::Zero,
        dst_factor: wgpu::BlendFactor::Src,
        operation: wgpu::BlendOperation::Add,
    },
    alpha: wgpu::BlendComponent {
        src_factor: wgpu::BlendFactor::Zero,
        dst_factor: wgpu::BlendFactor::One,
        operation: wgpu::BlendOperation::Add,
    },
};

fn create_uniform_buffer(device: &wgpu::Device, label: &str, size: usize) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size: size as u64,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

fn uniform_layout_entry(
    binding: u32,
    visibility: wgpu::ShaderStages,
) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

/// `background` as a clear colour. The target isn't sRGB, so the bytes are
/// stored unconverted, as the UI expects.
fn background_color([r, g, b]: [u8; 3]) -> wgpu::Color {
    let channel = |byte: u8| f64::from(byte) / 255.0;
    wgpu::Color {
        r: channel(r),
        g: channel(g),
        b: channel(b),
        a: 1.0,
    }
}

fn color_attachment(
    view: &wgpu::TextureView,
    load: wgpu::LoadOp<wgpu::Color>,
) -> wgpu::RenderPassColorAttachment<'_> {
    wgpu::RenderPassColorAttachment {
        view,
        resolve_target: None,
        ops: wgpu::Operations {
            load,
            store: wgpu::StoreOp::Store,
        },
        depth_slice: None,
    }
}

#[derive(Clone, Copy)]
struct DepthTest {
    write: bool,
    compare: wgpu::CompareFunction,
}

/// The parts that differ between pipelines.
struct PipelineConfig<'a> {
    label: &'a str,
    layout: &'a wgpu::PipelineLayout,
    shader: &'a wgpu::ShaderModule,
    vertex_entry: &'a str,
    vertex_buffers: &'a [Option<wgpu::VertexBufferLayout<'a>>],
    topology: wgpu::PrimitiveTopology,
    /// `None` for passes without a depth attachment.
    depth: Option<DepthTest>,
    blend: Option<wgpu::BlendState>,
}

fn create_pipeline(device: &wgpu::Device, config: PipelineConfig<'_>) -> wgpu::RenderPipeline {
    create_pipeline_into(device, config, "fs_main", COLOR_FORMAT)
}

/// A pipeline whose fragment entry point `fragment` draws into `format`.
fn create_pipeline_into(
    device: &wgpu::Device,
    config: PipelineConfig<'_>,
    fragment: &str,
    format: wgpu::TextureFormat,
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(config.label),
        layout: Some(config.layout),
        vertex: wgpu::VertexState {
            module: config.shader,
            entry_point: Some(config.vertex_entry),
            buffers: config.vertex_buffers,
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        },
        primitive: wgpu::PrimitiveState {
            topology: config.topology,
            ..wgpu::PrimitiveState::default()
        },
        depth_stencil: config.depth.map(|depth| wgpu::DepthStencilState {
            format: DEPTH_FORMAT,
            depth_write_enabled: Some(depth.write),
            depth_compare: Some(depth.compare),
            stencil: wgpu::StencilState::default(),
            bias: wgpu::DepthBiasState::default(),
        }),
        multisample: wgpu::MultisampleState::default(),
        fragment: Some(wgpu::FragmentState {
            module: config.shader,
            entry_point: Some(fragment),
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend: config.blend,
                write_mask: wgpu::ColorWrites::ALL,
            })],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        }),
        multiview_mask: None,
        cache: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::filter::Comparison;

    #[test]
    fn box_lines_should_draw_twelve_axis_aligned_edges() {
        let lines: Vec<_> = box_lines(Vec3::ZERO, Vec3::ONE, [1.0; 4]).collect();
        let axis_aligned = lines.chunks(2).all(|edge| {
            let delta = Vec3::from(edge[1].position) - Vec3::from(edge[0].position);
            delta.length() == 1.0
        });
        assert!(lines.len() == 24 && axis_aligned);
    }

    const SIZE: AdaptiveSize = AdaptiveSize {
        fill: 1.5,
        min_px: 1.0,
        max_px: 20.0,
        target_spacing_px: 2.0,
    };

    const DENSE: u8 = lod::DENSE;
    const LONE: u8 = lod::LONE;

    #[test]
    fn diameter_px_should_scale_with_spacing_where_nothing_finer_is_drawn() {
        // Up close past the finest level: the node's spacing, times fill.
        assert_eq!(SIZE.diameter_px(8.0, 8.0, DENSE), 12.0);
        assert!((SIZE.diameter_px(1.6, 1.6, DENSE) - 2.4).abs() < 1e-6);
    }

    #[test]
    fn diameter_px_should_clamp_to_min_and_max() {
        assert_eq!(SIZE.diameter_px(0.1, 0.1, DENSE), 1.0);
        assert_eq!(SIZE.diameter_px(100.0, 100.0, DENSE), 20.0);
        assert_eq!(SIZE.diameter_px(0.1, 0.1, LONE), 1.0);
    }

    #[test]
    fn diameter_px_should_shrink_a_parent_to_its_drawn_childrens_spacing() {
        // 12 px apart, so the LOD refined three times here (12 → 6 → 3 →
        // 1.5, within 2 px). With those levels drawn the parent's points are
        // drawn for 1.5 px, like its great-grandchildren's.
        assert_eq!(SIZE.diameter_px(12.0, 1.5, DENSE), 1.5 * 1.5);
        // Finer nodes drawn elsewhere in the octant (nearer the camera)
        // don't shrink it further.
        assert_eq!(SIZE.diameter_px(12.0, 0.1, DENSE), 1.5 * 1.5);
        // Only the child drawn (the rest not loaded yet, or over the
        // budget): only down to the child's spacing, so no gaps open up.
        assert_eq!(SIZE.diameter_px(12.0, 6.0, DENSE), 6.0 * 1.5);
    }

    #[test]
    fn diameter_px_should_keep_a_sparse_points_spacing_over_finer_nodes() {
        // Its node holds everything around it, so the finer nodes drawn
        // there add nothing between it and its neighbours.
        assert_eq!(SIZE.diameter_px(12.0, 1.5, 0), 12.0 * 1.5);
    }

    #[test]
    fn diameter_px_should_not_shrink_points_already_within_the_target() {
        // The far side of a parent whose near side was refined.
        assert_eq!(SIZE.diameter_px(2.0, 0.1, DENSE), 3.0);
        assert!((SIZE.diameter_px(1.2, 0.1, DENSE) - 1.8).abs() < 1e-6);
        assert_eq!(SIZE.diameter_px(2.0, 0.1, LONE), 3.0);
    }

    #[test]
    fn diameter_px_should_draw_a_lone_point_as_the_lod_would_have_refined_it() {
        // A point 30 px from its node's others, with nothing finer drawn
        // around it: they'd be drawn at the largest size, but it's drawn as
        // if refined to within the target (30 → 15 → 7.5 → 3.75 → 1.875).
        assert_eq!(SIZE.diameter_px(30.0, 30.0, 0), 20.0);
        assert_eq!(SIZE.diameter_px(30.0, 30.0, LONE), 1.875 * 1.5);
        // No bigger than the surface points around it.
        assert!(SIZE.diameter_px(30.0, 30.0, LONE) <= SIZE.diameter_px(30.0, 1.5, DENSE));
    }

    proptest::proptest! {
        #[test]
        fn diameter_px_should_never_draw_a_lone_point_bigger_than_others(
            spacing_px in 0.01_f32..1000.0,
            finest in 0.0_f32..1.0,
            flags in 0_u8..4,
        ) {
            let finest_px = finest * spacing_px;
            let lone = SIZE.diameter_px(spacing_px, finest_px, LONE | flags);
            proptest::prop_assert!(lone <= SIZE.diameter_px(spacing_px, finest_px, flags & !LONE));
            proptest::prop_assert!(lone <= SIZE.fill * SIZE.target_spacing_px + 1e-4);
            proptest::prop_assert!(lone >= SIZE.min_px);
        }

        #[test]
        fn diameter_px_should_only_shrink_dense_points_to_finer_nodes(
            spacing_px in 0.01_f32..1000.0,
            finest in 0.0_f32..1.0,
        ) {
            let finest_px = finest * spacing_px;
            let dense = SIZE.diameter_px(spacing_px, finest_px, DENSE);
            let sparse = SIZE.diameter_px(spacing_px, finest_px, 0);
            proptest::prop_assert!(dense <= sparse);
            proptest::prop_assert_eq!(sparse, SIZE.diameter_px(spacing_px, spacing_px, DENSE));
        }

        #[test]
        fn diameter_px_should_stay_between_min_and_max(
            spacing_px in 0.0_f32..1000.0,
            finest in 0.0_f32..1.0,
            flags in 0_u8..4,
        ) {
            let size = SIZE.diameter_px(spacing_px, finest * spacing_px, flags);
            proptest::prop_assert!((SIZE.min_px..=SIZE.max_px).contains(&size));
        }
    }

    #[test]
    fn class_bits_should_put_each_points_flags_above_its_class() {
        let classes = [2, 6, 5, 2];
        assert!(matches!(class_bits(&classes, &[0; 4]), Cow::Borrowed(_)));
        let (lone, dense) = (u32::from(lod::LONE) << 8, u32::from(lod::DENSE) << 8);
        assert_eq!(
            *class_bits(&classes, &[0, lod::LONE, lod::DENSE, lod::LONE]),
            [2, 6 | lone, 5 | dense, 2 | lone]
        );
        // As `points.wgsl` reads them.
        assert_eq!((lone, dense), (256, 512));
    }

    #[test]
    fn finest_useful_spacing_px_should_keep_half_the_target_at_least_min_size() {
        let finest = AdaptiveSize::finest_useful_spacing_px(SIZE.fill, SIZE.min_px);
        // Just after a refinement points are half the target apart; drawn
        // for that, they're exactly the smallest size.
        assert_eq!(SIZE.fill * finest / 2.0, SIZE.min_px);
    }

    #[test]
    fn node_uniforms_should_list_octants_in_order() {
        let shape = lod::OctreeShape {
            halfsize: 100.0,
            spacing: 8.0,
            ..lod::OctreeShape::default()
        };
        let finer = lod::FinerBelow {
            spacing: [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0],
            cells: std::array::from_fn(|octant| ((octant as u64 + 1) << 32) | (octant as u64 * 16)),
        };
        let color = PointColor::rgb(false);
        let scalar = ScalarUniforms {
            no_value: true,
            range: [-2.0, 3.0],
        };
        let columns = [FilterColumnInfo {
            dimension: FilterDimension::Classification,
            offset: 0.0,
        }];
        let not_ground = PointFilter {
            dimension: FilterDimension::Classification,
            comparison: Comparison::NotEqual,
            value: 2.0,
        };
        let filters = FilterUniforms::of(&columns, &[not_ground]);
        let uniforms =
            NodeUniforms::new(&shape, &VoxelKey::ROOT, 8.0, &finer, color, scalar, filters);
        assert_eq!(
            uniforms.finest,
            [[1.0, 2.0, 3.0, 4.0], [5.0, 6.0, 7.0, 8.0]]
        );
        // Each octant's cells as its low then high 32 bits, two octants to
        // a vec4.
        assert_eq!(
            uniforms.finer_cells,
            [
                [0, 1, 16, 2],
                [32, 3, 48, 4],
                [64, 5, 80, 6],
                [96, 7, 112, 8]
            ]
        );
        assert_eq!(uniforms.half_side, 100.0);
        assert_eq!(uniforms.color_scale, 257.0);
        assert_eq!(
            (uniforms.no_value, uniforms.scalar_range),
            (1.0, [-2.0, 3.0])
        );
        assert_eq!(uniforms.filter_count, 1);
        assert_eq!(
            uniforms.filters[0],
            FilterUniform {
                column: 0,
                comparison: 5,
                value: 2.0,
                _padding: 0.0
            }
        );
        // `Node` in points.wgsl: two vec4s' worth, two more of octants,
        // then the colour scale, the no-value flag and the scalar range (at
        // an 8-byte boundary, as WGSL puts a vec2) in a whole vec4; then the
        // filter count, pick id and half side, and the filters at the next
        // multiple of 16 bytes, where WGSL puts an array of structs of 16
        // bytes, each 16 bytes; then the cells, an array of vec4s.
        assert_eq!(std::mem::offset_of!(NodeUniforms, scalar_range), 56);
        assert_eq!(std::mem::offset_of!(NodeUniforms, filter_count), 64);
        assert_eq!(std::mem::offset_of!(NodeUniforms, half_side), 72);
        assert_eq!(std::mem::offset_of!(NodeUniforms, filters), 80);
        assert_eq!(size_of::<FilterUniform>(), 16);
        assert_eq!(std::mem::offset_of!(FilterUniform, value), 8);
        let cells = 80 + 16 * MAX_FILTERS;
        assert_eq!(std::mem::offset_of!(NodeUniforms, finer_cells), cells);
        assert_eq!(size_of::<NodeUniforms>(), cells + 64);
    }

    fn confidence() -> FilterDimension {
        FilterDimension::Scalar(ScalarDimension::Extra("Confidence".to_owned()))
    }

    #[test]
    fn filter_uniforms_should_find_each_filters_column_and_skip_those_without_one() {
        let gps = FilterDimension::Scalar(ScalarDimension::Standard(
            crate::dimensions::StandardDimension::GpsTime,
        ));
        // The node has GPS times (from 1.4 × 10⁹ s) and confidences.
        let columns = [
            FilterColumnInfo {
                dimension: gps.clone(),
                offset: 1_400_000_000.0,
            },
            FilterColumnInfo {
                dimension: confidence(),
                offset: 0.0,
            },
        ];
        let filter = |dimension: FilterDimension, comparison, value| PointFilter {
            dimension,
            comparison,
            value,
        };
        let filters = [
            filter(confidence(), Comparison::Greater, 0.5),
            // Not decoded into this node, or its cloud doesn't have it.
            filter(FilterDimension::Classification, Comparison::Equal, 2.0),
            filter(gps, Comparison::LessOrEqual, 1_400_000_000.125),
        ];
        let uniforms = FilterUniforms::of(&columns, &filters);
        assert_eq!(uniforms.count, 2);
        let [first, second, ..] = uniforms.filters;
        assert_eq!((first.column, first.comparison, first.value), (1, 0, 0.5));
        // Less the column's offset, so the eighth of a second survives.
        assert_eq!(
            (second.column, second.comparison, second.value),
            (0, 3, 0.125)
        );
        // No columns: nothing applies, so the node is drawn unfiltered.
        assert_eq!(FilterUniforms::of(&[], &filters).count, 0);
        assert_eq!(FilterUniforms::of(&columns, &[]).count, 0);
    }

    #[test]
    fn filter_uniforms_should_apply_at_most_four_filters() {
        let columns = [FilterColumnInfo {
            dimension: confidence(),
            offset: 0.0,
        }];
        let filters: Vec<PointFilter> = (0..6)
            .map(|i| PointFilter {
                dimension: confidence(),
                comparison: Comparison::Greater,
                value: f64::from(i),
            })
            .collect();
        let uniforms = FilterUniforms::of(&columns, &filters);
        assert_eq!(uniforms.count as usize, MAX_FILTERS);
        assert_eq!(uniforms.filters[3].value, 3.0);
    }

    #[test]
    fn interleave_filter_values_should_put_each_column_in_its_component() {
        let column = |dimension, values: &[f32]| FilterColumn {
            dimension,
            offset: 0.0,
            values: values.to_vec(),
        };
        let columns = [
            column(confidence(), &[0.5, 0.25]),
            column(FilterDimension::Classification, &[2.0, 6.0]),
        ];
        assert_eq!(
            interleave_filter_values(&columns, 2),
            [[0.5, 2.0, 0.0, 0.0], [0.25, 6.0, 0.0, 0.0]]
        );
    }

    /// Two clouds' ids.
    const A: LayerId = LayerId(0);
    const B: LayerId = LayerId(1);

    fn cached(cloud: LayerId, x: i32, last_drawn: u64) -> CachedNode {
        let key = VoxelKey {
            level: 1,
            x,
            y: 0,
            z: 0,
        };
        CachedNode {
            id: NodeId::new(cloud, key),
            last_drawn,
            count: 100,
        }
    }

    #[test]
    fn choose_evictions_should_free_the_least_recently_drawn_of_either_cloud() {
        let candidates = vec![
            cached(A, 0, 5),
            cached(B, 0, 2),
            cached(A, 1, 3),
            cached(B, 1, 9),
        ];
        // 400 resident, 200 allowed: the two drawn longest ago go.
        let evicted = choose_evictions(candidates, 400, 200);
        assert_eq!(evicted, [cached(B, 0, 0).id, cached(A, 1, 0).id]);
    }

    #[test]
    fn choose_evictions_should_keep_everything_within_the_budget() {
        let candidates = vec![cached(A, 0, 1), cached(B, 0, 1)];
        assert!(choose_evictions(candidates, 200, 200).is_empty());
    }

    #[test]
    fn finest_spacing_of_should_not_let_one_clouds_nodes_shrink_the_others() {
        let root = VoxelKey::ROOT;
        let child = root.children()[0];
        let ids = [NodeId::new(A, root), NodeId::new(B, child)];
        let node = |key, spacing| lod::DrawnNode {
            key,
            spacing,
            occupancy: u64::MAX,
        };
        let drawn = [node(root, 8.0), node(child, 1.0)];
        assert_eq!(finest_spacing_of(A, &ids, &drawn)[&root].spacing, [8.0; 8]);
        assert!(!finest_spacing_of(B, &ids, &drawn).contains_key(&root));
    }

    #[test]
    fn uses_16_bit_color_should_be_false_for_8_bit_values() {
        assert!(!uses_16_bit_color(&[[255, 128, 0, u16::MAX]]));
    }

    #[test]
    fn uses_16_bit_color_should_be_true_above_255() {
        assert!(uses_16_bit_color(&[
            [0, 0, 0, u16::MAX],
            [256, 0, 0, u16::MAX]
        ]));
    }
}
