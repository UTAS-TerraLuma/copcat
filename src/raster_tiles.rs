//! Which tiles of a raster to draw for a view, and which to load: pure
//! arithmetic on its levels ([`crate::raster::Level`]), tested here.
//!
//! # Choosing tiles
//!
//! [`select_tiles`] starts from every tile of the coarsest level and works
//! towards the full resolution, coarse levels first. A tile out of view is
//! dropped. A tile in view is drawn as it is if its texels are no bigger on
//! screen than the view needs (`texel_px` screen pixels, where they're
//! nearest the camera, the level [`choose_level`] picks for that size);
//! otherwise it's replaced by the tiles of the next finer level that cover
//! it, which are judged the same way. Levels needn't nest: the finer tiles
//! covering a tile are those its rectangle touches.
//!
//! So a top-down view at one scale draws one level, a tilted perspective
//! view draws finer tiles near the camera and coarser ones far off, and a
//! view of a corner of a huge raster loads only that corner.
//!
//! # Loading coarse first
//!
//! Every tile visited is loaded, the coarsest level's whole (it's small, and
//! is what any part of the raster falls back to), then each finer level's in
//! turn, so something shows quickly and sharpens as finer tiles arrive. Until
//! a drawn tile has loaded, its ground is drawn from the coarsest loaded
//! tiles that cover it ([`cover`]).
//!
//! # GPU memory
//!
//! [`choose_evictions`] picks which tiles to free when the GPU copies are
//! over budget: the least recently drawn first, never those drawn in the
//! frames kept.

use std::collections::HashSet;

use glam::{Mat4, Vec3, Vec4};

use crate::camera::{OrbitCamera, Projection};
use crate::lod;
use crate::raster::{Level, WorldRect, choose_level};
use crate::subcloud::Footprint;

/// The most tiles [`select_tiles`] draws for one raster: past this it stops
/// refining, so a huge raster seen edge-on can't ask for thousands.
pub const MAX_DRAWN_TILES: usize = 512;

/// One tile of one level of a raster.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TileKey {
    /// 0 is the full resolution; higher are coarser overviews.
    pub level: usize,
    pub tx: u32,
    pub ty: u32,
}

impl TileKey {
    pub fn new(level: usize, tx: u32, ty: u32) -> Self {
        Self { level, tx, ty }
    }
}

/// What tile selection needs to know about the camera.
#[derive(Clone, Copy, Debug)]
pub struct TileView {
    planes: [Vec4; 6],
    eye: Vec3,
    projection: Projection,
    /// Pixels per metre at 1 m (perspective) or at any depth (orthographic):
    /// see [`lod::pixel_scale`].
    pixel_scale: f32,
    /// A subcloud's outline: only tiles above it are drawn.
    clip: Option<Footprint>,
}

impl TileView {
    pub fn new(camera: &OrbitCamera, viewport_px: [u32; 2]) -> Self {
        let [width, height] = viewport_px.map(|side| side.max(1) as f32);
        Self {
            planes: frustum_planes(camera.view_projection(width / height)),
            eye: camera.eye(),
            projection: camera.projection(),
            pixel_scale: lod::pixel_scale(camera, viewport_px),
            clip: None,
        }
    }

    /// Also skips tiles entirely outside `footprint`.
    pub fn clipped_to(self, footprint: Option<Footprint>) -> Self {
        Self {
            clip: footprint,
            ..self
        }
    }

    fn sees(&self, (min, max): (Vec3, Vec3)) -> bool {
        lod::box_touches_planes(&self.planes, min, max)
            && self
                .clip
                .is_none_or(|footprint| footprint.touches_box(min, max))
    }

    /// How many metres one screen pixel covers at the part of a box nearest
    /// the camera.
    fn metres_per_px(&self, (min, max): (Vec3, Vec3)) -> f32 {
        let scale = self.pixel_scale.max(1e-9);
        match self.projection {
            Projection::Orthographic => 1.0 / scale,
            Projection::Perspective => {
                let nearest = self.eye.clamp(min, max);
                // Never closer than a centimetre, so a box around the eye
                // doesn't ask for infinite detail.
                nearest.distance(self.eye).max(0.01) / scale
            }
        }
    }
}

/// Gribb–Hartmann plane extraction for wgpu's 0..1 depth, as `lod` does.
fn frustum_planes(m: Mat4) -> [Vec4; 6] {
    let [r0, r1, r2, r3] = [0, 1, 2, 3].map(|i| m.row(i));
    [r3 + r0, r3 - r0, r3 + r1, r3 - r1, r2, r3 - r2]
}

/// Where a raster's tiles are, for the view: its levels, the frame's origin
/// they're drawn relative to, and the heights (in the frame) they're drawn
/// between.
#[derive(Clone, Copy, Debug)]
pub struct Placement<'a> {
    pub levels: &'a [Level],
    pub origin: [f64; 3],
    /// The lowest and highest the tiles are drawn at, relative to the
    /// origin: one height for a flat sheet, the heights' range for a surface.
    pub z: (f32, f32),
}

impl Placement<'_> {
    /// The box tile `key` is drawn in, relative to the origin.
    pub fn tile_box(&self, key: TileKey) -> Option<(Vec3, Vec3)> {
        let rect = tile_rect(self.levels.get(key.level)?, key)?;
        let local = |[x, y]: [f64; 2]| [(x - self.origin[0]) as f32, (y - self.origin[1]) as f32];
        let ([x0, y0], [x1, y1]) = (local(rect.min), local(rect.max));
        Some((Vec3::new(x0, y0, self.z.0), Vec3::new(x1, y1, self.z.1)))
    }
}

/// The ground tile `key` covers, in world coordinates: the rectangle around
/// it, for a rotated raster.
pub fn tile_rect(level: &Level, key: TileKey) -> Option<WorldRect> {
    let window = level.tile_window(key.tx, key.ty)?;
    let (c0, r0) = (f64::from(window.col), f64::from(window.row));
    let (c1, r1) = (c0 + f64::from(window.width), r0 + f64::from(window.height));
    Some(WorldRect::around(
        [[c0, r0], [c1, r0], [c0, r1], [c1, r1]].map(|[c, r]| level.transform.pixel_to_world(c, r)),
    ))
}

/// Every tile of `level` (index `index`), row by row.
fn all_tiles(level: &Level, index: usize) -> impl Iterator<Item = TileKey> + use<> {
    let (across, down) = (level.tiles_across(), level.tiles_down());
    (0..down).flat_map(move |ty| (0..across).map(move |tx| TileKey::new(index, tx, ty)))
}

/// The tiles to draw a raster with for a view, and those to load for them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TileSelection {
    /// Tiles to draw, coarse levels first. Each covers ground none of the
    /// others do, but for slivers where levels' tiles don't line up.
    pub draw: Vec<TileKey>,
    /// Every tile to load, most important first: the coarsest level's
    /// whole, then the tiles visited on the way to those drawn, level by
    /// level.
    pub load: Vec<TileKey>,
}

/// Chooses the tiles of a raster placed as `placement` says to draw for
/// `view`, with texels no bigger than `texel_px` screen pixels where that's
/// possible (see the module's docs).
pub fn select_tiles(placement: &Placement<'_>, view: &TileView, texel_px: f32) -> TileSelection {
    let levels = placement.levels;
    let Some(coarsest) = levels.len().checked_sub(1) else {
        return TileSelection::default();
    };
    let mut selection = TileSelection {
        draw: Vec::new(),
        load: all_tiles(&levels[coarsest], coarsest).collect(),
    };
    // Visited level by level, coarsest first.
    let mut current: Vec<TileKey> = selection.load.clone();
    for level in (0..=coarsest).rev() {
        let mut finer: Vec<TileKey> = Vec::new();
        let mut finer_seen: HashSet<TileKey> = HashSet::new();
        for (i, &key) in current.iter().enumerate() {
            let Some(bounds) = placement.tile_box(key) else {
                continue;
            };
            if !view.sees(bounds) {
                continue;
            }
            if level != coarsest {
                selection.load.push(key);
            }
            let wanted = choose_level(levels, f64::from(view.metres_per_px(bounds) * texel_px));
            // Refine only while the tiles drawn (those so far, these, and
            // those still to judge at this level) stay within the cap.
            let committed = selection.draw.len() + finer.len() + (current.len() - i);
            let rect = tile_rect(&levels[level], key);
            let children = match rect {
                Some(rect) if wanted < level => levels[level - 1].tiles_in(&rect),
                _ => Vec::new(),
            };
            if children.is_empty() || committed + children.len() > MAX_DRAWN_TILES {
                selection.draw.push(key);
                continue;
            }
            for (tx, ty) in children {
                let child = TileKey::new(level - 1, tx, ty);
                if finer_seen.insert(child) {
                    finer.push(child);
                }
            }
        }
        if level == 0 {
            break;
        }
        current = finer;
    }
    selection
}

/// The tiles to draw `key`'s ground from while it hasn't loaded: those of
/// the finest coarser level whose tiles touching it have all loaded
/// (`loaded` says which have). `None` if no level has.
pub fn cover(
    levels: &[Level],
    key: TileKey,
    loaded: impl Fn(TileKey) -> bool,
) -> Option<Vec<TileKey>> {
    let rect = tile_rect(levels.get(key.level)?, key)?;
    (key.level + 1..levels.len()).find_map(|level| {
        // Shrunk a little, so a tile that only touches the edge isn't needed.
        let inset = levels[level].resolution() * 1e-3;
        let inner = WorldRect::new(
            [rect.min[0] + inset, rect.min[1] + inset],
            [rect.max[0] - inset, rect.max[1] - inset],
        );
        let tiles: Vec<TileKey> = levels[level]
            .tiles_in(&inner)
            .into_iter()
            .map(|(tx, ty)| TileKey::new(level, tx, ty))
            .collect();
        (!tiles.is_empty() && tiles.iter().all(|&tile| loaded(tile))).then_some(tiles)
    })
}

/// A tile on the GPU, as eviction sees it: generic over what it's kept by.
#[derive(Clone, Copy, Debug)]
pub struct CachedTile<K> {
    pub id: K,
    /// The frame it was last drawn or asked for in.
    pub last_used: u64,
    pub bytes: u64,
}

/// The tiles to free so that at most `budget` bytes of `resident` stay:
/// the least recently used first, never one used since frame `keep_since`.
pub fn choose_evictions<K: Copy>(
    mut tiles: Vec<CachedTile<K>>,
    resident: u64,
    budget: u64,
    keep_since: u64,
) -> Vec<K> {
    if resident <= budget {
        return Vec::new();
    }
    tiles.retain(|tile| tile.last_used < keep_since);
    tiles.sort_by_key(|tile| tile.last_used);
    let mut left = resident;
    let mut evicted = Vec::new();
    for tile in tiles {
        if left <= budget {
            break;
        }
        left = left.saturating_sub(tile.bytes);
        evicted.push(tile.id);
    }
    evicted
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::camera::ViewPreset;
    use crate::raster::GeoTransform;

    /// The RGB fixture's levels: 200 x 120 px of 0.5 m over 100 x 60 m from
    /// (500000, 5400000), in 64 px tiles, with overviews of 100 x 60 and
    /// 50 x 30.
    fn rgb_levels() -> Vec<Level> {
        let base = GeoTransform {
            origin_x: 500_000.0,
            pixel_width: 0.5,
            skew_x: 0.0,
            origin_y: 5_400_060.0,
            skew_y: 0.0,
            pixel_height: -0.5,
        };
        [(200, 120), (100, 60), (50, 30)]
            .map(|(width, height)| Level {
                width,
                height,
                tile_width: 64,
                tile_height: 64,
                tiled: true,
                has_mask: false,
                transform: base.for_overview([200, 120], [width, height]),
            })
            .to_vec()
    }

    const ORIGIN: [f64; 3] = [500_050.0, 5_400_030.0, 0.0];

    fn placement(levels: &[Level]) -> Placement<'_> {
        Placement {
            levels,
            origin: ORIGIN,
            z: (0.0, 0.0),
        }
    }

    /// Looking straight down at the middle, `half_height` metres each way,
    /// on a square view `px` pixels on a side.
    fn top_view(half_height: f32, px: u32) -> TileView {
        let mut camera = OrbitCamera::default();
        camera.frame_bounds(Vec3::new(-50.0, -30.0, 0.0), Vec3::new(50.0, 30.0, 0.0));
        camera.set_view(ViewPreset::Top);
        camera.set_projection(Projection::Orthographic);
        camera.set_half_height(half_height);
        TileView::new(&camera, [px, px])
    }

    fn levels_drawn(selection: &TileSelection) -> Vec<usize> {
        let mut levels: Vec<usize> = selection.draw.iter().map(|key| key.level).collect();
        levels.dedup();
        levels
    }

    #[test]
    fn a_far_view_should_draw_only_the_coarsest_level() {
        let levels = rgb_levels();
        // 120 m over 60 px: 2 m a pixel, the coarsest level's texels.
        let selection = select_tiles(&placement(&levels), &top_view(60.0, 60), 1.0);
        assert_eq!(selection.draw, [TileKey::new(2, 0, 0)]);
        assert_eq!(selection.load, [TileKey::new(2, 0, 0)]);
    }

    #[test]
    fn a_closer_view_should_draw_the_level_whose_texels_fit_a_pixel() {
        let levels = rgb_levels();
        // 120 m over 120 px: 1 m a pixel, level 1.
        let selection = select_tiles(&placement(&levels), &top_view(60.0, 120), 1.0);
        assert_eq!(levels_drawn(&selection), [1]);
        assert_eq!(selection.draw.len(), 2, "100 x 60 px in 64 px tiles");
        // 0.5 m a pixel: the full resolution, every tile of it.
        let selection = select_tiles(&placement(&levels), &top_view(60.0, 240), 1.0);
        assert_eq!(levels_drawn(&selection), [0]);
        assert_eq!(selection.draw.len(), 8);
        // Texels may be 2 pixels: one level coarser.
        let selection = select_tiles(&placement(&levels), &top_view(60.0, 240), 2.0);
        assert_eq!(levels_drawn(&selection), [1]);
    }

    #[test]
    fn loading_should_start_with_the_coarsest_level_then_each_finer_one() {
        let levels = rgb_levels();
        let selection = select_tiles(&placement(&levels), &top_view(60.0, 240), 1.0);
        let order: Vec<usize> = selection.load.iter().map(|key| key.level).collect();
        assert_eq!(order[0], 2);
        assert!(order.is_sorted_by(|a, b| a >= b), "{order:?}");
        for key in &selection.draw {
            assert!(selection.load.contains(key), "{key:?} drawn but not loaded");
        }
    }

    #[test]
    fn zoomed_in_on_a_corner_should_draw_only_the_tiles_there() {
        let levels = rgb_levels();
        let mut camera = OrbitCamera::default();
        camera.set_view(ViewPreset::Top);
        camera.set_projection(Projection::Orthographic);
        // 5 m each way around (10, 50) m from the south-west corner: in the
        // north-west tile of the full resolution (0..32, 28..60 m).
        camera.target = Vec3::new(-40.0, 20.0, 0.0);
        camera.set_half_height(5.0);
        let view = TileView::new(&camera, [400, 400]);
        let selection = select_tiles(&placement(&levels), &view, 1.0);
        assert_eq!(selection.draw, [TileKey::new(0, 0, 0)]);
        // Level 1's north-west tile was visited to get there.
        assert!(selection.load.contains(&TileKey::new(1, 0, 0)));
        assert!(!selection.load.contains(&TileKey::new(1, 1, 0)));
    }

    #[test]
    fn a_view_away_from_the_raster_should_draw_nothing() {
        let levels = rgb_levels();
        let mut camera = OrbitCamera::default();
        camera.set_view(ViewPreset::Top);
        camera.set_projection(Projection::Orthographic);
        camera.target = Vec3::new(500.0, 0.0, 0.0);
        camera.set_half_height(10.0);
        let selection = select_tiles(
            &placement(&levels),
            &TileView::new(&camera, [100, 100]),
            1.0,
        );
        assert!(selection.draw.is_empty());
        // The coarsest level still loads, as the fallback for anywhere.
        assert_eq!(selection.load, [TileKey::new(2, 0, 0)]);
    }

    /// A kilometre square at 1 cm, 100 000 px a side, in `tile` px tiles,
    /// with nine overviews each half the last, placed around its middle.
    fn pyramid(tile: u32) -> Vec<Level> {
        let base = GeoTransform {
            origin_x: 0.0,
            pixel_width: 0.01,
            skew_x: 0.0,
            origin_y: 1000.0,
            skew_y: 0.0,
            pixel_height: -0.01,
        };
        (0..10)
            .map(|i| {
                let side = 100_000 >> i;
                Level {
                    width: side,
                    height: side,
                    tile_width: tile,
                    tile_height: tile,
                    tiled: true,
                    has_mask: false,
                    transform: base.for_overview([100_000, 100_000], [side, side]),
                }
            })
            .collect()
    }

    #[test]
    fn a_tilted_perspective_view_should_draw_finer_tiles_near_the_camera() {
        let levels = pyramid(256);
        let placement = Placement {
            levels: &levels,
            origin: [500.0, 500.0, 0.0],
            z: (0.0, 0.0),
        };
        let mut camera = OrbitCamera::default();
        camera.frame_bounds(Vec3::new(-500.0, -500.0, 0.0), Vec3::new(500.0, 500.0, 0.0));
        // Low over the southern edge, looking north across the whole square.
        camera.target = Vec3::new(0.0, -400.0, 0.0);
        camera.distance = 50.0;
        camera.pitch = 0.3;
        let view = TileView::new(&camera, [800, 600]);
        let selection = select_tiles(&placement, &view, 1.0);
        let distance = |key: &TileKey| {
            let (min, max) = placement.tile_box(*key).unwrap();
            ((min + max) * 0.5).distance(camera.eye())
        };
        let nearest = selection
            .draw
            .iter()
            .min_by(|a, b| distance(a).total_cmp(&distance(b)))
            .unwrap();
        let farthest = selection
            .draw
            .iter()
            .max_by(|a, b| distance(a).total_cmp(&distance(b)))
            .unwrap();
        assert!(
            nearest.level + 3 <= farthest.level,
            "nearest {nearest:?}, farthest {farthest:?}"
        );
        assert!(selection.draw.len() <= MAX_DRAWN_TILES);
    }

    #[test]
    fn a_subcloud_should_draw_only_the_tiles_above_it() {
        let levels = rgb_levels();
        let circle = Footprint::Circle {
            centre: glam::Vec2::new(-40.0, 20.0),
            radius: 2.0,
        };
        let view = top_view(60.0, 240).clipped_to(Some(circle));
        let selection = select_tiles(&placement(&levels), &view, 1.0);
        assert_eq!(selection.draw, [TileKey::new(0, 0, 0)]);
    }

    #[test]
    fn select_tiles_should_stop_refining_at_the_cap() {
        // In 16 px tiles: millions at full detail.
        let levels = pyramid(16);
        let placement = Placement {
            levels: &levels,
            origin: [500.0, 500.0, 0.0],
            z: (0.0, 0.0),
        };
        let mut camera = OrbitCamera::default();
        camera.set_view(ViewPreset::Top);
        camera.set_projection(Projection::Orthographic);
        camera.set_half_height(500.0);
        let selection = select_tiles(&placement, &TileView::new(&camera, [4000, 4000]), 1.0);
        assert!(
            selection.draw.len() <= MAX_DRAWN_TILES,
            "{}",
            selection.draw.len()
        );
        assert!(selection.draw.len() > MAX_DRAWN_TILES / 8);
    }

    #[test]
    fn cover_should_use_the_finest_coarser_level_fully_loaded() {
        let levels = rgb_levels();
        let key = TileKey::new(0, 1, 0);
        // Nothing loaded.
        assert_eq!(cover(&levels, key, |_| false), None);
        // The coarsest is.
        let coarsest = TileKey::new(2, 0, 0);
        assert_eq!(
            cover(&levels, key, |tile| tile == coarsest),
            Some(vec![coarsest])
        );
        // Level 1's tile over it is too, so it's preferred.
        let level_1 = TileKey::new(1, 0, 0);
        assert_eq!(
            cover(&levels, key, |tile| tile == coarsest || tile == level_1),
            Some(vec![level_1])
        );
        // Full-resolution tile (3, 1) is 96..100 m by 0..28 m: level 1's
        // tile (1, 0) covers it, which isn't loaded, so the coarsest does.
        let east = TileKey::new(0, 3, 1);
        assert_eq!(
            cover(&levels, east, |tile| tile == coarsest || tile == level_1),
            Some(vec![coarsest])
        );
    }

    #[test]
    fn tile_box_should_be_relative_to_the_origin() {
        let levels = rgb_levels();
        let placement = Placement {
            z: (-1.0, 4.0),
            ..placement(&levels)
        };
        let (min, max) = placement.tile_box(TileKey::new(0, 0, 0)).unwrap();
        // 0..32 m east, 28..60 m north of the corner; the origin is the middle.
        assert_eq!(min, Vec3::new(-50.0, -2.0, -1.0));
        assert_eq!(max, Vec3::new(-18.0, 30.0, 4.0));
        assert_eq!(placement.tile_box(TileKey::new(0, 9, 0)), None);
    }

    #[test]
    fn choose_evictions_should_free_the_least_recently_used_down_to_the_budget() {
        let tiles = vec![
            CachedTile {
                id: 'a',
                last_used: 5,
                bytes: 100,
            },
            CachedTile {
                id: 'b',
                last_used: 1,
                bytes: 100,
            },
            CachedTile {
                id: 'c',
                last_used: 3,
                bytes: 100,
            },
            CachedTile {
                id: 'd',
                last_used: 9,
                bytes: 100,
            },
        ];
        assert_eq!(
            choose_evictions(tiles.clone(), 400, 400, 9),
            Vec::<char>::new()
        );
        assert_eq!(choose_evictions(tiles.clone(), 400, 250, 9), ['b', 'c']);
        // Those used since frame 5 are kept, even over budget.
        assert_eq!(choose_evictions(tiles, 400, 0, 5), ['b', 'c']);
    }
}
