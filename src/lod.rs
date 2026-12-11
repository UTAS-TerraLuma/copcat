//! Level of detail: choosing which octree nodes to draw for the current camera.
//!
//! Everything here is pure (no IO, no GPU), so it's cheap to run every frame
//! and easy to unit test.

use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap};

use copc_streaming::VoxelKey;
use glam::{IVec3, Mat4, UVec3, Vec3, Vec4};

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

/// How a node's points are spread, for sizing them adaptively. Measured
/// from the points on the loader thread when the node is decoded.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PointSpread {
    /// How far apart the points are, in metres: see [`node_spacing`].
    pub spacing: f32,
    /// Which cells of the node's cube hold points that aren't [`LONE`]: see
    /// [`occupancy`].
    pub occupancy: u64,
    /// [`LONE`] and [`DENSE`] for each point: see [`neighbour_flags`].
    pub flags: Vec<u8>,
}

impl PointSpread {
    /// Measures `positions`, the points of node `key` in an octree of `shape`.
    pub fn measure(shape: &OctreeShape, key: &VoxelKey, positions: &[[f32; 3]]) -> Self {
        let spacing = node_spacing(shape, key, positions);
        let radii = NeighbourRadii {
            lone: LONE_RADIUS * spacing,
            dense: DENSE_RADIUS * shape.node_spacing(key),
        };
        let flags = neighbour_flags(positions, radii);
        // Lone points sample no surface, so add nothing between a parent's
        // points: only the others count.
        let surface: Vec<[f32; 3]> = positions
            .iter()
            .zip(&flags)
            .filter(|(_, flags)| *flags & LONE == 0)
            .map(|(position, _)| *position)
            .collect();
        Self {
            spacing,
            occupancy: occupancy(shape, key, &surface),
            flags,
        }
    }
}

/// How far apart a node's points are, in metres: measured from the points
/// themselves, or the octree's spacing for the level if there are too few
/// to measure ([`MIN_MEASURED_POINTS`]) or nothing but lone points.
///
/// The octree's spacing is only what the level aims for. Writers put every
/// point of a sparse area in the lowest node there, which then holds many
/// more points than its level's spacing says, and in a sparse cloud a level
/// can hold far fewer.
pub fn node_spacing(shape: &OctreeShape, key: &VoxelKey, positions: &[[f32; 3]]) -> f32 {
    let measured = if positions.len() < MIN_MEASURED_POINTS {
        f32::INFINITY
    } else {
        measured_spacing(positions)
    };
    if measured.is_finite() {
        measured
    } else {
        shape.node_spacing(key)
    }
}

/// The fewest points [`node_spacing`] measures a spacing from. Its voxels
/// are [`VOXELS_PER_SPACING`] spacings wide, so a surface's voxels hold
/// about 9 points each: under 32 points is three or four voxels, nearly
/// all of them only partly covered at the edge of what the points sample,
/// and each counts as covered all over. Such a node measures several times
/// too sparse (the fixture's three-point node measured 23 times its
/// level's spacing), and is better described by its level's.
pub const MIN_MEASURED_POINTS: usize = 32;

/// Roughly how far apart points are on the surfaces they sample, in metres:
/// the square root of the surface area per point. Infinite for fewer than
/// two points, or points all too far apart to sample a surface.
///
/// The area is the number of voxels the points touch times a voxel's face,
/// with voxels a few spacings wide so that every one on a surface holds
/// points. Counting voxels rather than the bounding box means a canopy over
/// the ground counts as two surfaces, a wall as its face rather than its
/// footprint, and a river or a gap between buildings as no surface at all.
///
/// A voxel holding a single point isn't counted, nor is its point: a lone
/// point (an outlier in the air, say) would otherwise add a whole voxel of
/// surface, and a few of them in a node of sparse points make it measure
/// several times sparser than its surfaces are. The voxels' size starts
/// from a guess from the bounding box, which such outliers stretch, so it's
/// measured again with voxels sized from the first measure, and the smaller
/// kept: too big voxels only ever count more surface.
pub fn measured_spacing(positions: &[[f32; 3]]) -> f32 {
    if positions.len() < 2 {
        return f32::INFINITY;
    }
    let count = positions.len() as f32;
    let (min, max) = positions.iter().fold(
        (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)),
        |(min, max), p| (min.min(Vec3::from(*p)), max.max(Vec3::from(*p))),
    );
    // A first guess from the two longest sides of the box, which is right
    // for one flat surface and too small for several.
    let mut sides = (max - min).to_array();
    sides.sort_by(f32::total_cmp);
    let rough = (sides[1] * sides[2] / count).sqrt();
    if !(rough > 0.0 && rough.is_finite()) {
        return rough;
    }
    let Some(first) = surface_spacing(positions, min, VOXELS_PER_SPACING * rough) else {
        return f32::INFINITY;
    };
    surface_spacing(positions, min, VOXELS_PER_SPACING * first)
        .map_or(first, |second| second.min(first))
}

/// The square root of the area of the `voxel`-wide voxels (from `min`)
/// holding two or more of `positions`, per point in them. `None` if no
/// voxel holds two.
fn surface_spacing(positions: &[[f32; 3]], min: Vec3, voxel: f32) -> Option<f32> {
    // Voxels as 21 bits an axis in one u64, which sorts much faster than
    // triples. A cloud more than a million voxels wide shares its last ones.
    const AXIS: u32 = 1 << 21;
    let mut voxels: Vec<u64> = positions
        .iter()
        .map(|p| {
            let v = ((Vec3::from(*p) - min) / voxel)
                .as_uvec3()
                .min(UVec3::splat(AXIS - 1));
            (u64::from(v.z) << 42) | (u64::from(v.y) << 21) | u64::from(v.x)
        })
        .collect();
    voxels.sort_unstable();
    let (mut surface, mut points) = (0_u32, 0_u32);
    for run in voxels.chunk_by(|a, b| a == b) {
        if run.len() > 1 {
            surface += 1;
            points += run.len() as u32;
        }
    }
    (points > 0).then(|| (surface as f32 * voxel * voxel / points as f32).sqrt())
}

/// How many first-guess spacings wide [`measured_spacing`]'s voxels are.
/// Wide enough that a surface sampled several times over (ground under a
/// canopy, say, where the first guess is too small) still has points in
/// almost every voxel it crosses, and narrow enough to see holes.
const VOXELS_PER_SPACING: f32 = 3.0;

/// Cells along each side of a node's cube in [`occupancy`]: 4, so the
/// 64 cells fit a `u64`, 16 in each of the node's octants.
pub const OCCUPANCY_CELLS: u32 = 4;

/// Which cells of a 4 × 4 × 4 grid over node `key`'s cube hold any of
/// `positions`: bit `x + 4 y + 16 z` for the cell `x`, `y`, `z` cells
/// from the cube's lowest corner. Points just outside the cube (rounding)
/// count in the cell at its edge.
///
/// A parent's points shrink to a child's spacing only in cells the child
/// has points in (see [`finest_spacing`]), so a child holding a patch in
/// a corner of its cube doesn't shrink them across the rest of it.
pub fn occupancy(shape: &OctreeShape, key: &VoxelKey, positions: &[[f32; 3]]) -> u64 {
    let (min, max) = shape.node_cube(key);
    let cell = (max - min) / OCCUPANCY_CELLS as f32;
    let last = (OCCUPANCY_CELLS - 1) as f32;
    positions.iter().fold(0, |cells, p| {
        let [x, y, z] = ((Vec3::from(*p) - min) / cell)
            .floor()
            .clamp(Vec3::ZERO, Vec3::splat(last))
            .to_array()
            .map(|c| c as u32);
        cells | 1 << (x + OCCUPANCY_CELLS * (y + OCCUPANCY_CELLS * z))
    })
}

/// Set in [`PointSpread::flags`] for a point with fewer than
/// [`LONE_BELOW`] others of its node within [`LONE_RADIUS`] of its node's
/// spacings: a lone point, with no surface around it to fill.
pub const LONE: u8 = 1;

/// Set in [`PointSpread::flags`] for a point with at least [`DENSE_FROM`]
/// others of its node within [`DENSE_RADIUS`] of its level's spacings: its
/// node holds about as many points around it as its level takes, so the
/// data there was denser and the nodes below hold the rest of it, between
/// this node's points. Only such points shrink where nodes below are drawn
/// (see [`finest_spacing`]).
///
/// Writers keep about one point in each cell of a grid their level's
/// spacing wide (PDAL's cells are 1.16 spacings), and send the rest down.
/// Where the data is denser than that grid, a point has about 9 others
/// within 2 spacings. Where it's sparser, every point there is in this
/// node and the nodes below add nothing near it, though they may hold
/// other things (a tree) in the same part of the cube: the fixture's ground,
/// 1.25 m apart in a root 0.68 m apart, has about 4.
pub const DENSE: u8 = 2;

/// How many other points of its node a point needs within [`LONE_RADIUS`]
/// spacings not to be [`LONE`]. Two: a point along a line (a power line, a
/// pole, a fence wire) has one on each side.
pub const LONE_BELOW: usize = 2;

/// How far around a point to look for the neighbours that keep it from
/// being [`LONE`], in its node's spacings ([`PointSpread::spacing`]). On a
/// surface sampled at the spacing, a circle twice that wide holds about 12
/// points; along a line sampled at it, 4.
pub const LONE_RADIUS: f32 = 2.0;

/// How many other points of its node a point needs within [`DENSE_RADIUS`]
/// level spacings to be [`DENSE`]: two thirds of the 9 a full level has.
pub const DENSE_FROM: usize = 6;

/// How far around a point to look for the neighbours that make it
/// [`DENSE`], in its level's spacings ([`OctreeShape::node_spacing`]).
pub const DENSE_RADIUS: f32 = 2.0;

/// The radii [`neighbour_flags`] counts neighbours within, in metres.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NeighbourRadii {
    pub lone: f32,
    pub dense: f32,
}

/// Hashes [`neighbour_flags`]' packed cells with one multiply: they're
/// made here, not by an attacker, so std's DoS-proof (and slower) hash isn't
/// needed.
#[derive(Default, Clone, Copy)]
struct CellHash;

impl std::hash::BuildHasher for CellHash {
    type Hasher = CellHasher;
    fn build_hasher(&self) -> CellHasher {
        CellHasher(0)
    }
}

struct CellHasher(u64);

impl std::hash::Hasher for CellHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.write_u64(u64::from(*byte));
        }
    }
    fn write_u64(&mut self, value: u64) {
        // Fibonacci hashing: the high bits, which hashbrown uses, mix all of
        // the key's.
        self.0 = (self.0 ^ value).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        self.0 ^= self.0 >> 29;
    }
}

/// [`LONE`] and [`DENSE`] for each of `positions`, from how many others are
/// within `radii` of it. Found with a grid of cells as wide as the larger
/// radius, so each point only looks in its own cell and the 26 around it,
/// and stops counting once it has enough. Without a positive length for a
/// radius, no point is [`LONE`] or [`DENSE`].
pub fn neighbour_flags(positions: &[[f32; 3]], radii: NeighbourRadii) -> Vec<u8> {
    let valid = |radius: f32| radius > 0.0 && radius.is_finite();
    let lone_sq = if valid(radii.lone) {
        radii.lone * radii.lone
    } else {
        -1.0
    };
    let dense_sq = if valid(radii.dense) {
        radii.dense * radii.dense
    } else {
        -1.0
    };
    let cell = lone_sq.max(dense_sq).sqrt();
    let flags_of = |lone: usize, dense: usize| {
        let lone = lone_sq > 0.0 && lone < LONE_BELOW;
        (if lone { LONE } else { 0 }) | (if dense >= DENSE_FROM { DENSE } else { 0 })
    };
    if !valid(cell) || positions.is_empty() {
        return vec![flags_of(0, 0); positions.len()];
    }
    let min = positions
        .iter()
        .fold(Vec3::splat(f32::INFINITY), |min, p| min.min(Vec3::from(*p)));
    // Cells as 21 bits an axis, which covers more than a million cells.
    const AXIS: u32 = 1 << 21;
    let cell_of = |p: &[f32; 3]| {
        ((Vec3::from(*p) - min) / cell)
            .as_uvec3()
            .min(UVec3::splat(AXIS - 1))
    };
    let pack = |c: UVec3| (u64::from(c.z) << 42) | (u64::from(c.y) << 21) | u64::from(c.x);
    let mut sorted: Vec<(u64, u32)> = positions
        .iter()
        .enumerate()
        .map(|(i, p)| (pack(cell_of(p)), i as u32))
        .collect();
    sorted.sort_unstable();
    let mut cells: HashMap<u64, (usize, usize), CellHash> = HashMap::default();
    let mut start = 0;
    for run in sorted.chunk_by(|a, b| a.0 == b.0) {
        cells.insert(run[0].0, (start, start + run.len()));
        start += run.len();
    }
    // Its own cell first, where most neighbours are.
    let offsets: Vec<IVec3> = std::iter::once(IVec3::ZERO)
        .chain(
            (0..27)
                .map(|i| IVec3::new(i % 3 - 1, i / 3 % 3 - 1, i / 9 - 1))
                .filter(|offset| *offset != IVec3::ZERO),
        )
        .collect();
    // The positions in cell order, so a cell's are next to each other.
    let near: Vec<Vec3> = sorted
        .iter()
        .map(|&(_, i)| Vec3::from(positions[i as usize]))
        .collect();
    let mut flags = vec![0; positions.len()];
    let mut ranges = Vec::with_capacity(27);
    let mut start = 0;
    for run in sorted.chunk_by(|a, b| a.0 == b.0) {
        // The cells around this one, looked up once for all its points.
        let centre = cell_of(&positions[run[0].1 as usize]).as_ivec3();
        ranges.clear();
        for offset in &offsets {
            let cell = centre + *offset;
            if cell.min_element() < 0 || cell.max_element() >= AXIS as i32 {
                continue;
            }
            if let Some(&range) = cells.get(&pack(cell.as_uvec3())) {
                ranges.push(range);
            }
        }
        for (at, &(_, index)) in (start..).zip(run) {
            let p = near[at];
            let (mut lone, mut dense) = (0, 0);
            'cells: for &(from, to) in &ranges {
                for (other, q) in (from..).zip(&near[from..to]) {
                    if other == at {
                        continue;
                    }
                    let distance_sq = p.distance_squared(*q);
                    lone += usize::from(distance_sq <= lone_sq);
                    dense += usize::from(distance_sq <= dense_sq);
                    if lone >= LONE_BELOW && dense >= DENSE_FROM {
                        break 'cells;
                    }
                }
            }
            flags[index as usize] = flags_of(lone, dense);
        }
        start += run.len();
    }
    flags
}

/// A node being drawn, as [`finest_spacing`] needs it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DrawnNode {
    pub key: VoxelKey,
    /// How far apart its points are, in metres ([`PointSpread::spacing`]).
    pub spacing: f32,
    /// Where in its cube it has points ([`PointSpread::occupancy`]).
    pub occupancy: u64,
}

/// What the drawn nodes below a node add in each of its octants (see
/// [`octant`]): the finest spacing of any of them, and the cells of the
/// octant where they have points, as [`occupancy`] numbers a cube's.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FinerBelow {
    pub spacing: [f32; 8],
    pub cells: [u64; 8],
}

impl FinerBelow {
    /// Nothing finer than `spacing` drawn anywhere below.
    fn none(spacing: f32) -> Self {
        Self {
            spacing: [spacing; 8],
            cells: [0; 8],
        }
    }

    /// The spacing a point of a node `spacing` apart is never drawn below,
    /// at `offset` from the node's centre in a cube `2 × half_side` wide:
    /// the finest drawn below it in its octant, if that has points in the
    /// point's cell; else its own. `points.wgsl` works it out the same way.
    #[cfg(test)]
    pub fn floor_at(&self, spacing: f32, offset: Vec3, half_side: f32) -> f32 {
        let upper = offset.cmpge(Vec3::ZERO);
        let octant = usize::from(upper.x) | usize::from(upper.y) << 1 | usize::from(upper.z) << 2;
        let within = offset + Vec3::select(upper, Vec3::ZERO, Vec3::splat(half_side));
        let last = (OCCUPANCY_CELLS - 1) as f32;
        let [x, y, z] = (within / half_side * OCCUPANCY_CELLS as f32)
            .floor()
            .clamp(Vec3::ZERO, Vec3::splat(last))
            .to_array()
            .map(|c| c as u32);
        let cell = x + OCCUPANCY_CELLS * (y + OCCUPANCY_CELLS * z);
        if self.cells[octant] >> cell & 1 == 1 {
            self.spacing[octant]
        } else {
            spacing
        }
    }
}

/// Where in the cube of `key`'s ancestor's child `child` (the octant of the
/// ancestor the path down to `key` goes through) node `key`'s `occupancy`
/// is, as that cube's cells: the same cells for the child itself, fewer
/// and coarser for nodes further down, which cover part of a cell or less.
fn occupancy_in(child: &VoxelKey, key: &VoxelKey, occupancy: u64) -> u64 {
    let depth = (key.level - child.level) as u32;
    if depth == 0 {
        return occupancy;
    }
    // Where the node's cube starts in the child's, in the node's cells.
    let [ox, oy, oz] = [
        key.x - (child.x << depth),
        key.y - (child.y << depth),
        key.z - (child.z << depth),
    ]
    .map(|offset| offset as u32 * OCCUPANCY_CELLS);
    let n = OCCUPANCY_CELLS;
    (0..n * n * n)
        .filter(|bit| occupancy >> bit & 1 == 1)
        .fold(0, |cells, bit| {
            let [x, y, z] =
                [ox + bit % n, oy + bit / n % n, oz + bit / (n * n)].map(|c| c >> depth);
            cells | 1 << (x + n * (y + n * z))
        })
}

/// For each drawn node, what the drawn nodes below it add in each of its
/// octants (see [`FinerBelow`]): its own spacing and no cells where
/// nothing finer is drawn there.
///
/// The octree is additive: a node stays drawn under its children, and where
/// several levels are drawn their points add up to about the density of the
/// finest one. So a point should be sized by the finest node drawn around
/// it, not by its own node's spacing, or a parent's big points cover its
/// children's small ones. The renderer gives each node these, and the
/// vertex shader lets each point shrink to as little as its octant's
/// spacing where a finer node has points in its cell (see
/// `AdaptiveSize::diameter_px` in the renderer). Bounding it by what's
/// drawn, rather than trusting the LOD to have refined, means a parent's
/// points stay big over a child that hasn't loaded yet, that the point budget
/// left out, or that holds fewer points than its level should; bounding it
/// by where they have points means a child with points in only part of its
/// cube doesn't shrink the parent's across the rest, where there'd be gaps.
///
/// A node below that's no finer than the node itself changes nothing.
pub fn finest_spacing(drawn: &[DrawnNode]) -> HashMap<VoxelKey, FinerBelow> {
    let mut finest: HashMap<VoxelKey, FinerBelow> = drawn
        .iter()
        .map(|node| (node.key, FinerBelow::none(node.spacing)))
        .collect();
    let own: HashMap<VoxelKey, f32> = drawn.iter().map(|node| (node.key, node.spacing)).collect();
    for node in drawn {
        // Walk up from the node, telling each drawn ancestor about it in the
        // octant the path down goes through.
        let mut child = node.key;
        while let Some(parent) = child.parent() {
            if let Some(below) = finest.get_mut(&parent)
                && node.spacing < own[&parent]
            {
                let octant = octant(&child);
                below.spacing[octant] = below.spacing[octant].min(node.spacing);
                below.cells[octant] |= occupancy_in(&child, &node.key, node.occupancy);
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
            occupancy: u64::MAX,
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
        assert_eq!(
            finest[&root].spacing,
            [8.0, 1.0, 8.0, 8.0, 8.0, 8.0, 4.0, 8.0]
        );
        // The level 2 node is in its parent's octant 2 (upper Y), the level
        // 3 node in its parent's octant 1 | 4.
        assert_eq!(
            finest[&key(1, 1, 0, 0)].spacing,
            [4.0, 4.0, 1.0, 4.0, 4.0, 4.0, 4.0, 4.0]
        );
        assert_eq!(finest[&key(2, 2, 1, 0)].spacing[5], 1.0);
        assert_eq!(finest[&key(3, 5, 2, 1)], FinerBelow::none(1.0));
        // Filled children fill their octants; nothing is below the others.
        assert_eq!(finest[&root].cells, [0, !0, 0, 0, 0, 0, !0, 0]);
    }

    #[test]
    fn finest_spacing_should_keep_a_parents_spacing_over_sparser_children() {
        // A child holding fewer points than its level should (as writers do
        // in sparse areas) mustn't make its parent's points shrink.
        let drawn = [filled(VoxelKey::ROOT, 1.0), filled(key(1, 0, 0, 0), 2.0)];
        assert_eq!(
            finest_spacing(&drawn)[&VoxelKey::ROOT],
            FinerBelow::none(1.0)
        );
    }

    /// The root of a 200 m cube (`full_octree`), 2 m apart, over a child in
    /// octant 0 (`occupancy` in its own cube) 0.1 m apart.
    fn root_over_child(occupancy: u64) -> FinerBelow {
        let drawn = [
            filled(VoxelKey::ROOT, 2.0),
            DrawnNode {
                key: key(1, 0, 0, 0),
                spacing: 0.1,
                occupancy,
            },
        ];
        finest_spacing(&drawn)[&VoxelKey::ROOT]
    }

    #[test]
    fn finest_spacing_should_shrink_a_parent_only_where_a_child_has_points() {
        // A dense patch in the child's lowest corner cell, 25 m wide.
        let below = root_over_child(1);
        let floor = |x: f32, y: f32| below.floor_at(2.0, Vec3::new(x, y, -90.0), HALFSIZE);
        // Over the patch: down to the child's spacing.
        assert_eq!(floor(-90.0, -90.0), 0.1);
        // Elsewhere in the octant, the child has no points: its own.
        assert_eq!(floor(-60.0, -90.0), 2.0);
        assert_eq!(floor(-10.0, -10.0), 2.0);
        // Other octants have nothing below.
        assert_eq!(floor(90.0, -90.0), 2.0);
    }

    #[test]
    fn finest_spacing_should_place_a_grandchilds_points_in_the_childs_cells() {
        // The child (1, 0, 0, 0) is the cube from -100 to 0; its grandchild
        // (2, 1, 0, 1) the cube x -50..0, y -100..-50, z -50..0. Points in
        // the grandchild's top corner cell (12.5 m) are in the child's cell
        // x 3, y 1, z 3 (25 m).
        let drawn = [
            filled(VoxelKey::ROOT, 2.0),
            DrawnNode {
                key: key(2, 1, 0, 1),
                spacing: 0.5,
                occupancy: 1 << 63,
            },
        ];
        let below = finest_spacing(&drawn)[&VoxelKey::ROOT];
        assert_eq!(below.cells[0], 1 << (3 + 4 + 48));
        assert_eq!(below.spacing[0], 0.5);
        let at = Vec3::new(-5.0, -55.0, -5.0);
        assert_eq!(below.floor_at(2.0, at, HALFSIZE), 0.5);
        // The child's cell is coarser: all of it counts, but no more.
        assert_eq!(below.floor_at(2.0, at - 15.0, HALFSIZE), 0.5);
        assert_eq!(below.floor_at(2.0, at - 30.0, HALFSIZE), 2.0);
    }

    #[test]
    fn finest_spacing_should_see_through_nodes_that_are_not_drawn() {
        // The level 1 node is empty or still loading: the root's points
        // there can still shrink to the level 2 node's spacing.
        let drawn = [filled(VoxelKey::ROOT, 8.0), filled(key(2, 3, 3, 3), 2.0)];
        let finest = finest_spacing(&drawn);
        assert_eq!(finest[&VoxelKey::ROOT].spacing[7], 2.0);
        assert_eq!(finest.len(), 2);
    }

    #[test]
    fn occupancy_should_set_the_cells_with_points() {
        let shape = full_octree(1, 1).shape();
        // The root cube is -100..100: cells 50 m wide.
        let points = [
            [-99.0, -99.0, -99.0],
            [99.0, -99.0, -99.0],
            [0.0, 60.0, 99.0],
            // Just outside the cube, by rounding: the cell at its edge.
            [100.01, 100.01, 100.01],
        ];
        let cells = occupancy(&shape, &VoxelKey::ROOT, &points);
        assert_eq!(cells, 1 | 1 << 3 | 1 << (2 + 4 * 3 + 16 * 3) | 1 << 63);
        // A child's cells are its own cube's: 25 m wide.
        assert_eq!(
            occupancy(&shape, &key(1, 1, 1, 1), &[[30.0, 1.0, 1.0]]),
            1 << 1
        );
        assert_eq!(occupancy(&shape, &VoxelKey::ROOT, &[]), 0);
    }

    /// `n` points `step` apart along X from the origin.
    fn line(n: usize, step: f32) -> Vec<[f32; 3]> {
        (0..n).map(|i| [i as f32 * step, 0.0, 0.0]).collect()
    }

    /// The indices of the points `neighbour_flags` gives `flag`, looking
    /// `radius` around for both flags.
    fn flagged(positions: &[[f32; 3]], radius: f32, flag: u8) -> Vec<usize> {
        let radii = NeighbourRadii {
            lone: radius,
            dense: radius,
        };
        let flags = neighbour_flags(positions, radii);
        (0..flags.len()).filter(|&i| flags[i] & flag != 0).collect()
    }

    #[test]
    fn neighbour_flags_should_find_lone_points_without_two_neighbours() {
        // A line 1 m apart: each point has one on each side within 2 m, and
        // the ends one at 1 m and another just within, at 2 m.
        assert!(flagged(&line(10, 1.0), 2.0, LONE).is_empty());
        // 3 m apart, none has a neighbour within 2 m.
        assert_eq!(flagged(&line(4, 3.0), 2.0, LONE), [0, 1, 2, 3]);
        // A pair alone has one neighbour each.
        let mut points = line(10, 0.5);
        points.extend([[50.0, 50.0, 50.0], [50.5, 50.0, 50.0]]);
        assert_eq!(flagged(&points, 2.0, LONE), [10, 11]);
        // The ends of a line 1.5 m apart have only one within 2 m.
        assert_eq!(flagged(&line(5, 1.5), 2.0, LONE), [0, 4]);
    }

    #[test]
    fn neighbour_flags_should_find_dense_points_with_six_neighbours() {
        // A grid 1 m apart, 2 m around: 12 within the circle inside, 5 at a
        // corner, 8 along an edge.
        let grid: Vec<_> = layer(10, 1.0, 0.0).collect();
        let dense = flagged(&grid, 2.0, DENSE);
        assert!(dense.contains(&55) && dense.contains(&5), "{dense:?}");
        assert!(!dense.contains(&0) && !dense.contains(&99), "{dense:?}");
        // The fixture's ground: 1.25 m apart, under a level 0.68 m apart.
        let ground: Vec<_> = layer(10, 1.25, 0.0).collect();
        assert!(flagged(&ground, DENSE_RADIUS * 0.68, DENSE).is_empty());
    }

    #[test]
    fn neighbour_flags_should_flag_nothing_without_a_radius() {
        let radii = |lone, dense| NeighbourRadii { lone, dense };
        let grid: Vec<_> = layer(4, 0.1, 0.0).collect();
        for radius in [0.0, f32::INFINITY, f32::NAN] {
            assert_eq!(
                neighbour_flags(&line(4, 3.0), radii(radius, radius)),
                [0; 4]
            );
            let dense = neighbour_flags(&grid, radii(radius, 1.0));
            assert!(dense.iter().all(|flags| *flags == DENSE), "{dense:?}");
            let lone = neighbour_flags(&line(4, 3.0), radii(1.0, radius));
            assert!(lone.iter().all(|flags| *flags == LONE), "{lone:?}");
        }
        assert!(neighbour_flags(&[], radii(1.0, 1.0)).is_empty());
    }

    /// [`neighbour_flags`] by comparing every pair.
    fn flags_by_brute_force(positions: &[[f32; 3]], radii: NeighbourRadii) -> Vec<u8> {
        let within = |i: usize, radius: f32| {
            let p = Vec3::from(positions[i]);
            (0..positions.len())
                .filter(|&j| {
                    j != i && p.distance_squared(Vec3::from(positions[j])) <= radius * radius
                })
                .count()
        };
        (0..positions.len())
            .map(|i| {
                let lone = if within(i, radii.lone) < LONE_BELOW {
                    LONE
                } else {
                    0
                };
                let dense = if within(i, radii.dense) >= DENSE_FROM {
                    DENSE
                } else {
                    0
                };
                lone | dense
            })
            .collect()
    }

    proptest::proptest! {
        #[test]
        fn neighbour_flags_should_match_comparing_every_pair(
            positions in proptest::collection::vec(
                proptest::array::uniform3(-20.0_f32..20.0), 0..200),
            lone in 0.5_f32..8.0,
            dense in 0.5_f32..8.0,
        ) {
            let radii = NeighbourRadii { lone, dense };
            proptest::prop_assert_eq!(
                neighbour_flags(&positions, radii),
                flags_by_brute_force(&positions, radii)
            );
        }

        #[test]
        fn occupancy_should_set_one_bit_per_point_in_a_cell_it_is_in(
            points in proptest::collection::vec(
                proptest::array::uniform3(-100.0_f32..100.0), 1..50),
        ) {
            let shape = full_octree(1, 1).shape();
            let cells = occupancy(&shape, &VoxelKey::ROOT, &points);
            for p in &points {
                let [x, y, z] = p.map(|c| (((c + 100.0) / 50.0) as u32).min(3));
                proptest::prop_assert!(cells >> (x + 4 * y + 16 * z) & 1 == 1);
            }
            proptest::prop_assert!(cells.count_ones() as usize <= points.len());
        }
    }

    #[test]
    fn measured_spacing_should_find_a_grids_spacing_on_its_face() {
        // A 10 x 10 grid 0.5 m apart, standing up like a wall.
        let wall: Vec<[f32; 3]> = (0..100)
            .map(|i| [3.0, (i % 10) as f32 * 0.5, (i / 10) as f32 * 0.5])
            .collect();
        let spacing = measured_spacing(&wall);
        assert!((spacing - 0.5).abs() < 0.06, "{spacing}");
        assert_eq!(measured_spacing(&wall[..1]), f32::INFINITY);
    }

    /// An `n` x `n` grid `step` apart on the ground, at height `z`.
    fn layer(n: u32, step: f32, z: f32) -> impl Iterator<Item = [f32; 3]> {
        (0..n * n).map(move |i| [(i % n) as f32 * step, (i / n) as f32 * step, z])
    }

    #[test]
    fn measured_spacing_should_count_a_canopy_over_the_ground_as_two_surfaces() {
        // Each layer is 1 m apart; together they'd look 0.7 m apart over
        // the footprint, and points that size would leave gaps in each.
        let two_layers: Vec<_> = layer(40, 1.0, 0.0).chain(layer(40, 1.0, 15.0)).collect();
        let spacing = measured_spacing(&two_layers);
        assert!((spacing - 1.0).abs() < 0.15, "{spacing}");
    }

    #[test]
    fn measured_spacing_should_not_count_holes_as_surface() {
        // Two 20 x 20 m patches 1 m apart, with 60 m of nothing between.
        let patches: Vec<_> = layer(20, 1.0, 0.0)
            .chain(layer(20, 1.0, 0.0).map(|[x, y, z]| [x + 80.0, y, z]))
            .collect();
        let spacing = measured_spacing(&patches);
        assert!((spacing - 1.0).abs() < 0.2, "{spacing}");
    }

    #[test]
    fn measured_spacing_should_not_count_lone_points_as_surface() {
        // Ground 2 m apart over 60 x 60 m, and 30 points scattered through
        // the air over 230 m, as in fixture-sparse.copc.laz. Counting each
        // in a voxel of its own measured the ground nearly 3 times sparser.
        let mut points: Vec<_> = layer(30, 2.0, 0.0).collect();
        let mut rng = 1_u32;
        let mut unit = || {
            rng = rng.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            rng as f32 / u32::MAX as f32
        };
        for _ in 0..30 {
            points.push([
                unit() * 230.0 - 85.0,
                unit() * 230.0 - 85.0,
                10.0 + unit() * 50.0,
            ]);
        }
        let spacing = measured_spacing(&points);
        assert!((spacing - 2.0).abs() < 0.3, "{spacing}");
    }

    #[test]
    fn node_spacing_should_use_the_levels_for_too_few_points() {
        let shape = OctreeShape {
            halfsize: 100.0,
            spacing: 8.0,
            ..OctreeShape::default()
        };
        let grid: Vec<_> = layer(10, 0.5, 0.0).collect();
        let spacing = node_spacing(&shape, &VoxelKey::ROOT, &grid);
        assert!((spacing - 0.5).abs() < 0.06, "{spacing}");
        let few = &grid[..MIN_MEASURED_POINTS - 1];
        assert_eq!(node_spacing(&shape, &VoxelKey::ROOT, few), 8.0);
        assert_eq!(node_spacing(&shape, &key(2, 0, 0, 0), &[]), 2.0);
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
