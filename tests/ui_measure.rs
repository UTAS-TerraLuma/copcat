//! The measure tool in the real viewer, driven by egui_kittest: from above,
//! M picks it up, a click on open ground and one on the fixture's building
//! roof measure the roof's height above that ground (the readout's ΔZ, then
//! the Measurements section's), Enter finishes it, Backspace takes back the
//! next one's last point, Esc puts the tool down, and Clear measurements
//! removes them all.
//!
//! Needs a GPU adapter, real or software; without one the test prints
//! SKIPPED and passes, unless `COPCAT_REQUIRE_GPU` is set.

mod common;

use std::sync::mpsc;
use std::time::{Duration, Instant};

use eframe::egui::{self, Key, Modifiers, accesskit::Role, accesskit::Toggled};
use eframe::egui_wgpu::wgpu;
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};

/// Only stops a hang: loading the fixture, or picking a point, normally
/// takes well under a second.
const TIMEOUT: Duration = Duration::from_secs(60);

/// The fixture's bounds, which the top view is framed on.
const BOUNDS_MIN: [f64; 3] = [500_000.0, 5_400_000.0, 100.0];
const BOUNDS_MAX: [f64; 3] = [500_100.0, 5_400_060.0, 125.0];
/// Open ground, clear of the building, its hedge and the trees.
const GROUND: (f64, f64) = (500_045.0, 5_400_025.0);
const OTHER_GROUND: (f64, f64) = (500_060.0, 5_400_032.0);
/// The middle of the building's flat roof.
const ROOF: (f64, f64) = (500_021.0, 5_400_044.0);
/// The roof's height: 9 m above the ground at the building's south-west
/// corner, (12, 38) m from the fixture's, stored to the centimetre (see
/// `tests/data/generate_fixture.py`).
const ROOF_Z: f64 = 110.11;

/// The ground's height at `(east, north)`, as `generate_fixture.py` makes it.
fn ground_z(east: f64, north: f64) -> f64 {
    let (x, y) = (east - BOUNDS_MIN[0], north - BOUNDS_MIN[1]);
    100.0 + 4.0 * x / 100.0 + y / 60.0
}

fn has_adapter() -> bool {
    let instance =
        wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
    !pollster::block_on(instance.enumerate_adapters(wgpu::Backends::all())).is_empty()
}

fn press(harness: &mut Harness<'_, impl eframe::App>, modifiers: Modifiers, key: Key) {
    harness.key_press_modifiers(modifiers, key);
    harness.run_ok();
}

/// Runs the palette command found by typing `query`.
fn run_command(harness: &mut Harness<'_, impl eframe::App>, query: &str) {
    press(harness, Modifiers::COMMAND, Key::P);
    harness.event(egui::Event::Text(query.to_owned()));
    harness.run_ok();
    press(harness, Modifiers::NONE, Key::Enter);
}

/// The text of the label after the one reading `name`.
fn text_after(harness: &Harness<'_, impl eframe::App>, name: &str) -> Option<String> {
    let labels: Vec<_> = harness.query_all_by_role(Role::Label).collect();
    let at = labels
        .iter()
        .position(|node| node.value().as_deref() == Some(name))?;
    labels.get(at + 1)?.value()
}

/// Every label's text.
fn labels(harness: &Harness<'_, impl eframe::App>) -> Vec<String> {
    harness
        .query_all_by_role(Role::Label)
        .filter_map(|node| node.value())
        .collect()
}

/// The measure readout beside the pointer, if it shows `what` (its first
/// line, or a line of it).
fn readout(harness: &Harness<'_, impl eframe::App>, what: &str) -> Option<String> {
    labels(harness)
        .into_iter()
        .find(|text| text.contains('\n') && text.lines().any(|line| line.starts_with(what)))
}

/// The number on the line of `text` starting `prefix`, before its unit.
fn value(text: &str, prefix: &str) -> f64 {
    text.lines()
        .find_map(|line| line.strip_prefix(prefix))
        .and_then(|rest| rest.trim_end_matches(" m").parse::<f64>().ok())
        .unwrap_or_else(|| panic!("no {prefix} in {text:?}"))
}

/// Steps until `done`, blocking on the viewer's repaint requests in
/// between (the loader's, and the renderer's while a pick is on the GPU).
fn step_until<App: eframe::App>(
    harness: &mut Harness<'_, App>,
    woken: &mpsc::Receiver<()>,
    what: &str,
    mut done: impl FnMut(&mut Harness<'_, App>) -> bool,
) {
    let started = Instant::now();
    loop {
        harness.step();
        if done(harness) {
            return;
        }
        let left = TIMEOUT.saturating_sub(started.elapsed());
        assert!(!left.is_zero(), "timed out waiting for {what}");
        let _ = woken.recv_timeout(left);
    }
}

/// Whether every node the views want is drawn, as the Diagnostics section
/// says (opening it if it isn't yet).
fn loaded(harness: &mut Harness<'_, impl eframe::App>) -> bool {
    if text_after(harness, "Nodes drawn").is_none()
        && let Some(header) = harness.query_by_label("Diagnostics")
    {
        header.scroll_to_me();
        harness.step();
        harness.get_by_label("Diagnostics").click();
        harness.step();
    }
    let (Some(drawn), Some(requested)) = (
        text_after(harness, "Nodes drawn"),
        text_after(harness, "Requested"),
    ) else {
        return false;
    };
    let mut numbers = drawn
        .split_whitespace()
        .filter_map(|w| w.parse::<u32>().ok());
    let all_drawn =
        matches!((numbers.next(), numbers.next()), (Some(d), Some(s)) if d == s && s > 0);
    all_drawn && requested.ends_with("(0 downloading)")
}

/// Where a point in file coordinates is in the 3D view `view`, looking
/// straight down at the fixture as the Top view frames it: centred on the
/// bounds, north up. (As in `ui_hover.rs`.)
fn top_view_screen(view: egui::Rect, (east, north): (f64, f64)) -> egui::Pos2 {
    let size: Vec<f64> = (0..3).map(|i| BOUNDS_MAX[i] - BOUNDS_MIN[i]).collect();
    let radius = 0.5 * (size[0] * size[0] + size[1] * size[1] + size[2] * size[2]).sqrt();
    let half_fov = 22.5_f64.to_radians();
    let half_height = radius / half_fov.sin() * half_fov.tan();
    let px_per_metre = f64::from(view.height()) / (2.0 * half_height);
    let centre = view.center();
    let dx = (east - (BOUNDS_MIN[0] + BOUNDS_MAX[0]) / 2.0) * px_per_metre;
    let dy = (north - (BOUNDS_MIN[1] + BOUNDS_MAX[1]) / 2.0) * px_per_metre;
    egui::pos2(centre.x + dx as f32, centre.y - dy as f32)
}

/// Rests the pointer at `pos` until the readout shows `what`, and the pick
/// under it has settled (its point's values read back). Returns the readout.
fn rest_on<App: eframe::App>(
    harness: &mut Harness<'_, App>,
    woken: &mpsc::Receiver<()>,
    pos: egui::Pos2,
    what: &str,
    mut ready: impl FnMut(&str) -> bool,
) -> String {
    harness.hover_at(pos);
    step_until(harness, woken, what, |h| {
        readout(h, what).is_some_and(|text| ready(&text))
    });
    // The view asks for frames until its pick is back.
    harness.run_ok();
    readout(harness, what).unwrap_or_else(|| panic!("the readout no longer shows {what}"))
}

/// A left click at `pos` that doesn't move: a point, not a drag.
fn click_at(harness: &mut Harness<'_, impl eframe::App>, pos: egui::Pos2) {
    for pressed in [true, false] {
        harness.event(egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        });
        harness.step();
    }
    harness.run_ok();
}

fn measuring(harness: &Harness<'_, impl eframe::App>) -> bool {
    harness.get_by_label("Measure").accesskit_node().toggled() == Some(Toggled::True)
}

fn listed(harness: &Harness<'_, impl eframe::App>) -> Vec<String> {
    labels(harness)
        .into_iter()
        .filter(|text| text.starts_with("Measurement ") && !text.contains('\n'))
        .collect()
}

#[test]
fn measuring_from_the_ground_to_the_roof_should_give_its_height() {
    if !has_adapter() {
        common::skip_or_fail_without_gpu("couldn't find a GPU: no wgpu adapters");
        return;
    }
    let fixture = common::fixture().to_str().unwrap().to_owned();
    let (wake, woken) = mpsc::channel();
    let mut harness = Harness::builder()
        .with_size(egui::vec2(1100.0, 800.0))
        .with_pixels_per_point(1.0)
        .wgpu()
        .build_eframe(|cc| {
            cc.egui_ctx.set_request_repaint_callback(move |_| {
                let _ = wake.send(());
            });
            copcat::viewer_app(cc, Some(fixture), copcat::HeightSettings::default())
                .expect("the viewer needs the wgpu renderer")
        });
    step_until(&mut harness, &woken, "the fixture to load", loaded);
    press(&mut harness, Modifiers::NONE, Key::Num7);
    step_until(&mut harness, &woken, "the top view to load", loaded);
    assert!(!measuring(&harness));
    press(&mut harness, Modifiers::NONE, Key::M);
    assert!(measuring(&harness), "M picks up the measure tool");

    // On open ground: the point snapped to is on the ground there.
    let view = harness.get_by_label("3D view").rect();
    let ground_at = top_view_screen(view, GROUND);
    let ground = rest_on(&mut harness, &woken, ground_at, "Point", |_| true);
    let (east, north, height) = (
        value(&ground, "E "),
        value(&ground, "N "),
        value(&ground, "H "),
    );
    assert!((east - GROUND.0).abs() < 4.0, "{ground:?}");
    assert!((north - GROUND.1).abs() < 4.0, "{ground:?}");
    assert!((height - ground_z(east, north)).abs() < 0.01, "{ground:?}");
    // The hover card stays out of the way.
    assert!(
        !labels(&harness)
            .iter()
            .any(|text| text.starts_with("Ground (2)"))
    );
    click_at(&mut harness, ground_at);

    // Over the roof, the line from the ground to the roof point under the
    // pointer rises by the roof's height above that ground. (Until the
    // roof's pick is back, the line ends on the ground's level.)
    let roof_at = top_view_screen(view, ROOF);
    let rising = rest_on(&mut harness, &woken, roof_at, "ΔZ", |text| {
        value(text, "ΔZ ") > 5.0
    });
    let dz = value(&rising, "ΔZ ");
    let expected = ROOF_Z - height;
    assert!(
        (dz - expected).abs() < 0.002,
        "ΔZ {dz}, not {expected}: {rising:?}"
    );
    let horizontal = value(&rising, "Horizontal ");
    let across = ((east - ROOF.0).powi(2) + (north - ROOF.1).powi(2)).sqrt();
    assert!((horizontal - across).abs() < 4.0, "{rising:?}");
    // Over 10 m, both are given to the centimetre.
    let distance = value(&rising, "Distance ");
    assert!((distance - horizontal.hypot(dz)).abs() < 0.01, "{rising:?}");
    click_at(&mut harness, roof_at);
    press(&mut harness, Modifiers::NONE, Key::Enter);

    // Listed, with the same height.
    assert_eq!(listed(&harness), ["Measurement 1"]);
    let detail = labels(&harness)
        .into_iter()
        .find(|text| text.starts_with("Horizontal ") && text.contains(" · ΔZ "))
        .expect("the measurement's details");
    assert!(
        detail.contains(&format!("ΔZ +{dz:.3} m")),
        "{detail:?}, not ΔZ +{dz:.3} m"
    );

    // A second measurement, from other ground to the roof, then Backspace
    // takes back its roof point: it's no longer listed.
    let other_at = top_view_screen(view, OTHER_GROUND);
    rest_on(&mut harness, &woken, other_at, "Point", |_| true);
    click_at(&mut harness, other_at);
    rest_on(&mut harness, &woken, roof_at, "ΔZ", |text| {
        value(text, "ΔZ ") > 5.0
    });
    click_at(&mut harness, roof_at);
    assert_eq!(listed(&harness), ["Measurement 1", "Measurement 2"]);
    press(&mut harness, Modifiers::NONE, Key::Backspace);
    assert_eq!(listed(&harness), ["Measurement 1"]);

    // Esc puts the tool down, keeping the first measurement.
    press(&mut harness, Modifiers::NONE, Key::Escape);
    assert!(!measuring(&harness), "Esc puts the tool down");
    assert_eq!(listed(&harness), ["Measurement 1"]);

    run_command(&mut harness, "clear measurements");
    assert!(listed(&harness).is_empty(), "{:?}", listed(&harness));
}
