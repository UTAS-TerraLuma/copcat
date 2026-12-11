//! The raster reader on the GeoTIFF fixtures in `tests/data/raster/` (see
//! `tests/data/README.md`), from files and over HTTP.

mod common;

use std::path::PathBuf;
use std::sync::Arc;

use common::server::{FileServer, Logged, RangeRequest, parse_range};
use copcat::raster::{
    CrsKind, OpenOptions, PixelWindow, Raster, RasterError, SampleType, WorldRect,
};

const X0: f64 = 500000.0;
const Y0: f64 = 5400000.0;
const EPSG: u32 = 32755;
/// The building's footprint, nodata in the DSMs, from the south-west corner.
const HOLE: [f64; 4] = [12.0, 38.0, 30.0, 50.0];
/// The corner the RGB mask and alpha hide.
const HIDDEN: [f64; 4] = [90.0, 50.0, 100.0, 60.0];

fn raster_dir() -> PathBuf {
    common::data_dir().join("raster")
}

fn path(name: &str) -> String {
    raster_dir().join(name).to_str().unwrap().to_owned()
}

fn open(name: &str) -> Raster {
    Raster::open(&path(name)).unwrap_or_else(|e| panic!("open {name}: {e}"))
}

/// generate_fixture.py's ground plane, metres from the south-west corner.
fn ground_z(x: f64, y: f64) -> f64 {
    100.0 + 4.0 * x / 100.0 + y / 60.0
}

/// What bilinear sampling of the DSM gives away from the hole: the plane,
/// held at the edge pixels' values within half a pixel of the raster's edge.
fn sampled_ground_z(x: f64, y: f64) -> f64 {
    ground_z(x.clamp(0.5, 99.5), y.clamp(0.5, 59.5))
}

fn inside(x: f64, y: f64, [x0, y0, x1, y1]: [f64; 4]) -> bool {
    x >= x0 && x < x1 && y >= y0 && y < y1
}

/// The fixture colour at metres `(x, y)` from the south-west corner.
fn colour(x: f64, y: f64) -> [u8; 4] {
    if inside(x, y, HIDDEN) {
        return [0, 0, 0, 0];
    }
    let i = (x / 2.0).floor() as u8;
    let j = (y / 2.0).floor() as u8;
    [5 * i, 8 * j, 128, 255]
}

/// Every tile of every level, as `(level, tx, ty)`.
fn all_tiles(raster: &Raster) -> Vec<(usize, u32, u32)> {
    let mut tiles = Vec::new();
    for (index, level) in raster.info().levels.iter().enumerate() {
        for ty in 0..level.tiles_down() {
            for tx in 0..level.tiles_across() {
                tiles.push((index, tx, ty));
            }
        }
    }
    tiles
}

/// Metres from the south-west corner of pixel `(col, row)`'s centre in
/// `level`.
fn centre(raster: &Raster, level: usize, col: u32, row: u32) -> (f64, f64) {
    let [x, y] = raster.info().levels[level]
        .transform
        .pixel_to_world(f64::from(col) + 0.5, f64::from(row) + 0.5);
    (x - X0, y - Y0)
}

fn window_pixels(window: PixelWindow) -> impl Iterator<Item = (u32, u32)> {
    (window.row..window.row + window.height)
        .flat_map(move |row| (window.col..window.col + window.width).map(move |col| (col, row)))
}

#[test]
fn dsm_cog_should_report_its_layout_and_georeferencing() {
    let raster = open("dsm-cog.tif");
    let info = raster.info();
    assert_eq!((info.width, info.height, info.bands), (100, 60, 1));
    assert_eq!(info.sample_type, SampleType::F32);
    assert_eq!(info.tile_size, Some([32, 32]));
    let levels: Vec<_> = info
        .levels
        .iter()
        .map(|l| (l.width, l.height, l.tile_width, l.resolution()))
        .collect();
    // GDAL wrote the overviews in its default 128 x 128 tiles.
    assert_eq!(
        levels,
        [(100, 60, 32, 1.0), (50, 30, 128, 2.0), (25, 15, 128, 4.0)]
    );
    assert!(info.levels.iter().all(|l| l.tiled && !l.has_mask));
    assert_eq!(info.nodata, Some(-9999.0));
    assert_eq!(info.epsg, Some(EPSG));
    assert_eq!(info.crs, Some(CrsKind::Projected));
    assert!(!info.pixel_is_point);
    assert_eq!(
        info.bounds,
        WorldRect::new([X0, Y0], [X0 + 100.0, Y0 + 60.0])
    );
    assert_eq!(info.transform.pixel_to_world(0.0, 0.0), [X0, Y0 + 60.0]);
}

#[test]
fn dsm_strips_tagged_pixel_is_point_should_georeference_like_the_cog() {
    let strips = open("dsm-strips.tif");
    let cog = open("dsm-cog.tif");
    let info = strips.info();
    assert!(info.pixel_is_point);
    assert_eq!(info.tile_size, None);
    assert_eq!(info.levels.len(), 1);
    assert!(!info.levels[0].tiled);
    assert_eq!(info.transform, cog.info().transform);
    assert_eq!(info.bounds, cog.info().bounds);
    assert_eq!(info.epsg, Some(EPSG));
}

/// Checks every full-resolution DSM pixel: the plane at its centre, or NaN
/// in the hole.
fn assert_dsm_pixels(raster: &Raster, pixels: &copcat::raster::Pixels<f32>) {
    for (col, row) in window_pixels(pixels.window) {
        let (x, y) = centre(raster, 0, col, row);
        let value = pixels.get(col, row).unwrap();
        if inside(x, y, HOLE) {
            assert!(value.is_nan(), "({col}, {row}) in the hole is {value}");
        } else {
            let expected = ground_z(x, y);
            assert!(
                (f64::from(value) - expected).abs() < 1e-4,
                "({col}, {row}): {value}, expected {expected}"
            );
        }
    }
}

#[test]
fn dsm_tiles_should_hold_the_ground_plane_with_nodata_as_nan() {
    let raster = open("dsm-cog.tif");
    let level = &raster.info().levels[0];
    for ty in 0..level.tiles_down() {
        for tx in 0..level.tiles_across() {
            let tile = raster.read_tile_f32(0, tx, ty, 0).unwrap();
            assert_eq!(Some(tile.window), level.tile_window(tx, ty));
            assert_dsm_pixels(&raster, &tile);
        }
    }
}

#[test]
fn dsm_strips_should_read_the_same_pixels() {
    let raster = open("dsm-strips.tif");
    let whole = raster
        .read_window_f32(0, PixelWindow::new(0, 0, 100, 60), 0)
        .unwrap();
    assert_dsm_pixels(&raster, &whole);
    let cog = open("dsm-cog.tif");
    let window = PixelWindow::new(7, 13, 50, 20);
    let a = raster.read_window_f32(0, window, 0).unwrap();
    let b = cog.read_window_f32(0, window, 0).unwrap();
    assert_eq!(a.window, b.window);
    assert!(
        a.data
            .iter()
            .zip(&b.data)
            .all(|(a, b)| a == b || (a.is_nan() && b.is_nan()))
    );
}

#[test]
fn dsm_overviews_should_average_the_plane() {
    let raster = open("dsm-cog.tif");
    for level in 1..raster.info().levels.len() {
        let info = &raster.info().levels[level];
        let window = PixelWindow::new(0, 0, info.width, info.height);
        let pixels = raster.read_window_f32(level, window, 0).unwrap();
        let pixel = info.resolution();
        let mut checked = 0;
        for (col, row) in window_pixels(window) {
            let (x, y) = centre(&raster, level, col, row);
            // Away from the hole the average of a plane is the plane.
            let clear = [x - pixel, y - pixel, x + pixel, y + pixel];
            let touches_hole = clear[0] < HOLE[2]
                && clear[2] > HOLE[0]
                && clear[1] < HOLE[3]
                && clear[3] > HOLE[1];
            let value = pixels.get(col, row).unwrap();
            if !touches_hole {
                assert!(
                    (f64::from(value) - ground_z(x, y)).abs() < 1e-4,
                    "level {level} ({col}, {row}): {value}"
                );
                checked += 1;
            }
        }
        assert!(checked > info.width as usize * info.height as usize / 2);
    }
}

#[test]
fn sample_height_should_interpolate_and_skip_nodata() {
    for name in ["dsm-cog.tif", "dsm-strips.tif"] {
        let raster = open(name);
        let at = |x: f64, y: f64| raster.sample_height(X0 + x, Y0 + y).unwrap();
        for (x, y) in [
            (0.0, 0.0),
            (0.2, 59.9),
            (37.3, 21.8),
            (99.99, 0.01),
            (50.5, 30.5),
        ] {
            let height = at(x, y).unwrap_or_else(|| panic!("{name}: none at ({x}, {y})"));
            assert!(
                (f64::from(height) - sampled_ground_z(x, y)).abs() < 1e-3,
                "{name} ({x}, {y}): {height}"
            );
        }
        // Inside the hole, and off the raster.
        assert_eq!(at(21.0, 44.0), None, "{name}");
        assert_eq!(at(-0.5, 10.0), None, "{name}");
        assert_eq!(at(50.0, 60.5), None, "{name}");
        // Half a pixel from the hole, interpolated from the side with data.
        let edge = at(11.6, 44.0).unwrap();
        assert!(
            (f64::from(edge) - ground_z(11.5, 44.0)).abs() < 1e-3,
            "{edge}"
        );
    }
}

#[test]
fn sample_profile_should_follow_the_line_and_leave_gaps_over_nodata() {
    let raster = open("dsm-cog.tif");
    // West to east across the hole, then north.
    let line = [
        [X0, Y0 + 44.0],
        [X0 + 100.0, Y0 + 44.0],
        [X0 + 100.0, Y0 + 50.0],
    ];
    let samples = raster.sample_profile(&line, 2.0).unwrap();
    assert_eq!(samples.len(), 51 + 3);
    assert_eq!(samples.last().unwrap().distance, 106.0);
    for sample in &samples {
        let (x, y) = (sample.position[0] - X0, sample.position[1] - Y0);
        if y == 44.0 && (x - (sample.distance)).abs() > 1e-9 {
            panic!("sample {sample:?} isn't at its distance along the line");
        }
        let in_hole_rows = y > HOLE[1] && y < HOLE[3];
        // Within half a pixel of the hole's edge the height comes from the
        // pixels beside it; sample_height_should_interpolate_and_skip_nodata
        // checks that.
        if in_hole_rows
            && [HOLE[0], HOLE[2]]
                .iter()
                .any(|edge| (x - edge).abs() <= 0.5)
        {
            continue;
        }
        if in_hole_rows && x > HOLE[0] && x < HOLE[2] {
            assert_eq!(sample.height, None, "{sample:?}");
        } else {
            let height = sample.height.unwrap_or_else(|| panic!("{sample:?}"));
            assert!(
                (f64::from(height) - sampled_ground_z(x, y)).abs() < 1e-3,
                "{sample:?}"
            );
        }
    }
    assert!(matches!(
        raster.sample_profile(&line, 1e-5),
        Err(RasterError::TooManySamples(_))
    ));
}

#[test]
fn sample_profile_at_an_overview_should_read_the_same_plane() {
    let raster = open("dsm-cog.tif");
    // South of the hole, away from the edges by more than half of the
    // coarsest level's 4 m pixel.
    let line = [[X0 + 2.0, Y0 + 20.0], [X0 + 98.0, Y0 + 20.0]];
    for level in 1..raster.info().levels.len() {
        let samples = raster.sample_profile_at(level, &line, 4.0).unwrap();
        assert_eq!(samples.len(), 25, "level {level}");
        for sample in &samples {
            let (x, y) = (sample.position[0] - X0, sample.position[1] - Y0);
            let height = sample.height.unwrap_or_else(|| panic!("{sample:?}"));
            assert!(
                (f64::from(height) - ground_z(x, y)).abs() < 1e-3,
                "level {level}: {sample:?}"
            );
        }
    }
    assert!(matches!(
        raster.sample_profile_at(9, &line, 4.0),
        Err(RasterError::NoLevel { level: 9, .. })
    ));
}

/// Checks a tile of an RGB fixture against the colours, allowing `tolerance`
/// in each channel, except within `margin` level pixels of the hidden
/// corner, where only the alpha is checked. Returns the largest error seen.
fn check_rgb_tile(
    raster: &Raster,
    level: usize,
    tx: u32,
    ty: u32,
    tolerance: u8,
    margin: f64,
) -> u8 {
    let tile = raster.read_tile_rgba(level, tx, ty).unwrap();
    let pixel = raster.info().levels[level].resolution();
    let near_hidden = [
        HIDDEN[0] - margin * pixel,
        HIDDEN[1] - margin * pixel,
        HIDDEN[2],
        HIDDEN[3],
    ];
    let mut worst = 0;
    for (col, row) in window_pixels(tile.window) {
        let (x, y) = centre(raster, level, col, row);
        let got = tile.get(col, row).unwrap();
        let want = colour(x, y);
        assert_eq!(got[3], want[3], "alpha of level {level} ({col}, {row})");
        if want[3] == 0 || inside(x, y, near_hidden) {
            continue;
        }
        for channel in 0..3 {
            let error = got[channel].abs_diff(want[channel]);
            worst = worst.max(error);
            assert!(
                error <= tolerance,
                "level {level} ({col}, {row}) at ({x}, {y}): {got:?}, expected {want:?}"
            );
        }
    }
    worst
}

#[test]
fn rgb_cog_should_report_its_overviews_and_masks() {
    let raster = open("rgb-cog.tif");
    let info = raster.info();
    assert_eq!((info.width, info.height, info.bands), (200, 120, 3));
    assert_eq!(info.sample_type, SampleType::U8);
    assert_eq!(info.tile_size, Some([64, 64]));
    let sizes: Vec<_> = info.levels.iter().map(|l| (l.width, l.height)).collect();
    assert_eq!(sizes, [(200, 120), (100, 60), (50, 30)]);
    assert!(info.levels.iter().all(|l| l.has_mask));
    assert_eq!(info.nodata, None);
    assert_eq!(info.epsg, Some(EPSG));
    assert_eq!(
        info.bounds,
        WorldRect::new([X0, Y0], [X0 + 100.0, Y0 + 60.0])
    );
}

#[test]
fn rgb_cog_tiles_should_be_exact_with_the_mask_as_alpha() {
    let raster = open("rgb-cog.tif");
    for (level, tx, ty) in all_tiles(&raster) {
        check_rgb_tile(&raster, level, tx, ty, 0, 0.0);
    }
}

#[test]
fn rgb_jpeg_cog_tiles_should_be_close_with_an_exact_mask() {
    let raster = open("rgb-jpeg-cog.tif");
    let mut worst = 0;
    for (level, tx, ty) in all_tiles(&raster) {
        // JPEG blurs the hidden corner's black through the 16 x 16 pixel
        // blocks (MCUs, with 4:2:0 chroma) that hold its edge.
        worst = worst.max(check_rgb_tile(&raster, level, tx, ty, 6, 16.0));
    }
    assert!(
        worst > 0,
        "JPEG should be lossy; is it decoding the right file?"
    );
}

#[test]
fn rgba_strips_should_use_the_alpha_band() {
    let raster = open("rgba-strips.tif");
    let info = raster.info();
    assert_eq!((info.width, info.height, info.bands), (50, 30, 4));
    assert_eq!(info.tile_size, None);
    assert!(!info.levels[0].has_mask);
    check_rgb_tile(&raster, 0, 0, 0, 0, 0.0);
}

#[test]
fn reads_should_refuse_what_isnt_there() {
    let raster = open("dsm-cog.tif");
    assert!(matches!(
        raster.read_tile_f32(0, 4, 0, 0),
        Err(RasterError::NoTile { .. })
    ));
    assert!(matches!(
        raster.read_tile_f32(3, 0, 0, 0),
        Err(RasterError::NoLevel { .. })
    ));
    assert!(matches!(
        raster.read_window_f32(0, PixelWindow::new(90, 0, 11, 1), 0),
        Err(RasterError::BadWindow { .. })
    ));
    assert!(matches!(
        raster.read_tile_f32(0, 0, 0, 1),
        Err(RasterError::NoBand { .. })
    ));
    assert!(matches!(
        raster.read_tile_rgba(0, 0, 0),
        Err(RasterError::NotRgba(_))
    ));
    assert!(matches!(
        Raster::open(&common::fixture().to_string_lossy()),
        Err(RasterError::Tiff(_))
    ));
}

fn gets(server: &FileServer) -> Vec<Logged> {
    server
        .requests()
        .into_iter()
        .filter(|r| r.method == "GET")
        .collect()
}

/// Small blocks, so the fixtures (a few KB) take more than one.
fn small_blocks() -> OpenOptions {
    OpenOptions {
        block_size: 512,
        first_read: 2048,
        cache_bytes: 1 << 20,
    }
}

#[test]
fn http_should_read_the_same_as_a_file_in_a_few_cached_requests() {
    let server = FileServer::serve(raster_dir());
    for name in ["rgb-jpeg-cog.tif", "dsm-cog.tif", "dsm-strips.tif"] {
        let before = gets(&server).len();
        let remote = Raster::open_with(&server.url(name), &small_blocks()).unwrap();
        let opening = gets(&server).len() - before;
        let local = open(name);
        assert_eq!(remote.info().levels, local.info().levels, "{name}");
        assert_eq!(remote.info().transform, local.info().transform);
        assert_eq!(remote.info().epsg, local.info().epsg);
        // The COGs' header and IFDs are in their first few blocks.
        if name.contains("cog") {
            assert!(opening <= 3, "{name}: {opening} requests to open");
        }

        let tiles = all_tiles(&local);
        let read = |raster: &Raster, (level, tx, ty): (usize, u32, u32)| {
            if local.info().bands == 1 {
                let p = raster.read_tile_f32(level, tx, ty, 0).unwrap();
                p.data.iter().map(|v| v.to_bits()).collect::<Vec<_>>()
            } else {
                let p = raster.read_tile_rgba(level, tx, ty).unwrap();
                p.data.iter().map(|v| u32::from_ne_bytes(*v)).collect()
            }
        };
        for &tile in &tiles {
            assert_eq!(read(&remote, tile), read(&local, tile), "{name} {tile:?}");
        }
        let after_first = gets(&server).len();
        // Every block is cached now: reading it all again asks for nothing.
        for &tile in &tiles {
            read(&remote, tile);
        }
        assert_eq!(gets(&server).len(), after_first, "{name}");
        assert!(gets(&server)[before..].iter().all(|r| r.status == 206));
    }
}

#[test]
fn http_with_default_options_should_open_and_read_a_small_cog_in_one_request() {
    let server = FileServer::serve(raster_dir());
    let raster = Raster::open(&server.url("rgb-jpeg-cog.tif")).unwrap();
    for (level, tx, ty) in all_tiles(&raster) {
        raster.read_tile_rgba(level, tx, ty).unwrap();
    }
    // The first read (64 KiB) holds the whole 10 KB file.
    let requests = server.requests();
    assert_eq!(requests.len(), 1, "{requests:?}");
    assert_eq!(requests[0].range.as_deref(), Some("bytes=0-65535"));
}

#[test]
fn http_should_fail_to_open_a_missing_file() {
    let server = FileServer::serve(raster_dir());
    assert!(matches!(
        Raster::open(&server.url("missing.tif")),
        Err(RasterError::Request(_))
    ));
}

#[test]
fn http_profile_should_fetch_only_the_tiles_the_line_crosses() {
    let server = FileServer::serve(raster_dir());
    let name = "dsm-cog.tif";
    let raster = Raster::open_with(&server.url(name), &small_blocks()).unwrap();
    let opened = gets(&server).len();
    // Along y = 44 m, row 16: only the top row of 32 x 32 tiles.
    let line = [[X0 + 1.0, Y0 + 44.0], [X0 + 99.0, Y0 + 44.0]];
    let samples = raster.sample_profile(&line, 1.0).unwrap();
    assert_eq!(samples.len(), 99);
    let requested: Vec<(u64, u64)> = gets(&server)[opened..]
        .iter()
        .map(
            |r| match parse_range(r.range.as_deref().unwrap(), u64::MAX) {
                RangeRequest::Bytes(first, last) => (first, last),
                other => panic!("{other:?}"),
            },
        )
        .collect();
    assert!(!requested.is_empty());

    // Where the full-resolution tiles are, from the file itself.
    let tiff = tiff_reader::TiffFile::open(raster_dir().join(name)).unwrap();
    let ifd = tiff.ifd(0).unwrap();
    let offsets = ifd.tile_offsets().unwrap();
    let counts = ifd.tile_byte_counts().unwrap();
    let across = raster.info().levels[0].tiles_across() as usize;
    let fetched = |tile: usize| {
        let (start, end) = (offsets[tile], offsets[tile] + counts[tile] - 1);
        requested.iter().any(|&(a, b)| a <= end && start <= b)
    };
    for tile in 0..across {
        assert!(fetched(tile), "top row tile {tile} should be read");
    }
    for tile in across..offsets.len() {
        // Blocks are 512 bytes, so a bottom-row tile sharing a block with a
        // top-row one can come along; one that doesn't mustn't.
        let shares_block = (0..across).any(|top| {
            let blocks = |t: usize| (offsets[t] / 512)..=((offsets[t] + counts[t] - 1) / 512);
            let (a, b) = (blocks(tile), blocks(top));
            a.start() <= b.end() && b.start() <= a.end()
        });
        if !shares_block {
            assert!(!fetched(tile), "bottom row tile {tile} shouldn't be read");
        }
    }
}

#[test]
fn rasters_should_be_read_from_several_threads_at_once() {
    let server = FileServer::serve(raster_dir());
    let name = "rgb-cog.tif";
    let remote = Arc::new(Raster::open_with(&server.url(name), &small_blocks()).unwrap());
    let local = open(name);
    let tiles = all_tiles(&local);
    std::thread::scope(|scope| {
        let workers: Vec<_> = (0..4)
            .map(|worker| {
                let remote = remote.clone();
                let tiles = &tiles;
                scope.spawn(move || {
                    tiles
                        .iter()
                        .skip(worker)
                        .step_by(4)
                        .map(|&(l, x, y)| ((l, x, y), remote.read_tile_rgba(l, x, y).unwrap()))
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        for worker in workers {
            for ((level, tx, ty), pixels) in worker.join().unwrap() {
                assert_eq!(pixels, local.read_tile_rgba(level, tx, ty).unwrap());
            }
        }
    });
}

#[test]
fn choose_level_and_tiles_in_should_work_on_a_real_raster() {
    let raster = open("rgb-cog.tif");
    let levels = &raster.info().levels;
    assert_eq!(copcat::raster::choose_level(levels, 0.25), 0);
    assert_eq!(copcat::raster::choose_level(levels, 1.5), 1);
    assert_eq!(copcat::raster::choose_level(levels, 10.0), 2);
    // The north-west 10 x 10 m at full resolution: one tile.
    let corner = WorldRect::new([X0, Y0 + 50.0], [X0 + 10.0, Y0 + 60.0]);
    assert_eq!(levels[0].tiles_in(&corner), [(0, 0)]);
    assert_eq!(levels[2].tiles_in(&raster.info().bounds), [(0, 0)]);
}
