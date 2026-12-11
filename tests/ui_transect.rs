//! Profile lines in a transect, in the real viewer driven by egui_kittest:
//! open the fixture with `dsm-cog.tif`, draw a line subcloud west to east
//! across the building, and check the DSM's profile along it against the
//! plane its heights are (see `tests/data/README.md`), with a gap over the
//! building's nodata; then that hovering the line reads it, and that the
//! command, the Profile line checkbox and hiding the raster each take the
//! line away.
//!
//! Needs a GPU adapter, real or software; without one the test prints
//! SKIPPED and passes, unless `COPCAT_REQUIRE_GPU` is set.

mod common;

use std::sync::mpsc;
use std::time::{Duration, Instant};

use copcat::{ProfileReport, ViewerProbe};
use eframe::egui;
use eframe::egui_wgpu::wgpu;
use egui::accesskit::{Role, Toggled};
use egui::{Key, Modifiers};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};

/// Only stops a hang: opening the fixture and the raster and sampling the
/// profile normally takes well under a second.
const LOAD_TIMEOUT: Duration = Duration::from_secs(60);

const RASTER: &str = "dsm-cog.tif";
const ONE_FIXTURE_DRAWN: &str = "7.7 k points drawn";
/// The first height raster's line colour, `transect::PROFILE_COLORS[0]`.
const LINE_COLOR: [u8; 3] = [0xCC, 0x79, 0xA7];

const X0: f64 = 500_000.0;
const Y0: f64 = 5_400_000.0;
/// The fixture's bounds, which the top view is framed on.
const BOUNDS_MIN: [f64; 3] = [500_000.0, 5_400_000.0, 100.0];
const BOUNDS_MAX: [f64; 3] = [500_100.0, 5_400_060.0, 125.0];
/// The building's footprint, nodata in the DSM, from the south-west corner.
const HOLE: [f64; 4] = [12.0, 38.0, 30.0, 50.0];
/// The line drawn, metres from the south-west corner: west to east across
/// the building.
const A: (f64, f64) = (5.0, 44.0);
const B: (f64, f64) = (95.0, 44.0);

/// generate_fixture.py's ground plane, metres from the south-west corner,
/// which the DSM's pixels sample.
fn ground_z(x: f64, y: f64) -> f64 {
    100.0 + 4.0 * x / 100.0 + y / 60.0
}

fn has_adapter() -> bool {
    let instance =
        wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
    !pollster::block_on(instance.enumerate_adapters(wgpu::Backends::all())).is_empty()
}

fn by_role_and_label<'h>(
    harness: &'h Harness<'_, impl eframe::App>,
    role: Role,
    label: &'h str,
) -> Option<egui_kittest::Node<'h>> {
    harness
        .query_all_by_label(label)
        .find(|node| node.accesskit_node().role() == role)
}

fn ticked(harness: &Harness<'_, impl eframe::App>, label: &str) -> Option<bool> {
    by_role_and_label(harness, Role::CheckBox, label)
        .map(|node| node.accesskit_node().toggled() == Some(Toggled::True))
}

/// The status bar's "… points drawn".
fn points_drawn(harness: &Harness<'_, impl eframe::App>) -> Option<String> {
    harness
        .query_all_by_role(Role::Label)
        .filter_map(|node| node.value())
        .find(|text| text.ends_with("points drawn"))
}

/// The label whose text starts with `prefix`.
fn label_starting(harness: &Harness<'_, impl eframe::App>, prefix: &str) -> Option<String> {
    harness
        .query_all_by_role(Role::Label)
        .filter_map(|node| node.value())
        .find(|text| text.starts_with(prefix))
}

/// Whether the legend over the 3D view names the raster.
fn legend_shown(harness: &Harness<'_, impl eframe::App>) -> bool {
    let view = harness.get_by_label("3D view").rect();
    harness
        .query_all_by_role(Role::Label)
        .any(|node| node.value().as_deref() == Some(RASTER) && view.contains_rect(node.rect()))
}

fn click(harness: &mut Harness<'_, impl eframe::App>, role: Role, label: &str) {
    by_role_and_label(harness, role, label)
        .unwrap_or_else(|| panic!("no {role:?} {label}"))
        .scroll_to_me();
    harness.run_ok();
    by_role_and_label(harness, role, label)
        .unwrap_or_else(|| panic!("no {role:?} {label}"))
        .click();
    harness.run_ok();
}

fn press(harness: &mut Harness<'_, impl eframe::App>, modifiers: Modifiers, key: Key) {
    harness.key_press_modifiers(modifiers, key);
    harness.run_ok();
}

/// Runs the command palette's command `name`.
fn run_command(harness: &mut Harness<'_, impl eframe::App>, name: &str) {
    press(harness, Modifiers::COMMAND, Key::P);
    harness.event(egui::Event::Text(name.to_owned()));
    harness.run_ok();
    press(harness, Modifiers::NONE, Key::Enter);
}

/// Where the 3D view's pixels are the line's colour, give or take a little.
fn line_pixels(harness: &mut Harness<'_, impl eframe::App>) -> Vec<egui::Pos2> {
    let view = harness.get_by_label("3D view").rect();
    let image = harness.render().expect("a frame");
    let mut found = Vec::new();
    for y in view.top() as u32..view.bottom() as u32 {
        for x in view.left() as u32..view.right() as u32 {
            let [r, g, b, _] = image.get_pixel(x, y).0;
            let near = [r, g, b]
                .iter()
                .zip(LINE_COLOR)
                .all(|(a, b)| a.abs_diff(b) <= 12);
            if near {
                found.push(egui::pos2(x as f32 + 0.5, y as f32 + 0.5));
            }
        }
    }
    found
}

/// Steps until `done` holds, blocking on the loaders' repaint requests in
/// between; `what` says what didn't happen if it never does.
fn wait_for<App: eframe::App>(
    harness: &mut Harness<'_, App>,
    woken: &mpsc::Receiver<()>,
    what: &str,
    mut done: impl FnMut(&mut Harness<'_, App>) -> bool,
) {
    let started = Instant::now();
    loop {
        harness.step();
        if done(harness) {
            break;
        }
        let left = LOAD_TIMEOUT.saturating_sub(started.elapsed());
        assert!(!left.is_zero(), "{what}");
        let _ = woken.recv_timeout(left);
    }
    harness.run_ok();
}

/// Where a ground point (metres from the south-west corner) is in the 3D
/// view `view`, looking straight down at the fixture as the Top view frames
/// it; as in `ui_subcloud.rs`.
fn top_view_screen(view: egui::Rect, (x, y): (f64, f64)) -> egui::Pos2 {
    let size: Vec<f64> = (0..3).map(|i| BOUNDS_MAX[i] - BOUNDS_MIN[i]).collect();
    let radius = 0.5 * (size[0] * size[0] + size[1] * size[1] + size[2] * size[2]).sqrt();
    let half_fov = 22.5_f64.to_radians();
    let half_height = radius / half_fov.sin() * half_fov.tan();
    let px_per_metre = f64::from(view.height()) / (2.0 * half_height);
    let centre = view.center();
    let dx = (X0 + x - (BOUNDS_MIN[0] + BOUNDS_MAX[0]) / 2.0) * px_per_metre;
    let dy = (Y0 + y - (BOUNDS_MIN[1] + BOUNDS_MAX[1]) / 2.0) * px_per_metre;
    egui::pos2(centre.x + dx as f32, centre.y - dy as f32)
}

/// Checks the DSM's profile along the line drawn: every point on the plane
/// (except within half a pixel of the hole, where it comes from one side),
/// none over the hole, a step of at most the DSM's 1 m pixel, and points at
/// several distances along the line.
fn check_profile(profile: &ProfileReport) {
    assert_eq!(profile.name, RASTER);
    assert_eq!(profile.runs.len(), 2, "one gap, over the building");
    let points: Vec<(f64, [f64; 3])> = profile.runs.iter().flatten().copied().collect();
    let (_, a) = points[0];
    assert_eq!(points[0].0, 0.0, "the first point is A");
    for &(distance, [x, y, z]) in &points {
        let (x, y) = (x - X0, y - Y0);
        let along = (x - (a[0] - X0)).hypot(y - (a[1] - Y0));
        assert!(
            (along - distance).abs() < 1e-6,
            "{distance} m along is {along} m from A"
        );
        let in_hole_rows = y > HOLE[1] && y < HOLE[3];
        // Nodata pixels' centres run from 12.5 to 29.5 m.
        assert!(
            !(in_hole_rows && x > HOLE[0] + 0.5 && x < HOLE[2] - 0.5),
            "a height over the building's nodata at ({x}, {y})"
        );
        // Within a pixel of the hole the height is the pixels' beside it.
        if in_hole_rows && [HOLE[0], HOLE[2]].iter().any(|e| (x - e).abs() <= 1.0) {
            continue;
        }
        assert!(
            (z - ground_z(x, y)).abs() < 1e-3,
            "{distance} m along, ({x}, {y}): {z} isn't {}",
            ground_z(x, y)
        );
    }
    for run in &profile.runs {
        for pair in run.windows(2) {
            let step = pair[1].0 - pair[0].0;
            assert!(step > 0.0 && step <= 1.0 + 1e-9, "a {step} m step");
        }
    }
    let length = points.last().unwrap().0;
    assert!(
        (length - (B.0 - A.0)).abs() < 1.5,
        "the line is {length} m long"
    );
    for wanted in [2.0, 5.0, 30.0, 50.0, 80.0] {
        assert!(
            points.iter().any(|(d, _)| (d - wanted).abs() <= 0.5),
            "no point near {wanted} m along"
        );
    }
}

/// Pictures the window, masking what changes between runs: the sources'
/// absolute paths and the open time.
fn snapshot(harness: &mut Harness<'_, impl eframe::App>) {
    let paths = [
        common::fixture(),
        common::data_dir().join("raster").join(RASTER),
    ];
    let mut masks: Vec<egui::Rect> = paths
        .iter()
        .flat_map(|path| harness.query_all_by_value(path.to_str().unwrap()))
        .map(|node| node.rect())
        .collect();
    let labels: Vec<_> = harness.query_all_by_role(Role::Label).collect();
    if let Some(at) = labels
        .iter()
        .position(|node| node.value().as_deref() == Some("Open time"))
    {
        masks.push(labels[at + 1].rect());
    }
    drop(labels);
    for rect in masks {
        common::mask_shown(harness, rect);
    }
    common::snapshot(harness, "subcloud_transect_profile");
}

#[test]
fn a_dsms_profile_should_be_drawn_along_a_line_subcloud() {
    if !has_adapter() {
        common::skip_or_fail_without_gpu("couldn't find a GPU: no wgpu adapters");
        return;
    }
    let raster = common::data_dir().join("raster").join(RASTER);
    let sources = [raster, common::fixture()]
        .map(|path| path.to_str().unwrap().to_owned())
        .to_vec();
    let (wake, woken) = mpsc::channel();
    let mut harness = Harness::builder()
        .with_size(egui::vec2(1100.0, 640.0))
        .with_pixels_per_point(1.0)
        .wgpu()
        .build_eframe(|cc| {
            cc.egui_ctx.set_request_repaint_callback(move |_| {
                let _ = wake.send(());
            });
            copcat::viewer_app_opening(cc, sources, copcat::HeightSettings::default())
                .expect("the viewer needs the wgpu renderer")
        });
    wait_for(
        &mut harness,
        &woken,
        "the cloud and raster didn't open",
        |h| {
            points_drawn(h).as_deref() == Some(ONE_FIXTURE_DRAWN) && ticked(h, RASTER) == Some(true)
        },
    );
    assert_eq!(
        ticked(&harness, "Profile line"),
        Some(true),
        "on by default"
    );
    assert!(harness.state().transect_profiles().is_empty());

    // Draw a line west to east across the building, looking straight down.
    harness.key_press(Key::Num7);
    harness.run_ok();
    let view = harness.get_by_label("3D view").rect();
    harness.get_by_label("Line").click();
    harness.run_ok();
    let (from, to) = (top_view_screen(view, A), top_view_screen(view, B));
    harness.hover_at(from);
    harness.run_ok();
    harness.drag_at(from);
    harness.run_ok();
    for step in 1..=4 {
        harness.hover_at(from + (to - from) * (step as f32 / 4.0));
        harness.run_ok();
    }
    harness.drop_at(to);
    harness.run_ok();
    assert!(
        label_starting(&harness, "Length ").is_some(),
        "a line subcloud should be open"
    );

    // Sampled on the worker, the coarse overview first, then at 1 m.
    wait_for(&mut harness, &woken, "the profile wasn't sampled", |h| {
        h.state()
            .transect_profiles()
            .first()
            .is_some_and(|profile| profile.fine)
    });
    let profiles = harness.state().transect_profiles();
    assert_eq!(profiles.len(), 1, "{profiles:?}");
    check_profile(&profiles[0]);
    assert!(legend_shown(&harness), "the legend should name the raster");

    // Drawn over the points, in its colour; hovering it reads the distance
    // along the line and the height there.
    harness.remove_cursor();
    harness.run_ok();
    let drawn = line_pixels(&mut harness);
    assert!(
        drawn.len() > 100,
        "{} pixels of the line's colour",
        drawn.len()
    );
    let on_line = drawn[drawn.len() / 2];
    harness.hover_at(on_line);
    harness.run_ok();
    let card = label_starting(&harness, &format!("{RASTER}\n")).expect("the line's hover card");
    let numbers: Vec<f64> = card
        .lines()
        .skip(1)
        .filter_map(|line| line.split_whitespace().find_map(|w| w.parse().ok()))
        .collect();
    let [distance, height] = numbers[..] else {
        panic!("couldn't read {card:?}");
    };
    let (_, a) = profiles[0].runs[0][0];
    let direction = {
        let (_, b) = *profiles[0].runs.last().unwrap().last().unwrap();
        let length = (b[0] - a[0]).hypot(b[1] - a[1]);
        [(b[0] - a[0]) / length, (b[1] - a[1]) / length]
    };
    let (x, y) = (
        a[0] - X0 + direction[0] * distance,
        a[1] - Y0 + direction[1] * distance,
    );
    assert!(
        (height - ground_z(x, y)).abs() < 0.01,
        "the card says {height} m at {distance} m along, not {}",
        ground_z(x, y)
    );
    harness.remove_cursor();
    harness.run_ok();
    snapshot(&mut harness);

    // The command hides every profile line, and shows them again.
    run_command(&mut harness, "show or hide profile lines");
    assert_eq!(ticked(&harness, "Profile line"), Some(false));
    harness.run_ok();
    assert!(harness.state().transect_profiles().is_empty());
    assert!(!legend_shown(&harness));
    assert!(line_pixels(&mut harness).len() < drawn.len() / 10);
    run_command(&mut harness, "show or hide profile lines");
    assert_eq!(ticked(&harness, "Profile line"), Some(true));
    harness.run_ok();
    let profiles = harness.state().transect_profiles();
    assert_eq!(profiles.len(), 1);
    assert!(profiles[0].fine, "kept, not sampled again");
    check_profile(&profiles[0]);

    // So does the raster's own checkbox.
    click(&mut harness, Role::CheckBox, "Profile line");
    assert!(harness.state().transect_profiles().is_empty());
    click(&mut harness, Role::CheckBox, "Profile line");
    assert_eq!(harness.state().transect_profiles().len(), 1);

    // A hidden raster has no profile line.
    click(&mut harness, Role::CheckBox, RASTER);
    assert!(harness.state().transect_profiles().is_empty());
    assert!(!legend_shown(&harness));
    click(&mut harness, Role::CheckBox, RASTER);
    assert_eq!(harness.state().transect_profiles().len(), 1);

    // A circle has none.
    harness.get_by_label("Circle").click();
    harness.run_ok();
    assert!(harness.state().transect_profiles().is_empty());
}
