//! Georeferencing and tiling arithmetic: pixel <-> world mapping, overview
//! choice and which tiles a rectangle touches. Pure, no I/O.

/// An affine map from pixel coordinates to world coordinates, in GDAL's
/// order:
///
/// ```text
/// x = origin_x + col * pixel_width + row * skew_x
/// y = origin_y + col * skew_y      + row * pixel_height
/// ```
///
/// Pixel coordinates are continuous with `(0, 0)` at the top-left corner of
/// the top-left pixel, so pixel `(i, j)`'s centre is `(i + 0.5, j + 0.5)`.
/// For a north-up raster the skews are 0 and `pixel_height` is negative.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GeoTransform {
    pub origin_x: f64,
    pub pixel_width: f64,
    pub skew_x: f64,
    pub origin_y: f64,
    pub skew_y: f64,
    pub pixel_height: f64,
}

impl GeoTransform {
    /// World coordinates of continuous pixel coordinates `(col, row)`.
    pub fn pixel_to_world(&self, col: f64, row: f64) -> [f64; 2] {
        [
            self.origin_x + col * self.pixel_width + row * self.skew_x,
            self.origin_y + col * self.skew_y + row * self.pixel_height,
        ]
    }

    /// Continuous pixel coordinates `[col, row]` of a world position, or
    /// `None` if the transform is degenerate.
    pub fn world_to_pixel(&self, x: f64, y: f64) -> Option<[f64; 2]> {
        let det = self.determinant();
        if !det.is_finite() || det == 0.0 {
            return None;
        }
        let dx = x - self.origin_x;
        let dy = y - self.origin_y;
        Some([
            (self.pixel_height * dx - self.skew_x * dy) / det,
            (self.pixel_width * dy - self.skew_y * dx) / det,
        ])
    }

    fn determinant(&self) -> f64 {
        self.pixel_width * self.pixel_height - self.skew_x * self.skew_y
    }

    /// The ground size of a pixel: the square root of its area, which for a
    /// north-up raster with square pixels is just the pixel width.
    pub fn resolution(&self) -> f64 {
        self.determinant().abs().sqrt()
    }

    /// This transform for an overview of `(width, height)` pixels of a
    /// raster of `(base_width, base_height)`: the same extent with larger
    /// pixels, as GDAL treats overviews.
    pub fn for_overview(&self, base: [u32; 2], overview: [u32; 2]) -> Self {
        let sx = f64::from(base[0]) / f64::from(overview[0]);
        let sy = f64::from(base[1]) / f64::from(overview[1]);
        Self {
            pixel_width: self.pixel_width * sx,
            skew_y: self.skew_y * sx,
            skew_x: self.skew_x * sy,
            pixel_height: self.pixel_height * sy,
            ..*self
        }
    }

    /// The world-space rectangle covering `width` x `height` pixels (for a
    /// rotated raster, the rectangle around its four corners).
    pub fn bounds(&self, width: u32, height: u32) -> WorldRect {
        let (w, h) = (f64::from(width), f64::from(height));
        WorldRect::around(
            [[0.0, 0.0], [w, 0.0], [0.0, h], [w, h]].map(|[c, r]| self.pixel_to_world(c, r)),
        )
    }
}

/// An axis-aligned rectangle in world coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WorldRect {
    pub min: [f64; 2],
    pub max: [f64; 2],
}

impl WorldRect {
    pub fn new(min: [f64; 2], max: [f64; 2]) -> Self {
        Self { min, max }
    }

    /// The smallest rectangle around `points`.
    pub fn around(points: impl IntoIterator<Item = [f64; 2]>) -> Self {
        let mut rect = Self {
            min: [f64::INFINITY; 2],
            max: [f64::NEG_INFINITY; 2],
        };
        for [x, y] in points {
            rect.min = [rect.min[0].min(x), rect.min[1].min(y)];
            rect.max = [rect.max[0].max(x), rect.max[1].max(y)];
        }
        rect
    }

    pub fn width(&self) -> f64 {
        self.max[0] - self.min[0]
    }

    pub fn height(&self) -> f64 {
        self.max[1] - self.min[1]
    }

    pub fn corners(&self) -> [[f64; 2]; 4] {
        [
            self.min,
            [self.max[0], self.min[1]],
            [self.min[0], self.max[1]],
            self.max,
        ]
    }
}

/// A rectangle of whole pixels in one level.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PixelWindow {
    pub col: u32,
    pub row: u32,
    pub width: u32,
    pub height: u32,
}

impl PixelWindow {
    pub fn new(col: u32, row: u32, width: u32, height: u32) -> Self {
        Self {
            col,
            row,
            width,
            height,
        }
    }

    pub fn contains(&self, col: u32, row: u32) -> bool {
        col >= self.col
            && row >= self.row
            && col - self.col < self.width
            && row - self.row < self.height
    }

    pub fn pixel_count(&self) -> usize {
        self.width as usize * self.height as usize
    }
}

/// One resolution of a raster: the full-resolution image or an overview.
#[derive(Clone, Debug, PartialEq)]
pub struct Level {
    pub width: u32,
    pub height: u32,
    /// The size of the blocks reads are made in: the file's tiles, or for a
    /// striped file fixed-size windows (see [`super::STRIP_TILE_SIZE`]).
    pub tile_width: u32,
    pub tile_height: u32,
    /// Whether the file stores tiles (rather than strips) for this level.
    pub tiled: bool,
    /// Whether a GDAL internal mask goes with this level.
    pub has_mask: bool,
    pub transform: GeoTransform,
}

impl Level {
    pub fn tiles_across(&self) -> u32 {
        self.width.div_ceil(self.tile_width)
    }

    pub fn tiles_down(&self) -> u32 {
        self.height.div_ceil(self.tile_height)
    }

    /// Metres (CRS units) per pixel.
    pub fn resolution(&self) -> f64 {
        self.transform.resolution()
    }

    /// The pixels of tile `(tx, ty)`, cut to the level's edge, or `None` if
    /// there's no such tile.
    pub fn tile_window(&self, tx: u32, ty: u32) -> Option<PixelWindow> {
        if tx >= self.tiles_across() || ty >= self.tiles_down() {
            return None;
        }
        let col = tx * self.tile_width;
        let row = ty * self.tile_height;
        Some(PixelWindow::new(
            col,
            row,
            self.tile_width.min(self.width - col),
            self.tile_height.min(self.height - row),
        ))
    }

    /// The tile holding pixel `(col, row)`.
    pub fn tile_of(&self, col: u32, row: u32) -> (u32, u32) {
        (col / self.tile_width, row / self.tile_height)
    }

    /// The pixels touched by `rect`, cut to the level, or `None` if it
    /// misses the level entirely.
    pub fn window_for(&self, rect: &WorldRect) -> Option<PixelWindow> {
        let pixels = rect
            .corners()
            .map(|[x, y]| self.transform.world_to_pixel(x, y));
        let pixels: Option<Vec<[f64; 2]>> = pixels.into_iter().collect();
        let span = WorldRect::around(pixels?);
        let col0 = span.min[0].floor().max(0.0);
        let row0 = span.min[1].floor().max(0.0);
        let col1 = span.max[0].ceil().min(f64::from(self.width));
        let row1 = span.max[1].ceil().min(f64::from(self.height));
        if !(col0 < col1 && row0 < row1) {
            return None;
        }
        Some(PixelWindow::new(
            col0 as u32,
            row0 as u32,
            (col1 - col0) as u32,
            (row1 - row0) as u32,
        ))
    }

    /// The tiles `(tx, ty)` that `rect` touches, row by row.
    pub fn tiles_in(&self, rect: &WorldRect) -> Vec<(u32, u32)> {
        let Some(window) = self.window_for(rect) else {
            return Vec::new();
        };
        let (tx0, ty0) = self.tile_of(window.col, window.row);
        let (tx1, ty1) = self.tile_of(
            window.col + window.width - 1,
            window.row + window.height - 1,
        );
        (ty0..=ty1)
            .flat_map(|ty| (tx0..=tx1).map(move |tx| (tx, ty)))
            .collect()
    }
}

/// The level to draw at `metres_per_pixel`: the coarsest whose pixels are
/// no bigger than that, or the full resolution if even that is coarser.
/// `levels` go from finest (index 0) to coarsest, as [`super::RasterInfo`]
/// lists them.
pub fn choose_level(levels: &[Level], metres_per_pixel: f64) -> usize {
    // A little slack so asking for exactly an overview's resolution, after
    // some floating-point arithmetic, still picks it.
    const SLACK: f64 = 1.0 + 1e-9;
    levels
        .iter()
        .enumerate()
        .rev()
        .find(|(_, level)| level.resolution() <= metres_per_pixel * SLACK)
        .map_or(0, |(index, _)| index)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn north_up(origin: [f64; 2], pixel: f64) -> GeoTransform {
        GeoTransform {
            origin_x: origin[0],
            pixel_width: pixel,
            skew_x: 0.0,
            origin_y: origin[1],
            skew_y: 0.0,
            pixel_height: -pixel,
        }
    }

    fn level(width: u32, height: u32, tile: u32, transform: GeoTransform) -> Level {
        Level {
            width,
            height,
            tile_width: tile,
            tile_height: tile,
            tiled: true,
            has_mask: false,
            transform,
        }
    }

    #[test]
    fn world_to_pixel_should_invert_pixel_to_world_with_rotation() {
        let transform = GeoTransform {
            origin_x: 1000.0,
            pixel_width: 0.8,
            skew_x: 0.3,
            origin_y: 2000.0,
            skew_y: 0.2,
            pixel_height: -0.9,
        };
        for (col, row) in [(0.0, 0.0), (10.5, 3.25), (-4.0, 99.0)] {
            let [x, y] = transform.pixel_to_world(col, row);
            let [c, r] = transform.world_to_pixel(x, y).unwrap();
            assert!((c - col).abs() < 1e-9 && (r - row).abs() < 1e-9);
        }
    }

    #[test]
    fn world_to_pixel_should_refuse_a_degenerate_transform() {
        let flat = GeoTransform {
            pixel_height: 0.0,
            ..north_up([0.0, 0.0], 1.0)
        };
        assert_eq!(flat.world_to_pixel(1.0, 1.0), None);
    }

    #[test]
    fn pixel_centres_should_be_half_a_pixel_in() {
        let transform = north_up([500000.0, 5400060.0], 0.5);
        assert_eq!(transform.pixel_to_world(0.5, 0.5), [500000.25, 5400059.75]);
        assert_eq!(
            transform.bounds(200, 120),
            WorldRect::new([500000.0, 5400000.0], [500100.0, 5400060.0])
        );
    }

    #[test]
    fn overview_transform_should_keep_the_extent_with_bigger_pixels() {
        let base = north_up([500000.0, 5400060.0], 0.5);
        let overview = base.for_overview([200, 120], [50, 30]);
        assert_eq!(overview.resolution(), 2.0);
        assert_eq!(overview.bounds(50, 30), base.bounds(200, 120));
    }

    #[test]
    fn choose_level_should_pick_the_coarsest_level_still_fine_enough() {
        let base = north_up([0.0, 60.0], 0.5);
        let levels = [
            level(200, 120, 64, base),
            level(100, 60, 64, base.for_overview([200, 120], [100, 60])),
            level(50, 30, 64, base.for_overview([200, 120], [50, 30])),
        ];
        assert_eq!(choose_level(&levels, 0.1), 0);
        assert_eq!(choose_level(&levels, 0.5), 0);
        assert_eq!(choose_level(&levels, 0.99), 0);
        assert_eq!(choose_level(&levels, 1.0), 1);
        assert_eq!(choose_level(&levels, 1.0 - 1e-12), 1);
        assert_eq!(choose_level(&levels, 3.9), 2);
        assert_eq!(choose_level(&levels, 100.0), 2);
        assert_eq!(choose_level(&[], 1.0), 0);
    }

    #[test]
    fn tile_window_should_cut_edge_tiles_to_the_level() {
        let level = level(200, 120, 64, north_up([0.0, 60.0], 0.5));
        assert_eq!((level.tiles_across(), level.tiles_down()), (4, 2));
        assert_eq!(
            level.tile_window(0, 0),
            Some(PixelWindow::new(0, 0, 64, 64))
        );
        assert_eq!(
            level.tile_window(3, 1),
            Some(PixelWindow::new(192, 64, 8, 56))
        );
        assert_eq!(level.tile_window(4, 0), None);
    }

    #[test]
    fn tiles_in_should_list_the_tiles_a_rectangle_touches() {
        // 200 x 120 pixels of 0.5 m from (0, 0) to (100, 60); 32 m tiles.
        let level = level(200, 120, 64, north_up([0.0, 60.0], 0.5));
        let all: Vec<_> = (0..2)
            .flat_map(|ty| (0..4).map(move |tx| (tx, ty)))
            .collect();
        assert_eq!(
            level.tiles_in(&WorldRect::new([-10.0, -10.0], [200.0, 200.0])),
            all
        );
        // Just inside the first tile's north-west corner.
        assert_eq!(
            level.tiles_in(&WorldRect::new([1.0, 50.0], [2.0, 59.0])),
            [(0, 0)]
        );
        // Crossing the 32 m tile edge in x, in the southern row of tiles
        // (rows 64.. are y < 28).
        assert_eq!(
            level.tiles_in(&WorldRect::new([30.0, 5.0], [34.0, 10.0])),
            [(0, 1), (1, 1)]
        );
        // Touching the raster only along its east edge: nothing.
        assert!(
            level
                .tiles_in(&WorldRect::new([100.0, 0.0], [120.0, 60.0]))
                .is_empty()
        );
        assert!(
            level
                .tiles_in(&WorldRect::new([-50.0, -50.0], [-1.0, -1.0]))
                .is_empty()
        );
    }

    #[test]
    fn window_for_should_cover_partial_pixels() {
        let level = level(100, 60, 32, north_up([0.0, 60.0], 1.0));
        assert_eq!(
            level.window_for(&WorldRect::new([2.5, 57.5], [4.2, 59.9])),
            Some(PixelWindow::new(2, 0, 3, 3))
        );
    }
}
