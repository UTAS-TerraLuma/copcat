//! Headless renders of the fixture through `copcat::render` (what `copcat
//! render` runs), checked two ways: robust facts about where the cloud is
//! drawn, and a tolerant comparison with a committed golden image.
//!
//! Needs a GPU adapter, real or software. Without one the tests print
//! SKIPPED and pass, unless `COPCAT_REQUIRE_GPU` is set (as in CI).
//!
//! Goldens live in `tests/golden/`. To accept new renders after a deliberate
//! change, run `COPCAT_UPDATE_GOLDENS=1 cargo test --test golden_render`,
//! look at every changed PNG, and give the reason in the commit message.
//! On a mismatch the render and a diff image are written to
//! `target/tmp/golden-failures/`.

mod common;

use std::path::{Path, PathBuf};

use clap::Parser;
use common::Rgb;

const WIDTH: u32 = 320;
const HEIGHT: u32 = 200;

// Calibration (Windows, 2026-11): the goldens were made on an NVIDIA RTX
// 5080 (DX12). Intel integrated graphics and WARP (software) differ from them
// by at most 1 level in any block, with no differing blocks. A 2° yaw change
// or point size 2 -> 2.5 fails (5% and 3% of drawn blocks). Lavapipe on Linux
// hasn't been measured yet.

/// Downsampling before comparing, so a point that lands a pixel over on
/// another GPU's rasterizer doesn't count as a difference.
const BLOCK: u32 = 4;
/// A block differs when any channel of its average is off by more than this.
const BLOCK_TOLERANCE: u8 = 24;
/// The share of blocks allowed to differ, out of those where either image
/// draws something (so empty background doesn't dilute it).
const MAX_DIFFERING_BLOCKS: f64 = 0.02;

#[derive(Parser)]
struct Cli {
    #[command(flatten)]
    render: copcat::RenderArgs,
}

/// Renders the fixture with `copcat render`'s `flags`, or `None` (after
/// printing SKIPPED) when there's no GPU and none is required.
fn render(name: &str, flags: &[&str]) -> Option<Rgb> {
    render_source(name, &common::fixture(), flags)
}

/// Renders the fixture with fixture B (`compare`) drawn with it, as
/// `--compare` does.
fn render_compared(name: &str, compare: &Path, flags: &[&str]) -> Option<Rgb> {
    let mut argv = vec!["--compare", compare.to_str().unwrap()];
    argv.extend_from_slice(flags);
    render(name, &argv)
}

/// Renders `source` with `copcat render`'s `flags`, like [`render`].
fn render_source(name: &str, source: &Path, flags: &[&str]) -> Option<Rgb> {
    let dir = common::scratch_dir(&format!("golden_render-{name}"));
    let output = dir.join(format!("{name}.png"));
    let size = [WIDTH.to_string(), HEIGHT.to_string()];
    let mut argv = vec![
        "render",
        source.to_str().unwrap(),
        "-o",
        output.to_str().unwrap(),
        "--width",
        &size[0],
        "--height",
        &size[1],
    ];
    argv.extend_from_slice(flags);
    let args = Cli::try_parse_from(argv).unwrap().render;
    if let Err(error) = copcat::render(&args) {
        common::skip_or_fail_without_gpu(&error);
        return None;
    }
    Some(common::read_png(&output))
}

/// The renderer's clear colour, read from a corner nothing is drawn in.
fn background(image: &Rgb) -> [u8; 3] {
    image.at(0, 0)
}

fn is_drawn(pixel: [u8; 3], background: [u8; 3]) -> bool {
    pixel
        .iter()
        .zip(background)
        .any(|(&a, b)| a.abs_diff(b) > 12)
}

/// How many pixels differ from the background, and the box around them as
/// (min x, min y, max x, max y).
fn drawn(image: &Rgb) -> (usize, [u32; 4]) {
    let background = background(image);
    let mut count = 0;
    let mut bbox = [u32::MAX, u32::MAX, 0, 0];
    for y in 0..image.height {
        for x in 0..image.width {
            if is_drawn(image.at(x, y), background) {
                count += 1;
                bbox = [
                    bbox[0].min(x),
                    bbox[1].min(y),
                    bbox[2].max(x),
                    bbox[3].max(y),
                ];
            }
        }
    }
    (count, bbox)
}

fn golden_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("golden")
        .join(format!("{name}.png"))
}

fn downsample(image: &Rgb) -> Vec<[u8; 3]> {
    let (bw, bh) = (image.width / BLOCK, image.height / BLOCK);
    let mut blocks = Vec::with_capacity((bw * bh) as usize);
    for by in 0..bh {
        for bx in 0..bw {
            let mut sum = [0u32; 3];
            for y in by * BLOCK..(by + 1) * BLOCK {
                for x in bx * BLOCK..(bx + 1) * BLOCK {
                    for (s, c) in sum.iter_mut().zip(image.at(x, y)) {
                        *s += u32::from(c);
                    }
                }
            }
            blocks.push(sum.map(|s| (s / (BLOCK * BLOCK)) as u8));
        }
    }
    blocks
}

/// Compares `actual` with the golden image `name`, writing it there instead
/// when `COPCAT_UPDATE_GOLDENS` is set.
fn assert_matches_golden(name: &str, actual: &Rgb) {
    let path = golden_path(name);
    if std::env::var_os("COPCAT_UPDATE_GOLDENS").is_some() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        common::write_png(&path, actual);
        eprintln!("updated golden {}", path.display());
        return;
    }
    assert!(
        path.exists(),
        "no golden image at {}; create it with COPCAT_UPDATE_GOLDENS=1",
        path.display()
    );
    let golden = common::read_png(&path);
    assert_eq!(
        (golden.width, golden.height),
        (actual.width, actual.height),
        "golden {name} is a different size"
    );

    // The clear colour is the same on every GPU, so it must match closely:
    // a block tolerance would let a changed background through.
    let clear = background(&golden);
    let actual_clear = background(actual);
    assert!(
        (0..3).all(|c| clear[c].abs_diff(actual_clear[c]) <= 2),
        "{name}: background is {actual_clear:?}, golden has {clear:?}"
    );

    let (want, got) = (downsample(&golden), downsample(actual));
    let drawn_blocks = want
        .iter()
        .zip(&got)
        .filter(|(a, b)| is_drawn(**a, clear) || is_drawn(**b, clear))
        .count()
        .max(1);
    let differing = want
        .iter()
        .zip(&got)
        .filter(|(a, b)| (0..3).any(|c| a[c].abs_diff(b[c]) > BLOCK_TOLERANCE))
        .count();
    let share = differing as f64 / drawn_blocks as f64;
    let worst = want
        .iter()
        .zip(&got)
        .map(|(a, b)| (0..3).map(|c| a[c].abs_diff(b[c])).max().unwrap())
        .max()
        .unwrap_or(0);
    eprintln!(
        "{name}: {:.2}% of drawn blocks differ, worst block by {worst}, pixel-identical: {}",
        share * 100.0,
        golden.pixels == actual.pixels
    );
    if share > MAX_DIFFERING_BLOCKS {
        let failures = Path::new(env!("CARGO_TARGET_TMPDIR")).join("golden-failures");
        std::fs::create_dir_all(&failures).unwrap();
        common::write_png(&failures.join(format!("{name}.actual.png")), actual);
        common::write_png(&failures.join(format!("{name}.golden.png")), &golden);
        let diff = Rgb {
            width: actual.width,
            height: actual.height,
            pixels: golden
                .pixels
                .iter()
                .zip(&actual.pixels)
                .map(|(a, b)| {
                    let d = (0..3).map(|c| a[c].abs_diff(b[c])).max().unwrap();
                    [d.saturating_mul(4), 0, 0]
                })
                .collect(),
        };
        common::write_png(&failures.join(format!("{name}.diff.png")), &diff);
        panic!(
            "{name}: {:.1}% of {BLOCK}x{BLOCK} blocks differ from the golden by more than \
             {BLOCK_TOLERANCE} (allowed {:.1}%). Images are in {}",
            share * 100.0,
            MAX_DIFFERING_BLOCKS * 100.0,
            failures.display()
        );
    }
}

/// The default view: from the south, perspective, RGB with eye-dome lighting.
#[test]
fn default_view_should_match_golden() {
    let Some(image) = render("default_rgb", &[]) else {
        return;
    };
    let (count, [x0, y0, x1, y1]) = drawn(&image);
    // The cloud is framed in the middle, with a margin all round.
    assert!((3_000..30_000).contains(&count), "{count} pixels drawn");
    assert!(x0 > 10 && y0 > 10 && x1 < WIDTH - 10 && y1 < HEIGHT - 10);
    let centre_x = (x0 + x1) / 2;
    assert!(
        centre_x.abs_diff(WIDTH / 2) < 20,
        "centred at x = {centre_x}"
    );
    assert_matches_golden("default_rgb", &image);
}

/// Straight down in orthographic, coloured by class: the drawn box has the
/// cloud's 100 x 60 m shape, north is up, and the building (north-west) and
/// trees (south-east) are where the generator put them.
#[test]
fn top_view_should_show_the_site_the_right_way_up() {
    let Some(image) = render(
        "top_classification",
        &[
            "--view",
            "top",
            "--color",
            "classification",
            "--no-edl",
            "--point-size",
            "3",
        ],
    ) else {
        return;
    };
    let (count, [x0, y0, x1, y1]) = drawn(&image);
    assert!((15_000..64_000).contains(&count), "{count} pixels drawn");
    let (w, h) = (f64::from(x1 - x0), f64::from(y1 - y0));
    let aspect = w / h;
    assert!((aspect - 100.0 / 60.0).abs() < 0.08, "drawn box {w} x {h}");

    // Average colour around a point given in metres from the south-west corner.
    let sample = |east: f64, north: f64| -> [u32; 3] {
        let x = f64::from(x0) + east / 100.0 * w;
        let y = f64::from(y1) - north / 60.0 * h;
        let mut sum = [0; 3];
        for dy in -2..=2 {
            for dx in -2..=2 {
                let pixel = image.at((x as i32 + dx) as u32, (y as i32 + dy) as u32);
                for c in 0..3 {
                    sum[c] += u32::from(pixel[c]);
                }
            }
        }
        sum.map(|s| s / 25)
    };
    // Building roof: classification red.
    let [r, g, b] = sample(21.0, 44.0);
    assert!(r > g + 40 && r > b + 40, "building at ({r}, {g}, {b})");
    // The tallest tree: classification dark green.
    let [r, g, b] = sample(80.0, 15.0);
    assert!(g > r + 20 && g > b + 10, "tree at ({r}, {g}, {b})");
    // Open ground in the south-west: classification brown.
    let [r, g, b] = sample(20.0, 10.0);
    assert!(r > g && g > b, "ground at ({r}, {g}, {b})");

    assert_matches_golden("top_classification", &image);
}

/// The same top view with the ground (class 2) hidden: the building and
/// trees stay where they were, in their colours, and nothing ground-brown is
/// drawn, so open ground shows the background.
#[test]
fn hiding_a_class_should_leave_out_its_points() {
    let flags = [
        "--view",
        "top",
        "--color",
        "classification",
        "--no-edl",
        "--point-size",
        "3",
    ];
    let Some(all) = render("top_classification_all", &flags) else {
        return;
    };
    let hidden = [&flags[..], &["--hide-class", "2"]].concat();
    let Some(image) = render("top_classification_no_ground", &hidden) else {
        return;
    };
    let background = background(&image);
    let (all_count, [x0, y0, x1, y1]) = drawn(&all);
    let (count, _) = drawn(&image);
    // The ground is most of the site.
    assert!(count * 3 < all_count, "{count} of {all_count} pixels drawn");

    let ground = [163, 120, 77];
    let brown = (0..image.height)
        .flat_map(|y| (0..image.width).map(move |x| (x, y)))
        .filter(|&(x, y)| {
            let pixel = image.at(x, y);
            (0..3).all(|c| pixel[c].abs_diff(ground[c]) <= 12)
        })
        .count();
    assert_eq!(brown, 0, "ground-coloured pixels drawn");

    // Where the unfiltered render puts the site, as the camera frames the
    // whole cloud either way.
    let pixel_at = |east: f64, north: f64| -> [u8; 3] {
        let (w, h) = (f64::from(x1 - x0), f64::from(y1 - y0));
        let x = f64::from(x0) + east / 100.0 * w;
        let y = f64::from(y1) - north / 60.0 * h;
        image.at(x as u32, y as u32)
    };
    let [r, g, b] = pixel_at(21.0, 44.0);
    assert!(r > g + 40 && r > b + 40, "building at ({r}, {g}, {b})");
    let [r, g, b] = pixel_at(80.0, 15.0);
    assert!(g > r + 20 && g > b + 10, "tree at ({r}, {g}, {b})");
    assert_eq!(pixel_at(20.0, 10.0), background, "open ground");

    assert_matches_golden("top_classification_no_ground", &image);
}

/// From the east, a little above, coloured by height: the trees (south,
/// on the left from here) reach higher than anything else.
#[test]
fn east_view_should_match_golden() {
    let Some(image) = render(
        "east_height",
        &[
            "--yaw=0",
            "--pitch=15",
            "--color",
            "height",
            "--point-size",
            "2",
        ],
    ) else {
        return;
    };
    let (count, [x0, _, x1, _]) = drawn(&image);
    assert!((2_000..40_000).contains(&count), "{count} pixels drawn");
    assert!(x0 > 5 && x1 < WIDTH - 5);
    assert_matches_golden("east_height", &image);
}

/// A grid line found in a row or column of a grid render: where its centre
/// is, in pixels, and how much it lightens or darkens the background in
/// all, which (unlike its strongest pixel) doesn't depend on where it falls
/// between pixel centres.
#[derive(Debug)]
struct Line {
    at: f64,
    weight: u32,
}

/// The grid lines `grid` adds to `plain` (the same render without the
/// grid) along the pixels `along` gives: runs of pixels that differ, each
/// centred where the difference weighs most.
fn grid_lines(
    grid: &Rgb,
    plain: &Rgb,
    along: impl Iterator<Item = (u32, u32)>,
    position: impl Fn((u32, u32)) -> u32,
) -> Vec<Line> {
    let mut lines = Vec::new();
    let mut run: Vec<(f64, u32)> = Vec::new();
    let mut finish = |run: &mut Vec<(f64, u32)>| {
        if !run.is_empty() {
            let total: u32 = run.iter().map(|(_, d)| d).sum();
            let at = run.iter().map(|(p, d)| p * f64::from(*d)).sum::<f64>() / f64::from(total);
            lines.push(Line { at, weight: total });
            run.clear();
        }
    };
    for pixel in along {
        let (a, b) = (grid.at(pixel.0, pixel.1), plain.at(pixel.0, pixel.1));
        let difference: u32 = (0..3).map(|c| u32::from(a[c].abs_diff(b[c]))).sum();
        if difference > 0 {
            // A pixel's centre is half a pixel in.
            run.push((f64::from(position(pixel)) + 0.5, difference));
        } else {
            finish(&mut run);
        }
    }
    finish(&mut run);
    lines
}

/// The grid lines down row `y`, across the image.
fn lines_across(grid: &Rgb, plain: &Rgb, y: u32) -> Vec<Line> {
    grid_lines(grid, plain, (0..grid.width).map(|x| (x, y)), |(x, _)| x)
}

/// The grid lines down column `x`.
fn lines_down(grid: &Rgb, plain: &Rgb, x: u32) -> Vec<Line> {
    grid_lines(grid, plain, (0..grid.height).map(|y| (x, y)), |(_, y)| y)
}

/// Every point the plain render draws, the grid render draws the same: the
/// grid is only drawn behind them.
fn assert_points_unchanged(grid: &Rgb, plain: &Rgb) {
    let background = most_common(plain);
    let changed = (0..plain.height)
        .flat_map(|y| (0..plain.width).map(move |x| (x, y)))
        .filter(|&(x, y)| is_drawn(plain.at(x, y), background) && grid.at(x, y) != plain.at(x, y))
        .count();
    assert_eq!(changed, 0, "points changed by the grid");
}

/// `lines`, all at whole multiples of `spacing` pixels from `zero` (within
/// a pixel), and as many as fit in `length` pixels.
fn assert_spaced(lines: &[Line], zero: f64, spacing: f64, length: u32, what: &str) {
    let at: Vec<f64> = lines.iter().map(|line| line.at).collect();
    for &x in &at {
        let steps = (x - zero) / spacing;
        let off = (steps - steps.round()).abs() * spacing;
        assert!(
            off < 1.0,
            "{what}: a line at {x:.1}, {off:.1} px off; {at:.1?}"
        );
    }
    let expected = (0..=(f64::from(length) / spacing) as i32 + 1)
        .flat_map(|i| [zero + f64::from(i) * spacing, zero - f64::from(i) * spacing])
        .filter(|&x| (1.0..f64::from(length) - 1.0).contains(&x))
        .map(|x| (x * 10.0).round() as i64)
        .collect::<std::collections::BTreeSet<_>>()
        .len();
    assert_eq!(at.len(), expected, "{what}: {at:.1?}");
}

/// Straight down at the whole site with the grid on. About 1.5 px a metre, so
/// only the 10 m lines show, faded the metre lines out. They're on whole
/// tens of metres of easting and northing: the target, the site's centre at
/// 500 050 E, 5 400 030 N, is where two of them cross, and the site's west
/// and east edges (500 000 and 500 100 E) are on lines too. The points are
/// drawn exactly as without the grid.
#[test]
fn top_view_grid_should_have_lines_every_ten_metres_on_the_files_coordinates() {
    let flags = [
        "--view",
        "top",
        "--color",
        "classification",
        "--no-edl",
        "--point-size",
        "3",
    ];
    let Some(plain) = render("top_grid_plain", &flags) else {
        return;
    };
    let Some(image) = render("top_grid", &[&flags[..], &["--grid"]].concat()) else {
        return;
    };
    assert_points_unchanged(&image, &plain);
    let (_, [x0, y0, x1, y1]) = drawn(&plain);
    // The drawn box is the site and half a point either side.
    let px_per_metre = f64::from(x1 + 1 - x0 - 3) / 100.0;
    assert!(
        (1.2..4.0).contains(&px_per_metre),
        "{px_per_metre} px a metre"
    );
    let (centre_x, centre_y) = (f64::from(WIDTH) / 2.0, f64::from(HEIGHT) / 2.0);

    // Above the site, the lines of constant easting, 10 m apart.
    assert!(y0 > 4, "no room above the site: {y0}");
    let across = lines_across(&image, &plain, 1);
    let ten_metres = across[across.len() / 2].at - across[across.len() / 2 - 1].at;
    assert!(
        (ten_metres - 10.0 * px_per_metre).abs() < 1.0,
        "lines {ten_metres} px apart, {px_per_metre} px a metre"
    );
    assert_spaced(&across, centre_x, ten_metres, WIDTH, "eastings");
    let site_edges = [f64::from(x0) + 1.5, f64::from(x1) - 0.5];
    for edge in site_edges {
        assert!(
            across.iter().any(|line| (line.at - edge).abs() < 2.0),
            "no line at the site's edge, x = {edge}: {across:?}"
        );
    }
    // Down a column between lines of easting, the lines of constant
    // northing where the site leaves room, above and below it.
    let column = lines_down(&image, &plain, WIDTH / 2 + (ten_metres / 2.0) as u32)
        .into_iter()
        .filter(|line| line.at < f64::from(y0) - 1.0 || line.at > f64::from(y1) + 2.0)
        .collect::<Vec<_>>();
    for line in &column {
        let steps = (line.at - centre_y) / ten_metres;
        assert!(
            (steps - steps.round()).abs() * ten_metres < 1.0,
            "a line of northing at y = {:.1}",
            line.at
        );
    }
    // A pixel on a line is lighter than the background, faintly.
    let background = most_common(&plain);
    let lightest = across.iter().map(|line| line.weight).max().unwrap();
    assert!(
        (15..=120).contains(&lightest),
        "lines lighten by {lightest} over {background:?}"
    );

    assert_matches_golden("top_grid", &image);
}

/// From the south, level and close, the grid stands upright facing the
/// camera: lines every metre along the easting and up the height, every
/// tenth stronger, on whole metres of the file's coordinates. The target is
/// at 500 050 E, 118 m up, so a strong line runs down the middle, and the
/// top half is sky above the trees in front of the camera.
#[test]
fn front_view_grid_should_stand_up_facing_the_camera() {
    let flags = [
        "--view",
        "front",
        "--target",
        "500050,5400030,118",
        "--distance",
        "18",
        "--color",
        "height",
        "--no-edl",
        "--point-size",
        "3",
    ];
    let Some(plain) = render("front_grid_plain", &flags) else {
        return;
    };
    let Some(image) = render("front_grid", &[&flags[..], &["--grid"]].concat()) else {
        return;
    };
    assert_points_unchanged(&image, &plain);
    let centre_x = f64::from(WIDTH) / 2.0;
    let centre_y = f64::from(HEIGHT) / 2.0;

    // Along the top row, the sky above everything: a line every metre.
    let across = lines_across(&image, &plain, 2);
    let gaps: Vec<f64> = across.windows(2).map(|w| w[1].at - w[0].at).collect();
    let mut sorted = gaps.clone();
    sorted.sort_by(f64::total_cmp);
    let metre = sorted[sorted.len() / 2];
    // 0.83 × 18 m tall over 200 px.
    let expected = f64::from(HEIGHT) / (0.83 * 18.0);
    assert!(
        (metre - expected).abs() < 1.0,
        "{metre} px a metre, not {expected}"
    );
    assert_spaced(&across, centre_x, metre, WIDTH, "eastings");
    // The stronger lines are every tenth, one at 500 050 E down the middle.
    let strongest = across.iter().map(|line| line.weight).max().unwrap();
    let major: Vec<f64> = across
        .iter()
        .filter(|line| line.weight * 4 > strongest * 3)
        .map(|line| line.at)
        .collect();
    assert!(!major.is_empty());
    for x in &major {
        let steps = (x - centre_x) / (10.0 * metre);
        assert!(
            (steps - steps.round()).abs() * 10.0 * metre < 1.0,
            "a strong line at x = {x:.1}: {major:.1?}"
        );
    }
    assert!(
        major.iter().any(|x| (x - centre_x).abs() < 1.0),
        "{major:.1?}"
    );
    let weakest = across.iter().map(|line| line.weight).min().unwrap();
    assert!(strongest > weakest, "the 10 m lines are stronger");

    // Down a column, in the sky above the target (118 m): lines every metre
    // of height, the one at 120 m stronger.
    let down: Vec<Line> = lines_down(&image, &plain, 3)
        .into_iter()
        .filter(|line| line.at < centre_y - 2.0)
        .collect();
    let heights: Vec<f64> = down
        .iter()
        .map(|line| 118.0 + (centre_y - line.at) / metre)
        .collect();
    for height in &heights {
        assert!(
            (height - height.round()).abs() * metre < 1.0,
            "{heights:.2?}"
        );
    }
    let at_120 = down
        .iter()
        .find(|line| (118.0 + (centre_y - line.at) / metre - 120.0).abs() < 0.3)
        .expect("a line at 120 m");
    assert!(
        down.iter().all(|line| line.weight <= at_120.weight),
        "{down:?}"
    );

    assert_matches_golden("front_grid", &image);
}

/// What a pixel of a difference render shows, by its hue: the theme's grey,
/// vermilion and sky blue keep their hue when eye-dome lighting darkens
/// them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Both,
    OnlyA,
    OnlyB,
}

fn kind(pixel: [u8; 3], background: [u8; 3]) -> Option<Kind> {
    if !is_drawn(pixel, background) {
        return None;
    }
    let [r, g, b] = pixel.map(i32::from);
    if r > g + 30 && r > b + 50 {
        Some(Kind::OnlyA)
    } else if b > r + 50 {
        Some(Kind::OnlyB)
    } else if (r - g).abs() <= 12 && (g - b).abs() <= 12 && r > 24 {
        Some(Kind::Both)
    } else {
        None
    }
}

/// Every pixel of `kind`, as (x, y).
fn pixels_of(image: &Rgb, wanted: Kind) -> Vec<(u32, u32)> {
    let background = background(image);
    (0..image.height)
        .flat_map(|y| (0..image.width).map(move |x| (x, y)))
        .filter(|&(x, y)| kind(image.at(x, y), background) == Some(wanted))
        .collect()
}

/// Where a top view of the fixture's site draws the point `east`, `north`
/// metres from its south-west corner, given the box it draws the site in.
fn site_pixel([x0, y0, x1, y1]: [u32; 4], east: f64, north: f64) -> (f64, f64) {
    let (w, h) = (f64::from(x1 - x0), f64::from(y1 - y0));
    (
        f64::from(x0) + east / 100.0 * w,
        f64::from(y0) + (1.0 - north / 60.0) * h,
    )
}

/// The flags of the difference renders: by depth too, else the removed tree
/// and the new shed would match the ground behind them.
///
/// PDAL lays out the two files' octrees differently, so the same points
/// fall in different nodes. The renders load every node and draw points at
/// a fixed size, so both clouds draw each point they share the same; with
/// less detail loaded, or adaptive sizes (which come from each node's
/// spacing), unchanged trees show specks only in one.
const DIFFERENCE: [&str; 8] = [
    "--color",
    "difference",
    "--difference-depth",
    "0.5",
    "--point-size",
    "2",
    "--target-spacing",
    "0.5",
];

/// Fixture B against the fixture from above: the removed tree is only in A,
/// the new shed only in B, and everything else, such as the open ground and
/// the other trees, in both.
#[test]
fn difference_from_above_should_show_the_removed_tree_and_the_new_shed() {
    let mut flags = DIFFERENCE.to_vec();
    flags.extend(["--view", "top"]);
    let Some(image) = render_compared("difference_top", &common::fixture_b(), &flags) else {
        return;
    };
    let (_, bbox) = drawn(&image);
    let (only_a, only_b) = (
        pixels_of(&image, Kind::OnlyA),
        pixels_of(&image, Kind::OnlyB),
    );
    let both = pixels_of(&image, Kind::Both);
    eprintln!(
        "pixels: {} both, {} only in A, {} only in B",
        both.len(),
        only_a.len(),
        only_b.len()
    );
    let metres_per_pixel = 100.0 / f64::from(bbox[2] - bbox[0]);
    // The tree is 481 points, where its crown is over the ground; the shed
    // is 6 x 5 m of roof.
    assert!(only_a.len() > 15, "{} pixels only in A", only_a.len());
    assert!(only_b.len() > 60, "{} pixels only in B", only_b.len());
    let [tree_x, tree_y] = common::expected_b::REMOVED_TREE;
    let (tree_px, tree_py) = site_pixel(bbox, tree_x, tree_y);
    let reach = (common::expected_b::REMOVED_TREE_RADIUS + 1.0) / metres_per_pixel;
    for &(x, y) in &only_a {
        let distance = (f64::from(x) - tree_px).hypot(f64::from(y) - tree_py);
        assert!(
            distance <= reach,
            "only in A at ({x}, {y}), away from the tree"
        );
    }
    let [[sx0, sy0], [sx1, sy1]] = common::expected_b::SHED;
    let (left, top) = site_pixel(bbox, sx0 - 1.0, sy1 + 1.0);
    let (right, bottom) = site_pixel(bbox, sx1 + 1.0, sy0 - 1.0);
    for &(x, y) in &only_b {
        let (x, y) = (f64::from(x), f64::from(y));
        assert!(
            (left..=right).contains(&x) && (top..=bottom).contains(&y),
            "only in B at ({x}, {y}), away from the shed"
        );
    }
    // Open ground and the tallest tree, which haven't changed.
    let background = background(&image);
    for (east, north) in [(20.0, 10.0), (80.0, 15.0), (21.0, 44.0)] {
        let (x, y) = site_pixel(bbox, east, north);
        let near: Vec<_> = (-2..=2)
            .flat_map(|dy| (-2..=2).map(move |dx| (dx, dy)))
            .filter_map(|(dx, dy)| {
                kind(
                    image.at((x as i32 + dx) as u32, (y as i32 + dy) as u32),
                    background,
                )
            })
            .collect();
        assert!(
            !near.is_empty() && near.iter().all(|&kind| kind == Kind::Both),
            "at {east}, {north} m: {near:?}"
        );
    }
    assert_matches_golden("difference_top", &image);
}

/// The default view of the same: the shed (west) and the removed tree
/// (east of it) stand out, as only in B and only in A.
#[test]
fn difference_from_the_south_should_show_the_shed_west_of_the_removed_tree() {
    let Some(image) = render_compared("difference_default", &common::fixture_b(), &DIFFERENCE)
    else {
        return;
    };
    let (only_a, only_b) = (
        pixels_of(&image, Kind::OnlyA),
        pixels_of(&image, Kind::OnlyB),
    );
    let both = pixels_of(&image, Kind::Both);
    eprintln!(
        "pixels: {} both, {} only in A, {} only in B",
        both.len(),
        only_a.len(),
        only_b.len()
    );
    assert!(only_a.len() > 50, "{} pixels only in A", only_a.len());
    assert!(only_b.len() > 50, "{} pixels only in B", only_b.len());
    assert!(both.len() > 10 * (only_a.len() + only_b.len()));
    let mean_x = |pixels: &[(u32, u32)]| {
        pixels.iter().map(|&(x, _)| f64::from(x)).sum::<f64>() / pixels.len() as f64
    };
    assert!(
        mean_x(&only_b) + 10.0 < mean_x(&only_a),
        "the shed should be west of the tree"
    );
    assert_matches_golden("difference_default", &image);
}

/// A cloud compared with itself is in both everywhere, with or without the
/// depth check.
#[test]
fn difference_of_a_cloud_with_itself_should_find_nothing_only_in_one() {
    for (name, flags) in [
        ("difference_self_depth", &DIFFERENCE[..]),
        (
            "difference_self",
            &[&DIFFERENCE[..2], &DIFFERENCE[4..]].concat()[..],
        ),
    ] {
        let Some(image) = render_compared(name, &common::fixture(), flags) else {
            return;
        };
        let both = pixels_of(&image, Kind::Both).len();
        let only_a = pixels_of(&image, Kind::OnlyA).len();
        let only_b = pixels_of(&image, Kind::OnlyB).len();
        eprintln!("{name}: {both} both, {only_a} only in A, {only_b} only in B");
        assert!(both > 3_000, "{name}: {both} pixels in both");
        assert_eq!((only_a, only_b), (0, 0), "{name}");
    }
}

/// Without --compare there's nothing to colour by difference. Checked
/// before looking for a GPU, so this runs without one.
#[test]
fn difference_without_a_second_cloud_should_fail() {
    let dir = common::scratch_dir("golden_render-difference_alone");
    let output = dir.join("out.png");
    let fixture = common::fixture();
    let argv = [
        "render",
        fixture.to_str().unwrap(),
        "-o",
        output.to_str().unwrap(),
        "--color",
        "difference",
    ];
    let error = copcat::render(&Cli::try_parse_from(argv).unwrap().render).unwrap_err();
    assert!(error.contains("--compare"), "{error}");
    assert!(!output.exists());
}

/// Both clouds drawn together in their own colours, from above: the tree
/// only A has and the shed only B has both show, where the generator put
/// them.
#[test]
fn two_clouds_should_draw_together_in_one_frame() {
    let flags = [
        "--view",
        "top",
        "--color",
        "classification",
        "--no-edl",
        "--point-size",
        "3",
    ];
    let Some(image) = render_compared("compare_classification", &common::fixture_b(), &flags)
    else {
        return;
    };
    let (_, bbox) = drawn(&image);
    let sample = |east: f64, north: f64| -> [u32; 3] {
        let (x, y) = site_pixel(bbox, east, north);
        let mut sum = [0; 3];
        for dy in -1..=1 {
            for dx in -1..=1 {
                let pixel = image.at((x as i32 + dx) as u32, (y as i32 + dy) as u32);
                for c in 0..3 {
                    sum[c] += u32::from(pixel[c]);
                }
            }
        }
        sum.map(|s| s / 9)
    };
    // The removed tree, from A: classification dark green.
    let [r, g, b] = sample(55.0, 10.0);
    assert!(g > r + 20 && g > b + 10, "tree at ({r}, {g}, {b})");
    // The shed, from B: classification red, like the building.
    let [r, g, b] = sample(38.0, 22.5);
    assert!(r > g + 40 && r > b + 40, "shed at ({r}, {g}, {b})");
    assert_matches_golden("compare_classification", &image);
}

/// The average colour of the 5 x 5 pixels around a point given in metres
/// from the site's south-west corner, in a top view framed like `bbox`.
fn site_colour(image: &Rgb, bbox: [u32; 4], east: f64, north: f64) -> [u32; 3] {
    let (x, y) = site_pixel(bbox, east, north);
    let mut sum = [0; 3];
    for dy in -2..=2 {
        for dx in -2..=2 {
            let pixel = image.at((x as i32 + dx) as u32, (y as i32 + dy) as u32);
            for c in 0..3 {
                sum[c] += u32::from(pixel[c]);
            }
        }
    }
    sum.map(|s| s / 25)
}

/// Coloured by intensity from above, over the automatic range: the bright
/// roof (4000) is at the yellow end of viridis and the dark trees (200 to
/// 500) at the purple end, though 1% of points are saturated at 65535.
#[test]
fn intensity_from_above_should_ramp_from_the_trees_to_the_roof() {
    let flags = [
        "--view",
        "top",
        "--color",
        "dimension",
        "--no-edl",
        "--point-size",
        "3",
    ];
    let Some(image) = render_source("top_intensity", &common::fixture_dims(), &flags) else {
        return;
    };
    let (_, bbox) = drawn(&image);
    let [r, g, b] = site_colour(&image, bbox, 21.0, 44.0);
    assert!(r > b + 60 && g > b + 60, "roof at ({r}, {g}, {b})");
    let [r, g, b] = site_colour(&image, bbox, 80.0, 15.0);
    assert!(b > g + 20 && r < 120, "tree at ({r}, {g}, {b})");
    assert_matches_golden("top_intensity", &image);

    // The full range, 200 to 65535, as the saturated points stretch it to:
    // then the roof is dark too.
    let full = [&flags[..], &["--dimension-range", "200,65535"]].concat();
    let Some(image) = render_source("top_intensity_full", &common::fixture_dims(), &full) else {
        return;
    };
    let [r, g, b] = site_colour(&image, bbox, 21.0, 44.0);
    assert!(b > g + 20 && r < 120, "roof at ({r}, {g}, {b})");
}

/// Coloured by the extra-bytes dimension Confidence, from the south: it
/// falls from 0.95 in the west to 0.35 in the east, so the ground runs from
/// yellow to blue.
#[test]
fn an_extra_bytes_dimension_should_colour_the_points() {
    let flags = ["--color", "dimension", "--dimension", "Confidence"];
    let default = [&flags[..], &["--point-size", "2"]].concat();
    let Some(image) = render_source("default_confidence", &common::fixture_dims(), &default) else {
        return;
    };
    let (count, _) = drawn(&image);
    assert!((3_000..40_000).contains(&count), "{count} pixels drawn");
    assert_matches_golden("default_confidence", &image);

    let top = [
        &flags[..],
        &["--view", "top", "--no-edl", "--point-size", "3"],
    ]
    .concat();
    let Some(image) = render_source("top_confidence", &common::fixture_dims(), &top) else {
        return;
    };
    let (_, bbox) = drawn(&image);
    let [r, g, b] = site_colour(&image, bbox, 4.0, 20.0);
    assert!(r > b + 60 && g > b + 60, "west ground at ({r}, {g}, {b})");
    let [r, g, b] = site_colour(&image, bbox, 96.0, 50.0);
    assert!(b > r + 40, "east ground at ({r}, {g}, {b})");
}

/// A dimension none of the clouds has is an error naming the ones there
/// are. Found once the file is open, after looking for a GPU.
#[test]
fn a_dimension_the_file_lacks_should_fail() {
    let dir = common::scratch_dir("golden_render-missing_dimension");
    let output = dir.join("out.png");
    let fixture = common::fixture();
    let argv = [
        "render",
        fixture.to_str().unwrap(),
        "-o",
        output.to_str().unwrap(),
        "--color",
        "dimension",
        "--dimension",
        "confidence",
    ];
    let error = copcat::render(&Cli::try_parse_from(argv).unwrap().render).unwrap_err();
    if error.starts_with("couldn't find a GPU") {
        common::skip_or_fail_without_gpu(&error);
        return;
    }
    assert!(error.contains("confidence"), "{error}");
    assert!(error.contains("intensity"), "{error}");
    assert!(!output.exists());
}

/// The colour most pixels have.
fn most_common(image: &Rgb) -> [u8; 3] {
    let mut counts = std::collections::HashMap::new();
    for pixel in &image.pixels {
        *counts.entry(*pixel).or_insert(0) += 1;
    }
    counts
        .into_iter()
        .max_by_key(|(_, count)| *count)
        .map(|(pixel, _)| pixel)
        .unwrap()
}

/// The share of pixels in `[x0, y0, x1, y1)` that something is drawn on.
fn coverage(image: &Rgb, [x0, y0, x1, y1]: [u32; 4], background: [u8; 3]) -> f64 {
    let drawn = (y0..y1)
        .flat_map(|y| (x0..x1).map(move |x| (x, y)))
        .filter(|&(x, y)| is_drawn(image.at(x, y), background))
        .count();
    drawn as f64 / f64::from((x1 - x0) * (y1 - y0))
}

/// Looking straight down at open ground in the south-west, about 7 px
/// between points: 2 px points leave most of it empty, while adaptive sizes
/// cover it.
#[test]
fn adaptive_points_should_fill_ground_that_fixed_points_leave_gaps_in() {
    let view = [
        "--view",
        "top",
        "--target",
        "500025,5400015,100",
        "--distance",
        "30",
        "--no-edl",
    ];
    let with = |mode: &str| -> Option<Rgb> {
        let mut flags = view.to_vec();
        flags.extend(["--point-size-mode", mode]);
        render(&format!("ground_close_{mode}"), &flags)
    };
    let (Some(adaptive), Some(fixed)) = (with("adaptive"), with("fixed")) else {
        return;
    };
    // Ground fills the adaptive image to its corners, so take the clear
    // colour from the fixed one, where most pixels are empty.
    let clear = most_common(&fixed);
    // The middle of the image, all ground.
    let middle = [WIDTH / 4, HEIGHT / 4, WIDTH * 3 / 4, HEIGHT * 3 / 4];
    let (adaptive, fixed) = (
        coverage(&adaptive, middle, clear),
        coverage(&fixed, middle, clear),
    );
    eprintln!("ground covered: adaptive {adaptive:.3}, fixed {fixed:.3}");
    assert!(
        adaptive > 0.85 && fixed < 0.3,
        "ground covered: adaptive {adaptive:.2}, fixed {fixed:.2}"
    );
}

/// From far away the points are much closer together than 2 px, so
/// adaptive points are smaller and cover no more than fixed ones.
#[test]
fn adaptive_points_should_not_cover_more_than_fixed_from_far_away() {
    let with = |mode: &str| -> Option<Rgb> {
        let flags = ["--distance", "600", "--no-edl", "--point-size-mode", mode];
        render(&format!("far_{mode}"), &flags)
    };
    let (Some(adaptive), Some(fixed)) = (with("adaptive"), with("fixed")) else {
        return;
    };
    let ((adaptive, _), (fixed, _)) = (drawn(&adaptive), drawn(&fixed));
    eprintln!("pixels drawn from far away: adaptive {adaptive}, fixed {fixed}");
    assert!(
        adaptive > 0 && adaptive <= fixed,
        "pixels drawn: adaptive {adaptive}, fixed {fixed}"
    );
}

/// fixture-sparse.copc.laz's dense patch from the south, adaptive. The
/// root's points over the patch are drawn no bigger than the patch's own,
/// rather than as bumps on it, and the scattered points around it as big as
/// the gaps between them.
#[test]
fn sparse_patch_adaptive_should_match_golden() {
    let view = [
        "--target",
        "500026,5400026,100.65",
        "--distance",
        "30",
        "--yaw",
        "-90",
        "--pitch",
        "35",
    ];
    let Some(image) = render_source("sparse_patch_adaptive", &common::fixture_sparse(), &view)
    else {
        return;
    };
    assert_matches_golden("sparse_patch_adaptive", &image);
}

/// Pixels of the blue the lone points in the air of fixture-sparse.copc.laz
/// are drawn in.
fn blue_pixels(image: &Rgb) -> usize {
    image
        .pixels
        .iter()
        .filter(|[r, g, b]| *b > r.saturating_add(80) && *b > g.saturating_add(60))
        .count()
}

/// fixture-sparse.copc.laz's 30 lone points in the air are its root's,
/// whose points are 3 m apart, which from 120 m away would be drawn at the
/// largest size. Adaptive sizes draw them as the LOD would have refined them
/// instead: no bigger than 4 px points.
#[test]
fn adaptive_should_draw_lone_points_small() {
    let with = |flags: &[&str]| -> Option<Rgb> {
        let mut argv = vec![
            "--target",
            "500030,5400030,120",
            "--distance",
            "120",
            "--yaw",
            "-90",
            "--pitch",
            "10",
            "--no-edl",
        ];
        argv.extend_from_slice(flags);
        let name = format!("lone_{}", flags.join("_"));
        render_source(&name, &common::fixture_sparse(), &argv)
    };
    let (Some(adaptive), Some(fixed)) = (
        with(&["--point-size-mode", "adaptive"]),
        with(&["--point-size", "4"]),
    ) else {
        return;
    };
    let (adaptive, fixed) = (blue_pixels(&adaptive), blue_pixels(&fixed));
    eprintln!("lone points' pixels: adaptive {adaptive}, fixed 4 px {fixed}");
    assert!(
        adaptive > 0 && adaptive <= fixed,
        "lone points' pixels: adaptive {adaptive}, fixed 4 px {fixed}"
    );
}

/// The same view from a file and over HTTP gives the same pixels.
#[test]
fn render_over_http_should_match_render_from_file() {
    let server = common::server::FileServer::serve(common::data_dir());
    let url = server.url("fixture.copc.laz");
    let dir = common::scratch_dir("golden_render-http");
    let mut images = Vec::new();
    for (name, source) in [
        ("file", common::fixture().to_str().unwrap().to_owned()),
        ("http", url),
    ] {
        let output = dir.join(format!("{name}.png"));
        let argv = [
            "render",
            &source,
            "-o",
            output.to_str().unwrap(),
            "--width",
            "160",
            "--height",
            "100",
        ];
        let args = Cli::try_parse_from(argv).unwrap().render;
        if let Err(error) = copcat::render(&args) {
            common::skip_or_fail_without_gpu(&error);
            return;
        }
        images.push(common::read_png(&output));
    }
    assert!(
        images[0].pixels == images[1].pixels,
        "file and HTTP renders differ"
    );
}

/// The flags of the filtered top views: straight down, coloured by height,
/// with no shading, so a point's pixels depend only on it.
const TOP_HEIGHT: [&str; 7] = [
    "--view",
    "top",
    "--color",
    "height",
    "--no-edl",
    "--point-size",
    "3",
];

/// From above, coloured by height, keeping only points with a Confidence
/// over 0.32: the trees (0.1 to 0.3) are gone, so where the tallest one's
/// yellow tip was is the ground under it, while the ground (0.35 and up),
/// the building and the hedge are drawn exactly as without the filter.
#[test]
fn a_confidence_filter_should_leave_out_the_trees_whatever_the_colouring() {
    let dims = common::fixture_dims();
    let Some(plain) = render_source("top_height_dims", &dims, &TOP_HEIGHT) else {
        return;
    };
    let filtered = [&TOP_HEIGHT[..], &["--filter", "Confidence > 0.32"]].concat();
    let Some(image) = render_source("top_height_confidence_filter", &dims, &filtered) else {
        return;
    };
    let (_, bbox) = drawn(&plain);
    assert_eq!(drawn(&image).1, bbox, "the site's corners are ground");
    let [r, g, _] = site_colour(&plain, bbox, 80.0, 15.0);
    assert!(
        r > 120 && g > 150,
        "the tree's tip unfiltered at ({r}, {g}, _)"
    );
    let [r, g, b] = site_colour(&image, bbox, 80.0, 15.0);
    assert!(
        g < 100 && b > r,
        "the tallest tree filtered at ({r}, {g}, {b})"
    );
    // Away from the trees nothing changed: the building and the open
    // ground in the west.
    for (east, north) in [(21.0, 44.0), (10.0, 30.0), (20.0, 10.0)] {
        assert_eq!(
            site_colour(&image, bbox, east, north),
            site_colour(&plain, bbox, east, north),
            "at {east}, {north} m"
        );
    }
    assert_matches_golden("top_height_confidence_filter", &image);
}

/// Filtering by class from the default view, coloured by RGB: without the
/// ground, only the building, the hedge and the trees are left.
#[test]
fn a_classification_filter_should_leave_out_the_ground_in_rgb() {
    let Some(all) = render("default_rgb_all", &[]) else {
        return;
    };
    let Some(image) = render(
        "default_rgb_no_ground",
        &["--filter", "classification != 2"],
    ) else {
        return;
    };
    let ((all_count, _), (count, _)) = (drawn(&all), drawn(&image));
    // The ground is most of the site.
    assert!(count * 3 < all_count, "{count} of {all_count} pixels drawn");
    assert!(count > 300, "{count} pixels drawn");
    assert_matches_golden("default_rgb_no_ground", &image);
}

/// Hiding a class while colouring by class and filtering it out draw the
/// same pixels.
#[test]
fn a_classification_filter_should_draw_what_hiding_the_class_does() {
    let flags = [
        "--view",
        "top",
        "--color",
        "classification",
        "--no-edl",
        "--point-size",
        "3",
    ];
    let hidden = [&flags[..], &["--hide-class", "2"]].concat();
    let Some(hidden) = render("top_classification_hidden", &hidden) else {
        return;
    };
    let filtered = [&flags[..], &["--filter", "classification ne 2"]].concat();
    let Some(filtered) = render("top_classification_filtered", &filtered) else {
        return;
    };
    assert!(hidden.pixels == filtered.pixels, "the renders differ");
}

/// A filter every point passes draws exactly what no filter does, and one
/// none passes draws nothing at all, eye-dome lighting included.
#[test]
fn filters_keeping_everything_or_nothing_should_draw_all_or_nothing() {
    let Some(plain) = render("default_unfiltered", &[]) else {
        return;
    };
    let Some(everything) = render("default_keep_all", &["--filter", "classification >= 0"]) else {
        return;
    };
    assert!(
        plain.pixels == everything.pixels,
        "keeping every point changed the render"
    );
    let Some(nothing) = render("default_keep_none", &["--filter", "classification > 255"]) else {
        return;
    };
    let background = background(&plain);
    assert!(
        nothing.pixels.iter().all(|pixel| *pixel == background),
        "something drawn though every point fails the filter"
    );
}

/// The difference colouring compares only the points the filters keep:
/// without high vegetation (class 5) the removed tree isn't in either cloud,
/// so nothing is only in A, while the shed (a building) is still only in B.
#[test]
fn filters_should_apply_to_the_difference_colouring() {
    let mut flags = DIFFERENCE.to_vec();
    flags.extend(["--view", "top", "--filter", "classification != 5"]);
    let Some(image) = render_compared("difference_top_no_trees", &common::fixture_b(), &flags)
    else {
        return;
    };
    let (only_a, only_b) = (
        pixels_of(&image, Kind::OnlyA).len(),
        pixels_of(&image, Kind::OnlyB).len(),
    );
    eprintln!("{only_a} pixels only in A, {only_b} only in B");
    assert_eq!(only_a, 0);
    assert!(only_b > 60, "{only_b} pixels only in B");
}

/// A filter of a dimension one cloud doesn't have leaves that cloud's points
/// alone: compared with the fixture, which has no Confidence, the fixture's
/// trees are still drawn where the filter took the first cloud's away.
#[test]
fn a_filter_should_not_apply_to_a_cloud_without_its_dimension() {
    let fixture = common::fixture();
    let mut flags = vec!["--compare", fixture.to_str().unwrap()];
    flags.extend(TOP_HEIGHT);
    flags.extend(["--filter", "Confidence > 0.32"]);
    let Some(image) = render_source(
        "top_height_filter_one_cloud",
        &common::fixture_dims(),
        &flags,
    ) else {
        return;
    };
    let (_, bbox) = drawn(&image);
    let [r, g, _] = site_colour(&image, bbox, 80.0, 15.0);
    assert!(r > 120 && g > 150, "the tree's tip at ({r}, {g}, _)");
}

/// A raster in `tests/data/raster/`, as `--raster` takes it.
fn raster(name: &str) -> String {
    let path = common::data_dir().join("raster").join(name);
    path.to_str().unwrap().to_owned()
}

/// Renders rasters alone, with no cloud: `flags` are `copcat render`'s, and
/// must name them with `--raster`.
fn render_rasters(name: &str, flags: &[&str]) -> Option<Rgb> {
    let dir = common::scratch_dir(&format!("golden_render-{name}"));
    let output = dir.join(format!("{name}.png"));
    let size = [WIDTH.to_string(), HEIGHT.to_string()];
    let mut argv = vec![
        "render",
        "-o",
        output.to_str().unwrap(),
        "--width",
        &size[0],
        "--height",
        &size[1],
    ];
    argv.extend_from_slice(flags);
    let args = Cli::try_parse_from(argv).unwrap().render;
    if let Err(error) = copcat::render(&args) {
        common::skip_or_fail_without_gpu(&error);
        return None;
    }
    Some(common::read_png(&output))
}

/// The colour `rgb-cog.tif` has `east`, `north` metres from the site's
/// south-west corner: constant over 2 m cells, red 5 a cell east, green 8 a
/// cell north, blue 128.
fn rgb_cog_colour(east: f64, north: f64) -> [u32; 3] {
    let (i, j) = ((east / 2.0).floor() as u32, (north / 2.0).floor() as u32);
    [5 * i, 8 * j, 128]
}

fn assert_near(got: [u32; 3], want: [u32; 3], what: &str) {
    assert!(
        (0..3).all(|c| got[c].abs_diff(want[c]) <= 12),
        "{what}: {got:?}, want about {want:?}"
    );
}

/// The RGB raster alone, from straight above (as a raster alone is drawn
/// unless told otherwise): it fills a box the site's 100 x 60 m shape, north
/// up, in its own colours, with a hole where its mask hides the north-east
/// corner.
#[test]
fn a_raster_alone_should_be_drawn_from_above() {
    let rgb = raster("rgb-cog.tif");
    let Some(image) = render_rasters("raster_alone", &["--raster", &rgb]) else {
        return;
    };
    let (count, bbox) = drawn(&image);
    let [x0, y0, x1, y1] = bbox;
    let (w, h) = (f64::from(x1 + 1 - x0), f64::from(y1 + 1 - y0));
    assert!((w / h - 100.0 / 60.0).abs() < 0.05, "drawn box {w} x {h}");
    // All but the masked tenth of a sixth.
    let share = count as f64 / (w * h);
    assert!((0.95..0.99).contains(&share), "{share} of the box drawn");
    // Away from the 2 m cells' edges.
    for (east, north) in [(5.0, 5.0), (51.0, 31.0), (95.0, 5.0), (5.0, 55.0)] {
        assert_near(
            site_colour(&image, bbox, east, north),
            rgb_cog_colour(east, north),
            &format!("at {east}, {north} m"),
        );
    }
    let (x, y) = site_pixel(bbox, 95.0, 55.0);
    assert_eq!(image.at(x as u32, y as u32), background(&image), "masked");
    assert_matches_golden("raster_alone", &image);
}

/// The RGB raster under the fixture from above: the ground's points lie on
/// it and hide it, while with the ground hidden it shows between the
/// building and the trees, which are still drawn over it.
#[test]
fn a_raster_should_lie_under_the_cloud() {
    let rgb = raster("rgb-cog.tif");
    let flags = [
        "--view",
        "top",
        "--color",
        "classification",
        "--no-edl",
        "--point-size",
        "3",
        "--raster",
        &rgb,
    ];
    let Some(with_ground) = render("raster_under_ground", &flags) else {
        return;
    };
    let (_, bbox) = drawn(&with_ground);
    let [r, g, b] = site_colour(&with_ground, bbox, 20.0, 10.0);
    assert!(r > g && g > b, "ground over the raster at ({r}, {g}, {b})");

    let hidden = [&flags[..], &["--hide-class", "2"]].concat();
    let Some(image) = render("raster_under_cloud", &hidden) else {
        return;
    };
    // The raster's box is the site's, so it frames the same.
    let (_, raster_box) = drawn(&image);
    for c in 0..4 {
        assert!(
            raster_box[c].abs_diff(bbox[c]) <= 2,
            "{raster_box:?}, {bbox:?}"
        );
    }
    for (east, north) in [(20.0, 10.0), (50.0, 30.0), (5.0, 55.0)] {
        assert_near(
            site_colour(&image, bbox, east, north),
            rgb_cog_colour(east, north),
            &format!("raster at {east}, {north} m"),
        );
    }
    let [r, g, b] = site_colour(&image, bbox, 21.0, 44.0);
    assert!(r > g + 40 && r > b + 40, "building at ({r}, {g}, {b})");
    let [r, g, b] = site_colour(&image, bbox, 80.0, 15.0);
    assert!(g > r + 20 && g > b + 10, "tree at ({r}, {g}, {b})");
    assert_matches_golden("raster_under_cloud", &image);
}

/// The DSM drawn as a surface with the fixture from the south, the ground
/// hidden: the surface, coloured by height like the points, runs under the
/// trees and the building, which stand up out of it. (The DSM's hole under
/// the building is behind its walls from here.)
#[test]
fn a_dsm_should_be_drawn_as_a_surface_under_the_cloud() {
    let dsm = raster("dsm-cog.tif");
    let flags = [
        "--color",
        "classification",
        "--hide-class",
        "2",
        "--no-edl",
        "--point-size",
        "2",
        "--raster",
        &dsm,
    ];
    let Some(image) = render("dsm_surface", &flags) else {
        return;
    };
    let Some(plain) = render("dsm_surface_plain", &flags[..flags.len() - 2]) else {
        return;
    };
    let (count, _) = drawn(&image);
    let (plain_count, _) = drawn(&plain);
    // The surface covers far more than the trees and the building.
    assert!(
        count > 3 * plain_count,
        "{count} pixels, {plain_count} without"
    );
    // Every point drawn without the surface is drawn the same with it: they
    // all stand on or above it.
    let clear = background(&plain);
    let points: Vec<(u32, u32)> = (0..plain.height)
        .flat_map(|y| (0..plain.width).map(move |x| (x, y)))
        .filter(|&(x, y)| is_drawn(plain.at(x, y), clear))
        .collect();
    let changed = points
        .iter()
        .filter(|&&(x, y)| image.at(x, y) != plain.at(x, y))
        .count();
    assert!(
        changed * 50 < points.len(),
        "{changed} of {} point pixels changed",
        points.len()
    );
    // The surface itself is viridis, low and blue-purple here.
    let surface = (0..image.height)
        .flat_map(|y| (0..image.width).map(move |x| (x, y)))
        .filter(|&(x, y)| !is_drawn(plain.at(x, y), clear) && is_drawn(image.at(x, y), clear))
        .map(|(x, y)| image.at(x, y))
        .filter(|[r, g, b]| b > r && b > g)
        .count();
    assert!(surface * 2 > count - points.len(), "{surface} blue pixels");
    assert_matches_golden("dsm_surface", &image);
}
