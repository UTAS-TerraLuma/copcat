//! Shared by the integration tests: the fixture, a file server, and PNG and
//! GPU helpers.

#![allow(dead_code)] // Each test binary uses a different part of this.

pub mod server;

use std::fs::File;
use std::io::BufWriter;
use std::path::{Path, PathBuf};

/// The repository's `tests/data` directory.
pub fn data_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("data")
}

/// The synthetic fixture's path. See `tests/data/README.md`.
pub fn fixture() -> PathBuf {
    data_dir().join("fixture.copc.laz")
}

/// The fixture changed, to compare with it. See `tests/data/README.md`.
pub fn fixture_b() -> PathBuf {
    data_dir().join("fixture-b.copc.laz")
}

/// The fixture with intensities and a float extra-bytes dimension,
/// Confidence. See `tests/data/README.md`.
pub fn fixture_dims() -> PathBuf {
    data_dir().join("fixture-dims.copc.laz")
}

/// A dense patch among sparse and lone points, for adaptive point sizes.
/// See `tests/data/README.md`.
pub fn fixture_sparse() -> PathBuf {
    data_dir().join("fixture-sparse.copc.laz")
}

/// What `tests/data/generate_fixture.py b` put in fixture B: the fixture
/// without its smallest tree, plus a shed, with the same bounds.
pub mod expected_b {
    pub const POINTS: u64 = 7621;
    /// (class, count): ground, low vegetation, high vegetation, building.
    pub const CLASSES: [(u32, usize); 4] = [(2, 3969), (3, 400), (5, 1984), (6, 1268)];
    /// Points of the fixture's that B doesn't have: the removed tree's.
    pub const ONLY_IN_A: usize = 481;
    /// Points of B's that the fixture doesn't have: the shed's.
    pub const ONLY_IN_B: usize = 363;
    /// The removed tree's trunk, in metres from the south-west corner.
    pub const REMOVED_TREE: [f64; 2] = [55.0, 10.0];
    /// How far its points reach from the trunk.
    pub const REMOVED_TREE_RADIUS: f64 = 3.6;
    /// The shed's footprint, from the south-west corner: min and max X, Y.
    pub const SHED: [[f64; 2]; 2] = [[35.0, 20.0], [41.0, 25.0]];
    /// Its roof's height above the ground at its south-west corner.
    pub const SHED_HEIGHT: f64 = 3.0;
}

/// What `tests/data/generate_fixture.py` put in the fixture.
pub mod expected {
    pub const POINTS: u64 = 7739;
    pub const BOUNDS_MIN: [f64; 3] = [500_000.0, 5_400_000.0, 100.0];
    pub const BOUNDS_MAX: [f64; 3] = [500_100.0, 5_400_060.0, 125.0];
    /// (class, count): ground, low vegetation, high vegetation, building.
    pub const CLASSES: [(u32, usize); 4] = [(2, 3969), (3, 400), (5, 2465), (6, 905)];
}

/// A scratch directory for one test's outputs, emptied first. Under
/// `target/` so it's ignored by git and cleaned by `cargo clean`.
pub fn scratch_dir(test: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(test);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Set (to anything) where a GPU, real or software, is meant to exist, such
/// as CI: then a missing adapter fails GPU tests instead of skipping them.
pub const REQUIRE_GPU: &str = "COPCAT_REQUIRE_GPU";

/// Set to leave UI snapshots uncompared, see [`snapshot`].
pub const SKIP_SNAPSHOTS: &str = "COPCAT_SKIP_SNAPSHOTS";

/// Compares the harness's picture with `tests/snapshots/<name>.png`, as
/// `Harness::snapshot` does.
///
/// The snapshots are made on Windows with WARP. Other software renderers
/// draw a few pixels differently (lavapipe: 58 in one snapshot), so where
/// `COPCAT_SKIP_SNAPSHOTS` is set, as on the Linux CI runner, the picture is
/// still rendered but not compared.
pub fn snapshot<State>(harness: &mut egui_kittest::Harness<'_, State>, name: &str) {
    // Empty counts as unset: CI sets it to nothing on the other runners.
    if std::env::var_os(SKIP_SNAPSHOTS).is_some_and(|value| !value.is_empty()) {
        harness.render().expect("the snapshot's picture");
        eprintln!("SKIPPED: comparing snapshot {name} ({SKIP_SNAPSHOTS} is set)");
        return;
    }
    harness.snapshot(name);
}

/// What a GPU test should do after `copcat::render` failed with `error`:
/// returns normally (so the test can return early and pass as skipped) if
/// there's no GPU adapter and none is required, else panics.
pub fn skip_or_fail_without_gpu(error: &str) {
    let no_adapter = error.starts_with("couldn't find a GPU");
    if no_adapter && std::env::var_os(REQUIRE_GPU).is_none() {
        eprintln!(
            "SKIPPED: no GPU adapter ({error}). Install a software rasterizer \
             (lavapipe, WARP) or set {REQUIRE_GPU}=1 to make this a failure."
        );
        return;
    }
    panic!("render failed: {error}");
}

/// An 8-bit RGB image.
#[derive(Clone)]
pub struct Rgb {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<[u8; 3]>,
}

impl Rgb {
    pub fn at(&self, x: u32, y: u32) -> [u8; 3] {
        self.pixels[(y * self.width + x) as usize]
    }
}

pub fn read_png(path: &Path) -> Rgb {
    let file = File::open(path).unwrap_or_else(|e| panic!("open {}: {e}", path.display()));
    let mut decoder = png::Decoder::new(std::io::BufReader::new(file));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().unwrap();
    let mut buffer = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut buffer).unwrap();
    let channels = info.color_type.samples();
    let pixels = buffer[..info.buffer_size()]
        .chunks_exact(channels)
        .map(|p| match channels {
            1 | 2 => [p[0]; 3],
            _ => [p[0], p[1], p[2]],
        })
        .collect();
    Rgb {
        width: info.width,
        height: info.height,
        pixels,
    }
}

/// Masks `rect` in the next snapshot, only the part above the status bar
/// (its "points drawn" label). A settings row scrolled out of the panel
/// still has a rect, and a mask over it would land on the status bar.
pub fn mask_shown<State>(harness: &mut egui_kittest::Harness<'_, State>, rect: eframe::egui::Rect) {
    use egui_kittest::kittest::Queryable;
    let status_top = harness
        .query_all_by_role(eframe::egui::accesskit::Role::Label)
        .filter(|node| {
            node.value()
                .is_some_and(|text| text.ends_with("points drawn"))
        })
        .map(|node| node.rect().top())
        .next();
    let shown = match status_top {
        Some(top) => rect.intersect(eframe::egui::Rect::everything_above(top)),
        None => rect,
    };
    if shown.is_positive() {
        harness.mask(shown);
    }
}

/// The header of the settings panel's section (or the group in one) titled
/// `title`, and whether it's open. None if it isn't there.
pub fn section_header<State>(
    harness: &egui_kittest::Harness<'_, State>,
    title: &str,
) -> Option<bool> {
    use egui_kittest::kittest::{NodeT, Queryable};
    harness
        .query_all_by_label(title)
        .find_map(|node| node.accesskit_node().data().is_expanded())
}

/// Opens the settings panel's section (or the group in one) titled `title`
/// if it's closed, scrolled into view first, and lets the UI settle.
pub fn open_section<State>(harness: &mut egui_kittest::Harness<'_, State>, title: &str) {
    let open = section_header(harness, title).unwrap_or_else(|| panic!("no section {title}"));
    if open {
        return;
    }
    fn header<'h, State>(
        harness: &'h egui_kittest::Harness<'_, State>,
        title: &'h str,
    ) -> egui_kittest::Node<'h> {
        use egui_kittest::kittest::{NodeT, Queryable};
        harness
            .query_all_by_label(title)
            .find(|node| node.accesskit_node().data().is_expanded().is_some())
            .unwrap()
    }
    header(harness, title).scroll_to_me();
    harness.run_ok();
    header(harness, title).click();
    harness.run_ok();
    assert_eq!(
        section_header(harness, title),
        Some(true),
        "{title} should open"
    );
}

pub fn write_png(path: &Path, image: &Rgb) {
    let file = File::create(path).unwrap();
    let mut encoder = png::Encoder::new(BufWriter::new(file), image.width, image.height);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().unwrap();
    writer
        .write_image_data(image.pixels.as_flattened())
        .unwrap();
}
