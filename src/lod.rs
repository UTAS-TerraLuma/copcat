//! Level of detail: choosing which octree nodes to draw for the current camera.
//!
//! Everything here is pure (no IO, no GPU), so it's cheap to run every frame
//! and easy to unit test.

use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap};

use copc_streaming::VoxelKey;
use glam::{Mat4, Vec3, Vec4};

use crate::camera::{OrbitCamera, Projection};
use crate::heights::{HeightKind, PerHeight};
use crate::loader::NodePoints;
use crate::subcloud::Footprint;

/// The shape of a COPC octree: which nodes exist and how many points each holds.
pub struct Octree {
    /// Half the side of the root cube.
    halfsize: f32,
    /// The root cube's centre in local coordinates. Zero for a cloud opened
    /// on its own, whose positions are relative to its octree's centre; a
    /// cloud compared with another is in the other's frame, so its cube is
    /// off-centre.
    centre: Vec3,
    /// Average distance between points in the root node, in metres.
    spacing: f32,
    /// The points' bounding box in local coordinates. Node cubes are clipped
    /// to it, because a flat site leaves most of each cube empty.
    data_bounds: (Vec3, Vec3),
    point_counts: HashMap<VoxelKey, u32>,
    /// The lowest and highest of each height in every node loaded so far,
    /// kept after the node is evicted (it's tiny).
    known_heights: PerHeight<HashMap<VoxelKey, (f32, f32)>>,
    /// The range of each height over all of `known_heights`.
    height_extents: PerHeight<Option<(f32, f32)>>,
    /// The height points are drawn at, when it isn't the file's Z. The cubes
    /// are built on Z, so they don't bound any other height: node bounds then
    /// take their vertical extent from `known_heights` instead.
    shown: Option<HeightKind>,
}

impl Octree {
    pub fn new(
        halfsize: f32,
        spacing: f32,
        data_bounds: (Vec3, Vec3),
        point_counts: HashMap<VoxelKey, u32>,
    ) -> Self {
        Self {
            halfsize,
            centre: Vec3::ZERO,
            spacing,
            data_bounds,
            point_counts,
            known_heights: PerHeight::default(),
            height_extents: PerHeight::default(),
            shown: None,
        }
    }

    /// The same octree with its root cube centred on `centre` (in local
    /// coordinates) rather than on the local origin.
    pub fn centred_at(self, centre: Vec3) -> Self {
        Self { centre, ..self }
    }

    /// Notes the range of every height in a node that's loaded.
    pub fn record_node_heights(&mut self, key: VoxelKey, points: &NodePoints) {
        for kind in HeightKind::ALL {
            if let Some(range) = points.height_range(kind) {
                self.record_heights(key, kind, range);
            }
        }
    }

    /// Notes the range of `kind` heights in a node that's loaded.
    pub fn record_heights(&mut self, key: VoxelKey, kind: HeightKind, range: (f32, f32)) {
        self.known_heights[kind].insert(key, range);
        let extent = &mut self.height_extents[kind];
        *extent = Some(extent.map_or(range, |extent| union(extent, range)));
    }

    /// The lowest and highest `kind` height of every node loaded so far.
    pub fn known_heights(&self, kind: HeightKind) -> &HashMap<VoxelKey, (f32, f32)> {
        &self.known_heights[kind]
    }

    /// The range of `kind` heights over every node loaded so far.
    pub fn height_extent(&self, kind: HeightKind) -> Option<(f32, f32)> {
        self.height_extents[kind]
    }

    /// Bounds nodes by the `kind` heights, or by Z (the cubes) for `None`.
    pub fn show_heights(&mut self, kind: Option<HeightKind>) {
        self.shown = kind;
    }

    /// The points' bounding box, with the height being shown.
    pub fn bounds(&self) -> (Vec3, Vec3) {
        let (min, max) = self.data_bounds;
        match self.shown.and_then(|kind| self.height_extents[kind]) {
            Some((low, high)) => (min.with_z(low), max.with_z(high)),
            None => (min, max),
        }
    }

    pub fn node_count(&self) -> usize {
        self.point_counts.len()
    }

    /// `None` if the node isn't in the hierarchy.
    pub fn point_count(&self, key: &VoxelKey) -> Option<u32> {
        self.point_counts.get(key).copied()
    }

    /// The part of the node's cube that can hold points, in local coordinates.
    pub fn node_bounds(&self, key: &VoxelKey) -> (Vec3, Vec3) {
        let (min, max) = self.shape().node_cube(key);
        // Clamp both corners into the data box. Written as max/min rather than
        // `clamp` so a cube entirely outside it collapses flat instead of panicking.
        let (data_min, data_max) = self.data_bounds;
        let clip = |corner: Vec3| corner.max(data_min).min(data_max);
        let (min, max) = (clip(min), clip(max));
        match self
            .shown
            .and_then(|kind| self.estimated_heights(kind, key))
        {
            Some((low, high)) => (min.with_z(low), max.with_z(high)),
            None => (min, max),
        }
    }

    /// The range of `kind` heights in a node: measured if it's been loaded,
    /// or else guessed from its nearest loaded ancestor. An ancestor covers
    /// the node's ground with a sparser sample of points, so its range is
    /// close but can miss the node's highest and lowest points; it's padded
    /// to make that unlikely. `None` before anything has loaded.
    fn estimated_heights(&self, kind: HeightKind, key: &VoxelKey) -> Option<(f32, f32)> {
        let known = &self.known_heights[kind];
        if let Some(range) = known.get(key) {
            return Some(*range);
        }
        let mut ancestor = key.parent();
        while let Some(key) = ancestor {
            if let Some(&(low, high)) = known.get(&key) {
                let pad = 0.1 * (high - low) + self.node_spacing(&key);
                return Some((low - pad, high + pad));
            }
            ancestor = key.parent();
        }
        None
    }

    /// Each level adds points between its parent's, halving the spacing.
    fn node_spacing(&self, key: &VoxelKey) -> f32 {
        self.shape().node_spacing(key)
    }

    /// The cube and spacing of the octree, without the data.
    pub fn shape(&self) -> OctreeShape {
        OctreeShape {
            halfsize: self.halfsize,
            centre: self.centre,
            spacing: self.spacing,
        }
    }
}

/// The octree's root cube and point spacing: enough to know any node's cube
/// and spacing from its key. The renderer keeps one to size points by their
/// spacing (see [`finer_levels`]).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct OctreeShape {
    /// Half the side of the root cube.
    pub halfsize: f32,
    /// The root cube's centre, in local coordinates (see [`Octree`]).
    pub centre: Vec3,
    /// Average distance between points in the root node, in metres.
    pub spacing: f32,
}

impl OctreeShape {
    /// Average distance between a node's points, in metres. Each level adds
    /// points between its parent's, halving the spacing.
    pub fn node_spacing(&self, key: &VoxelKey) -> f32 {
        self.spacing / 2_f32.powi(key.level)
    }

    /// The centre of a node's whole cube (not clipped to the data), in local
    /// coordinates. Its children split the cube at this point.
    pub fn node_centre(&self, key: &VoxelKey) -> Vec3 {
        let side = self.node_side(key);
        self.root_min() + (Vec3::new(key.x as f32, key.y as f32, key.z as f32) + 0.5) * side
    }

    /// A node's whole cube (not clipped to the data), as its lowest and
    /// highest corners in local coordinates.
    pub fn node_cube(&self, key: &VoxelKey) -> (Vec3, Vec3) {
        let side = self.node_side(key);
        let min = self.root_min() + Vec3::new(key.x as f32, key.y as f32, key.z as f32) * side;
        (min, min + Vec3::splat(side))
    }

    /// The length of a node's cube's sides, in metres.
    fn node_side(&self, key: &VoxelKey) -> f32 {
        2.0 * self.halfsize / 2_f32.powi(key.level)
    }

    /// The root cube's lowest corner.
    fn root_min(&self) -> Vec3 {
        self.centre - Vec3::splat(self.halfsize)
    }
}

/// Which of its parent's eight octants a node fills: bit 0 set for the
/// upper half in X, bit 1 in Y, bit 2 in Z. `points.wgsl` numbers octants
/// the same way.
pub fn octant(key: &VoxelKey) -> usize {
    ((key.x & 1) | (key.y & 1) << 1 | (key.z & 1) << 2) as usize
}

/// A node being drawn, as [`finest_spacing`] needs it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DrawnNode {
    pub key: VoxelKey,
    /// How far apart its points are where it has them, in metres.
    pub spacing: f32,
    /// How far apart its points would be spread over its whole cube: no
    /// less than `spacing`, and more for a node whose points are bunched
    /// in one part of it.
    pub spread_spacing: f32,
}

impl DrawnNode {
    /// A node with `count` points `spacing` apart, in an octree of `shape`.
    pub fn new(shape: &OctreeShape, key: VoxelKey, spacing: f32, count: u32) -> Self {
        let side = 2.0 * shape.halfsize / 2_f32.powi(key.level);
        Self {
            key,
            spacing,
            spread_spacing: spacing.max(side / (count.max(1) as f32).sqrt()),
        }
    }
}

/// For each drawn node, the smallest spacing of it and the drawn nodes below
/// it in each of its octants (see [`octant`]): its own spacing where nothing
/// finer is drawn there.
///
/// The octree is additive: a node stays drawn under its children, and where
/// several levels are drawn their points add up to about the density of the
/// finest one. So a point should be sized by the finest node drawn around
/// it, not by its own node's spacing, or a parent's big points cover its
/// children's small ones. The renderer gives each node these spacings, and
/// the vertex shader lets each point shrink to as little as its octant's
/// (see `AdaptiveSize::diameter_px` in the renderer). Bounding it by what's
/// drawn, rather than trusting the LOD to have refined, means a parent's
/// points stay big over a child that hasn't loaded yet, that the point budget
/// left out, or that holds fewer points than its level should.
///
/// Nodes below count with their `spread_spacing`: one that only has points
/// in a corner of an octant mustn't shrink the points across all of it.
pub fn finest_spacing(drawn: &[DrawnNode]) -> HashMap<VoxelKey, [f32; 8]> {
    let mut finest: HashMap<VoxelKey, [f32; 8]> = drawn
        .iter()
        .map(|node| (node.key, [node.spacing; 8]))
        .collect();
    for node in drawn {
        // Walk up from the node, telling each drawn ancestor about it in the
        // octant the path down goes through.
        let mut child = node.key;
        while let Some(parent) = child.parent() {
            if let Some(octants) = finest.get_mut(&parent) {
                let slot = &mut octants[octant(&child)];
                *slot = slot.min(node.spread_spacing);
            }
            child = parent;
        }
    }
    finest
}

/// What node selection needs to know about the camera.
pub struct View {
    frustum: Frustum,
    /// A subcloud's outline that nodes must be above.
    clip: Option<Footprint>,
    eye: Vec3,
    pixel_scale: PixelScale,
}

/// How a length in metres becomes pixels on screen.
#[derive(Clone, Copy, Debug)]
enum PixelScale {
    /// `px = length / distance * scale`: further away looks smaller.
    Perspective(f32),
    /// `px = length * scale` at any distance.
    Orthographic(f32),
}

/// How many pixels a metre covers on screen: at a depth of 1 m in
/// perspective (divide by the depth for others), or at any depth in
/// orthographic. Node selection and the point shader both use this, so
/// they agree on how far apart points look.
pub fn pixel_scale(camera: &OrbitCamera, viewport_px: [u32; 2]) -> f32 {
    let height = viewport_px[1].max(1) as f32;
    match camera.projection() {
        Projection::Perspective => height / (2.0 * (camera.fov_y * 0.5).tan()),
        Projection::Orthographic => height / (2.0 * camera.half_height()),
    }
}

impl View {
    pub fn new(camera: &OrbitCamera, viewport_px: [u32; 2]) -> Self {
        let [width, height] = viewport_px.map(|v| v.max(1) as f32);
        let scale = pixel_scale(camera, viewport_px);
        let pixel_scale = match camera.projection() {
            Projection::Perspective => PixelScale::Perspective(scale),
            Projection::Orthographic => PixelScale::Orthographic(scale),
        };
        Self {
            frustum: Frustum::from_view_projection(camera.view_projection(width / height)),
            clip: None,
            eye: camera.eye(),
            pixel_scale,
        }
    }

    /// Also skips nodes entirely outside `footprint`, so detail is only spent
    /// on what will be drawn.
    pub fn clipped_to(self, footprint: Footprint) -> Self {
        Self {
            clip: Some(footprint),
            ..self
        }
    }

    fn sees_box(&self, min: Vec3, max: Vec3) -> bool {
        box_touches_planes(&self.frustum.planes, min, max)
            && self
                .clip
                .is_none_or(|footprint| footprint.touches_box(min, max))
    }

    /// Approximate on-screen size in pixels of `length` metres at `distance`.
    fn projected_px(&self, length: f32, distance: f32) -> f32 {
        match self.pixel_scale {
            PixelScale::Perspective(scale) => length * scale / distance.max(1e-6),
            PixelScale::Orthographic(scale) => length * scale,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LodSettings {
    /// Stop adding nodes once this many points are selected.
    pub point_budget: u64,
    /// Refine a node while its points would be further apart than this on screen.
    pub target_spacing_px: f32,
}

impl Default for LodSettings {
    fn default() -> Self {
        Self {
            point_budget: 5_000_000,
            target_spacing_px: 2.0,
        }
    }
}

impl LodSettings {
    /// These settings, but loading no detail finer than `finest_px` apart on
    /// screen: there's no use loading points closer together than they
    /// can be drawn.
    pub fn no_finer_than(self, finest_px: f32) -> Self {
        Self {
            target_spacing_px: self.target_spacing_px.max(finest_px),
            ..self
        }
    }

    /// Each of `clouds` clouds' share of these settings, drawn together:
    /// the whole point budget for one, an even split for two.
    pub fn shared_by(self, clouds: usize) -> Self {
        Self {
            point_budget: self.point_budget / clouds.max(1) as u64,
            ..self
        }
    }
}

#[derive(Debug, Default)]
pub struct Selection {
    /// Nodes to draw, most important (coarsest, nearest) first. Every node's
    /// parent comes before it, so a prefix of this list is a hole-free cloud.
    pub keys: Vec<VoxelKey>,
    /// Total points in `keys`.
    pub points: u64,
}

/// Picks the nodes to draw: traverses from the root, skipping nodes outside the
/// view and refining nodes whose points would look too sparse, until the point
/// budget runs out.
///
/// A priority queue ordered by projected point spacing means the budget goes to
/// the nodes that look sparsest on screen first, rather than to whichever branch
/// a depth-first walk happens to reach first.
pub fn select_nodes(octree: &Octree, view: &View, settings: &LodSettings) -> Selection {
    let mut selection = Selection::default();
    let mut queue: BinaryHeap<Candidate> = Candidate::new(octree, view, VoxelKey::ROOT)
        .into_iter()
        .collect();

    while let Some(candidate) = queue.pop() {
        let count = octree.point_count(&candidate.key).map_or(0, u64::from);
        // Always allow the first node, so a tiny budget still shows something.
        if selection.points + count > settings.point_budget && !selection.keys.is_empty() {
            break;
        }
        selection.points += count;
        // Empty nodes aren't drawn, but their children may still hold points.
        if count > 0 {
            selection.keys.push(candidate.key);
        }
        if candidate.spacing_px > settings.target_spacing_px {
            queue.extend(
                candidate
                    .key
                    .children()
                    .into_iter()
                    .filter_map(|child| Candidate::new(octree, view, child)),
            );
        }
    }
    selection
}

/// Roughly how high the points above `footprint` reach: the height ranges in
/// `known` (the actual points' ranges of nodes loaded so far) of the finest
/// nodes there. Finer nodes cover less ground, so fit the points under the
/// footprint more tightly. `None` if no node there has a known range.
pub fn z_range_under(
    octree: &Octree,
    footprint: &Footprint,
    known: &HashMap<VoxelKey, (f32, f32)>,
) -> Option<(f32, f32)> {
    let touches = |key: &VoxelKey| {
        octree.point_count(key).is_some() && {
            let (min, max) = octree.node_bounds(key);
            footprint.touches_box(min, max)
        }
    };
    if !touches(&VoxelKey::ROOT) {
        return None;
    }
    // Depth first, finishing each node's children before the node itself,
    // so a node's range is only used where none of its children has one.
    let mut finest: HashMap<VoxelKey, (f32, f32)> = HashMap::new();
    let mut stack = vec![(VoxelKey::ROOT, false)];
    while let Some((key, children_done)) = stack.pop() {
        if !children_done {
            stack.push((key, true));
            stack.extend(
                key.children()
                    .into_iter()
                    .filter(&touches)
                    .map(|c| (c, false)),
            );
            continue;
        }
        let from_children = key
            .children()
            .iter()
            .filter_map(|child| finest.remove(child))
            .reduce(union);
        if let Some(range) = from_children.or_else(|| known.get(&key).copied()) {
            finest.insert(key, range);
        }
    }
    finest.remove(&VoxelKey::ROOT)
}

fn union((low_a, high_a): (f32, f32), (low_b, high_b): (f32, f32)) -> (f32, f32) {
    (low_a.min(low_b), high_a.max(high_b))
}

/// A node waiting in the traversal queue.
struct Candidate {
    key: VoxelKey,
    /// How far apart this node's points appear on screen, in pixels.
    spacing_px: f32,
}

impl Candidate {
    /// `None` if the node doesn't exist or is outside the view.
    fn new(octree: &Octree, view: &View, key: VoxelKey) -> Option<Self> {
        octree.point_count(&key)?;
        let (min, max) = octree.node_bounds(&key);
        if !view.sees_box(min, max) {
            return None;
        }
        // Distance to the node's bounding sphere: zero or less when the eye is
        // inside it, which `projected_px` turns into "very detailed".
        let centre = (min + max) * 0.5;
        let radius = (max - min).length() * 0.5;
        let distance = view.eye.distance(centre) - radius;
        Some(Self {
            key,
            spacing_px: view.projected_px(octree.node_spacing(&key), distance),
        })
    }
}

// `BinaryHeap` needs a total order. `f32` only has a partial one (NaN), so
// order by `total_cmp` and define equality to match.
impl Ord for Candidate {
    fn cmp(&self, other: &Self) -> Ordering {
        self.spacing_px.total_cmp(&other.spacing_px)
    }
}

impl PartialOrd for Candidate {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for Candidate {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for Candidate {}

/// The six planes bounding what the camera can see.
struct Frustum {
    /// Each plane is `(normal, d)`, with points inside where `normal·p + d >= 0`.
    planes: [Vec4; 6],
}

impl Frustum {
    /// Gribb–Hartmann plane extraction, for wgpu's 0..1 clip-space depth.
    fn from_view_projection(m: Mat4) -> Self {
        let [r0, r1, r2, r3] = [0, 1, 2, 3].map(|i| m.row(i));
        Self {
            planes: [r3 + r0, r3 - r0, r3 + r1, r3 - r1, r2, r3 - r2],
        }
    }
}

/// Whether a box is at least partly on the inside of every plane.
/// Conservative: may say yes for a box just outside where two planes meet,
/// which only costs drawing an extra node.
pub fn box_touches_planes(planes: &[Vec4], min: Vec3, max: Vec3) -> bool {
    planes.iter().all(|plane| {
        let normal = plane.truncate();
        // The corner furthest along the normal; if even that is outside,
        // the whole box is.
        let corner = Vec3::select(normal.cmpge(Vec3::ZERO), max, min);
        normal.dot(corner) + plane.w >= 0.0
    })
}

#[cfg(test)]
mod tests {
    use glam::Vec2;

    use super::*;
    use crate::subcloud::{Line, Subcloud};

    fn budget_shared_by(clouds: usize) -> u64 {
        let settings = LodSettings {
            point_budget: 5_000_000,
            ..LodSettings::default()
        };
        settings.shared_by(clouds).point_budget
    }

    #[test]
    fn shared_by_should_give_one_cloud_the_whole_budget() {
        assert_eq!(budget_shared_by(1), 5_000_000);
    }

    #[test]
    fn shared_by_should_halve_it_for_two_clouds() {
        assert_eq!(budget_shared_by(2), 2_500_000);
    }

    #[test]
    fn shared_by_should_keep_the_budget_with_nothing_shown() {
        assert_eq!(budget_shared_by(0), 5_000_000);
    }

    const HALFSIZE: f32 = 100.0;
    const VIEWPORT: [u32; 2] = [1000, 1000];

    /// Every node down to `depth`, each holding `points_per_node` points.
    fn full_octree(depth: i32, points_per_node: u32) -> Octree {
        let mut counts = HashMap::new();
        let mut level = vec![VoxelKey::ROOT];
        for _ in 0..=depth {
            counts.extend(level.iter().map(|key| (*key, points_per_node)));
            level = level.iter().flat_map(|key| key.children()).collect();
        }
        let cube = (Vec3::splat(-HALFSIZE), Vec3::splat(HALFSIZE));
        Octree::new(HALFSIZE, 10.0, cube, counts)
    }

    fn camera(target: Vec3, distance: f32) -> OrbitCamera {
        let mut camera = OrbitCamera::default();
        camera.frame_bounds(Vec3::splat(-HALFSIZE), Vec3::splat(HALFSIZE));
        camera.target = target;
        camera.distance = distance;
        camera
    }

    fn select(octree: &Octree, camera: &OrbitCamera, settings: &LodSettings) -> Selection {
        select_nodes(octree, &View::new(camera, VIEWPORT), settings)
    }

    #[test]
    fn select_nodes_should_pick_only_root_when_far_away() {
        let octree = full_octree(3, 1000);
        let selection = select(
            &octree,
            &camera(Vec3::ZERO, 100_000.0),
            &LodSettings::default(),
        );
        assert_eq!(selection.keys, vec![VoxelKey::ROOT]);
    }

    #[test]
    fn select_nodes_should_reach_deepest_level_when_camera_is_inside() {
        let octree = full_octree(3, 1000);
        let selection = select(&octree, &camera(Vec3::ZERO, 1.0), &LodSettings::default());
        let deepest = selection.keys.iter().map(|key| key.level).max();
        assert_eq!(deepest, Some(3));
    }

    #[test]
    fn select_nodes_should_skip_everything_behind_the_camera() {
        let octree = full_octree(3, 1000);
        // Yaw +90° puts the eye on +Y of the target, looking towards -Y,
        // away from the cloud.
        let mut camera = camera(Vec3::new(0.0, -1000.0, 0.0), 10.0);
        camera.yaw = std::f32::consts::FRAC_PI_2;
        let selection = select(&octree, &camera, &LodSettings::default());
        assert!(selection.keys.is_empty(), "{:?}", selection.keys);
    }

    #[test]
    fn select_nodes_should_cull_far_corner_when_zoomed_into_near_corner() {
        let octree = full_octree(3, 1000);
        // The default camera looks along +Y and down, so the -X-Y-Z corner
        // is behind it.
        let camera = camera(Vec3::splat(50.0), 20.0);
        let far_corner = VoxelKey {
            level: 3,
            x: 0,
            y: 0,
            z: 0,
        };
        let selection = select(&octree, &camera, &LodSettings::default());
        assert!(!selection.keys.contains(&far_corner));
    }

    #[test]
    fn select_nodes_should_stop_at_point_budget() {
        let octree = full_octree(3, 1000);
        let settings = LodSettings {
            point_budget: 10_500,
            ..LodSettings::default()
        };
        let selection = select(&octree, &camera(Vec3::ZERO, 1.0), &settings);
        assert_eq!(selection.points, 10_000);
    }

    #[test]
    fn select_nodes_should_list_parents_before_children() {
        let octree = full_octree(3, 1000);
        let selection = select(
            &octree,
            &camera(Vec3::splat(50.0), 20.0),
            &LodSettings::default(),
        );
        let position = |key: &VoxelKey| selection.keys.iter().position(|k| k == key);
        let out_of_order: Vec<_> = selection
            .keys
            .iter()
            .filter(|key| {
                key.parent()
                    .is_some_and(|parent| position(&parent) > position(key))
            })
            .collect();
        assert!(out_of_order.is_empty(), "{out_of_order:?}");
    }

    #[test]
    fn select_nodes_should_traverse_through_empty_nodes() {
        let mut octree = full_octree(2, 1000);
        octree.point_counts.insert(VoxelKey::ROOT, 0);
        // Far enough to see the whole cube, close enough to want every level.
        let selection = select(&octree, &camera(Vec3::ZERO, 500.0), &LodSettings::default());
        assert_eq!(selection.keys.len(), 8 + 64);
    }

    #[test]
    fn select_nodes_should_refine_evenly_in_orthographic() {
        let octree = full_octree(5, 1);
        let mut camera = OrbitCamera::default();
        camera.set_projection(Projection::Orthographic);
        camera.frame_bounds(Vec3::splat(-HALFSIZE), Vec3::splat(HALFSIZE));
        // Framed, the root's 10 m spacing is about 27 px, so levels 0..=3 are
        // still sparser than 2 px and get refined. Distance doesn't matter, so
        // that holds for every node: all of levels 0..=4 and none of level 5.
        let selection = select(&octree, &camera, &LodSettings::default());
        assert_eq!(selection.keys.len(), 1 + 8 + 64 + 512 + 4096);
    }

    /// A 2 m slab running east–west at y = 60, across the whole cube.
    fn slab() -> Footprint {
        let mut subcloud = Subcloud::new(Vec3::splat(-HALFSIZE), Vec3::splat(HALFSIZE));
        subcloud.line = Line {
            start: Vec2::new(-100.0, 60.0),
            end: Vec2::new(100.0, 60.0),
            width: 2.0,
        };
        subcloud.footprint()
    }

    #[test]
    fn select_nodes_should_skip_nodes_outside_the_footprint() {
        let octree = full_octree(3, 1000);
        let view = View::new(&camera(Vec3::ZERO, 500.0), VIEWPORT).clipped_to(slab());
        let selection = select_nodes(&octree, &view, &LodSettings::default());

        let outside: Vec<_> = selection
            .keys
            .iter()
            .filter(|key| {
                let (min, max) = octree.node_bounds(key);
                min.y > 61.0 || max.y < 59.0
            })
            .collect();
        assert!(
            !selection.keys.is_empty() && outside.is_empty(),
            "{outside:?}"
        );
    }

    fn small_circle() -> Footprint {
        Footprint::Circle {
            centre: Vec2::new(12.5, 12.5),
            radius: 1.0,
        }
    }

    fn level_3_under_small_circle(z: i32) -> VoxelKey {
        VoxelKey {
            level: 3,
            x: 4,
            y: 4,
            z,
        }
    }

    #[test]
    fn z_range_under_should_prefer_the_finest_known_nodes() {
        let octree = full_octree(3, 1000);
        let known = HashMap::from([
            // The whole site, including a tall building far away.
            (VoxelKey::ROOT, (-90.0, 80.0)),
            (level_3_under_small_circle(1), (-70.0, -60.0)),
            (level_3_under_small_circle(2), (-55.0, -40.0)),
        ]);
        let range = z_range_under(&octree, &small_circle(), &known);
        assert_eq!(range, Some((-70.0, -40.0)));
    }

    #[test]
    fn z_range_under_should_ignore_known_nodes_away_from_the_footprint() {
        let octree = full_octree(3, 1000);
        let elsewhere = VoxelKey {
            level: 3,
            x: 0,
            y: 0,
            z: 0,
        };
        let known = HashMap::from([(elsewhere, (-100.0, -90.0))]);
        assert_eq!(z_range_under(&octree, &small_circle(), &known), None);
    }

    #[test]
    fn node_bounds_should_clip_cube_to_data_bounds() {
        // A flat site: 2 m of data inside a 200 m cube.
        let flat = (
            Vec3::new(-100.0, -100.0, -1.0),
            Vec3::new(100.0, 100.0, 1.0),
        );
        let octree = Octree::new(HALFSIZE, 10.0, flat, HashMap::new());
        let (min, max) = octree.node_bounds(&VoxelKey::ROOT);
        assert_eq!((min.z, max.z), (-1.0, 1.0));
    }

    #[test]
    fn node_bounds_should_take_a_shown_height_from_the_node_or_its_ancestor() {
        let mut octree = full_octree(2, 1);
        let child = VoxelKey::ROOT.children()[0];
        let grandchild = child.children()[0];
        octree.record_heights(VoxelKey::ROOT, HeightKind::AboveGround, (0.0, 40.0));
        octree.record_heights(child, HeightKind::AboveGround, (2.0, 30.0));
        octree.show_heights(Some(HeightKind::AboveGround));

        let (min, max) = octree.node_bounds(&child);
        assert_eq!((min.z, max.z), (2.0, 30.0));
        // Not loaded: the child's range, padded by 10% and its point spacing.
        let (min, max) = octree.node_bounds(&grandchild);
        assert!((min.z + 5.8).abs() < 1e-4 && (max.z - 37.8).abs() < 1e-4);
        // The cubes' X and Y still apply.
        assert_eq!(max.x, octree.node_bounds(&VoxelKey::ROOT).0.x + 50.0);

        octree.show_heights(None);
        assert_eq!(octree.node_bounds(&child).0.z, -HALFSIZE);
    }

    fn key(level: i32, x: i32, y: i32, z: i32) -> VoxelKey {
        VoxelKey { level, x, y, z }
    }

    /// A drawn node whose points fill its cube.
    fn filled(key: VoxelKey, spacing: f32) -> DrawnNode {
        DrawnNode {
            key,
            spacing,
            spread_spacing: spacing,
        }
    }

    #[test]
    fn finest_spacing_should_find_the_finest_drawn_node_in_each_octant() {
        let root = VoxelKey::ROOT;
        // Octant 1 (upper X) is drawn three levels deeper, octant 6 (upper Y
        // and Z) one; the rest aren't refined.
        let drawn = [
            filled(root, 8.0),
            filled(key(1, 1, 0, 0), 4.0),
            filled(key(2, 2, 1, 0), 2.0),
            filled(key(3, 5, 2, 1), 1.0),
            filled(key(1, 0, 1, 1), 4.0),
        ];
        let finest = finest_spacing(&drawn);
        assert_eq!(finest[&root], [8.0, 1.0, 8.0, 8.0, 8.0, 8.0, 4.0, 8.0]);
        // The level 2 node is in its parent's octant 2 (upper Y), the level
        // 3 node in its parent's octant 1 | 4.
        assert_eq!(
            finest[&key(1, 1, 0, 0)],
            [4.0, 4.0, 1.0, 4.0, 4.0, 4.0, 4.0, 4.0]
        );
        assert_eq!(finest[&key(2, 2, 1, 0)][5], 1.0);
        assert_eq!(finest[&key(3, 5, 2, 1)], [1.0; 8]);
    }

    #[test]
    fn finest_spacing_should_keep_a_parents_spacing_over_sparser_children() {
        // A child holding fewer points than its level should (as writers do
        // in sparse areas) mustn't make its parent's points shrink.
        let drawn = [filled(VoxelKey::ROOT, 1.0), filled(key(1, 0, 0, 0), 2.0)];
        assert_eq!(finest_spacing(&drawn)[&VoxelKey::ROOT], [1.0; 8]);
    }

    #[test]
    fn finest_spacing_should_not_let_a_bunched_child_shrink_its_whole_octant() {
        let shape = full_octree(1, 1).shape();
        // 100 points 0.5 m apart, in one 5 m patch of a 100 m cube: spread
        // over the cube they'd be 10 m apart.
        let child = DrawnNode::new(&shape, key(1, 0, 0, 0), 0.5, 100);
        assert_eq!(child.spread_spacing, 10.0);
        let drawn = [filled(VoxelKey::ROOT, 2.0), child];
        assert_eq!(finest_spacing(&drawn)[&VoxelKey::ROOT][0], 2.0);
    }

    #[test]
    fn finest_spacing_should_see_through_nodes_that_are_not_drawn() {
        // The level 1 node is empty or still loading: the root's points
        // there can still shrink to the level 2 node's spacing.
        let drawn = [filled(VoxelKey::ROOT, 8.0), filled(key(2, 3, 3, 3), 2.0)];
        let finest = finest_spacing(&drawn);
        assert_eq!(finest[&VoxelKey::ROOT][7], 2.0);
        assert_eq!(finest.len(), 2);
    }

    #[test]
    fn octree_shape_should_put_a_childs_centre_in_its_octant() {
        let octree = full_octree(2, 1);
        let shape = octree.shape();
        let parent = key(1, 0, 1, 0);
        for child in parent.children() {
            let offset = shape.node_centre(&child) - shape.node_centre(&parent);
            let bits = usize::from(offset.x > 0.0)
                | usize::from(offset.y > 0.0) << 1
                | usize::from(offset.z > 0.0) << 2;
            assert_eq!(bits, octant(&child), "{child:?}");
        }
        assert_eq!(shape.node_centre(&VoxelKey::ROOT), Vec3::ZERO);
        assert_eq!(shape.node_spacing(&key(2, 0, 0, 0)), 2.5);
    }

    #[test]
    fn pixel_scale_should_turn_spacing_into_the_pixels_selection_uses() {
        let octree = full_octree(0, 1);
        let mut camera = camera(Vec3::ZERO, 1000.0);
        camera.set_projection(Projection::Orthographic);
        let view = View::new(&camera, VIEWPORT);
        let spacing = octree.node_spacing(&VoxelKey::ROOT);
        assert_eq!(
            view.projected_px(spacing, 1.0),
            spacing * pixel_scale(&camera, VIEWPORT)
        );
    }

    #[test]
    fn no_finer_than_should_only_ever_coarsen_the_target() {
        let lod = LodSettings::default();
        assert_eq!(lod.no_finer_than(0.5), lod);
        assert_eq!(lod.no_finer_than(3.0).target_spacing_px, 3.0);
    }

    #[test]
    fn node_bounds_should_follow_an_off_centre_root_cube() {
        // A 200 m cube centred 1000 m east and 50 m below the local origin,
        // as a compared cloud's is in the primary cloud's frame.
        let centre = Vec3::new(1000.0, 0.0, -50.0);
        let data = (
            centre - Vec3::splat(HALFSIZE),
            centre + Vec3::splat(HALFSIZE),
        );
        let octree = Octree::new(HALFSIZE, 10.0, data, HashMap::new()).centred_at(centre);
        assert_eq!(octree.node_bounds(&VoxelKey::ROOT), data);
        assert_eq!(
            octree.node_bounds(&key(1, 1, 0, 1)),
            (
                Vec3::new(1000.0, -100.0, -50.0),
                Vec3::new(1100.0, 0.0, 50.0)
            )
        );
    }

    #[test]
    fn octree_shape_should_put_node_centres_around_an_off_centre_root() {
        let centre = Vec3::new(-20.0, 30.0, 5.0);
        let shape = OctreeShape {
            centre,
            ..full_octree(1, 1).shape()
        };
        assert_eq!(shape.node_centre(&VoxelKey::ROOT), centre);
        assert_eq!(
            shape.node_centre(&key(1, 0, 1, 0)),
            centre + Vec3::new(-50.0, 50.0, -50.0)
        );
        let (min, max) = shape.node_cube(&key(1, 0, 1, 0));
        assert_eq!((min + max) * 0.5, shape.node_centre(&key(1, 0, 1, 0)));
    }

    #[test]
    fn node_bounds_should_split_root_into_octants() {
        let octree = full_octree(1, 1);
        let key = VoxelKey {
            level: 1,
            x: 1,
            y: 0,
            z: 1,
        };
        assert_eq!(
            octree.node_bounds(&key),
            (Vec3::new(0.0, -100.0, 0.0), Vec3::new(100.0, 0.0, 100.0))
        );
    }
}
