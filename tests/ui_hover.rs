//! The point under the pointer in the real viewer, driven by egui_kittest:
//! from above, resting the pointer on the fixture's building shows its
//! roof point's card (class, coordinates, colour); with buildings hidden the
//! same spot shows the ground under the roof; past the cloud's edge there's
//! no card; and Toggle point info on hover turns the cards off and on.
//!
//! Needs a GPU adapter, real or software; without one the test prints
//! SKIPPED and passes, unless `COPCAT_REQUIRE_GPU` is set.

mod common;

use std::sync::mpsc;
use std::time::{Duration, Instant};

use eframe::egui::{self, Key, Modifiers, accesskit::Role};
use eframe::egui_wgpu::wgpu;
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};

/// Only stops a hang: loading the fixture, or picking a point, normally
/// takes well under a second.
const TIMEOUT: Duration = Duration::from_secs(60);

/// The fixture's bounds, which the top view is framed on.
const BOUNDS_MIN: [f64; 3] = [500_000.0, 5_400_000.0, 100.0];
const BOUNDS_MAX: [f64; 3] = [500_100.0, 5_400_060.0, 125.0];
/// On the building's roof, over the ground under it (see
/// `tests/data/README.md`: `under_roof`).
const UNDER_ROOF: (f64, f64) = (500_026.0, 5_400_040.0);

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

/// The hover card's text, if one is showing: the label naming a class.
fn card(harness: &Harness<'_, impl eframe::App>) -> Option<String> {
    harness
        .query_all_by_role(Role::Label)
        .filter_map(|node| node.value())
        .find(|text| text.contains("\nE 5000") && text.contains("\nN 54000"))
}

/// Steps until `done`, blocking on the viewer's repaint requests in
/// between (the loader's, and the renderer's while a pick is on the GPU).
/// `woken` gets one message per request.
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
/// bounds, north up. (As in `ui_survey_points.rs`.)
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

/// The checkbox showing or hiding the class labelled `name` ("6 Building").
fn class_checkbox<'h>(
    harness: &'h Harness<'_, impl eframe::App>,
    name: &str,
) -> egui_kittest::Node<'h> {
    harness
        .query_all_by_role(Role::CheckBox)
        .find(|node| {
            node.accesskit_node()
                .label()
                .is_some_and(|label| label.ends_with(name))
        })
        .unwrap_or_else(|| panic!("no checkbox for class {name}"))
}

/// The easting and northing on a card.
fn card_position(card: &str) -> (f64, f64) {
    let value = |prefix: &str| {
        card.lines()
            .find_map(|line| line.strip_prefix(prefix))
            .and_then(|value| value.parse::<f64>().ok())
            .unwrap_or_else(|| panic!("no {prefix} in {card:?}"))
    };
    (value("E "), value("N "))
}

#[test]
fn resting_on_a_point_should_show_its_card() {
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

    // On the roof: a building point, near where the pointer is, in colour.
    let view = harness.get_by_label("3D view").rect();
    harness.hover_at(top_view_screen(view, UNDER_ROOF));
    step_until(&mut harness, &woken, "the roof's card", |h| {
        card(h).is_some()
    });
    let roof = card(&harness).unwrap();
    assert!(roof.starts_with("Building (6)\n"), "{roof:?}");
    assert!(roof.contains("\nRGB "), "the fixture has colour: {roof:?}");
    let (east, north) = card_position(&roof);
    // The view is about 0.9 m a pixel, and the fixture's points are drawn a
    // few pixels across.
    assert!((east - UNDER_ROOF.0).abs() < 4.0, "{roof:?}");
    assert!((north - UNDER_ROOF.1).abs() < 4.0, "{roof:?}");

    // Hiding buildings (colouring by class, unticking Building) shows the
    // ground under the roof there.
    run_command(&mut harness, "colour by classification");
    let building = class_checkbox(&harness, "6 Building");
    building.scroll_to_me();
    harness.run_ok();
    class_checkbox(&harness, "6 Building").click();
    harness.run_ok();
    harness.hover_at(top_view_screen(view, UNDER_ROOF));
    step_until(&mut harness, &woken, "the ground's card", |h| {
        card(h).is_some_and(|card| card.starts_with("Ground (2)\n"))
    });

    // Past the cloud's south-west corner: no point, no card.
    harness.hover_at(top_view_screen(view, (499_990.0, 5_399_990.0)));
    step_until(&mut harness, &woken, "the card to go", |h| {
        card(h).is_none()
    });

    // Turned off, resting there again shows nothing.
    run_command(&mut harness, "point info on hover");
    harness.hover_at(top_view_screen(view, UNDER_ROOF));
    // The view asks for frames until its pick is back, so once it stops
    // asking the spot has been picked again.
    harness.run_ok();
    assert_eq!(card(&harness), None);
    // Turned on again, the ground's card is back (buildings are hidden).
    run_command(&mut harness, "point info on hover");
    harness.hover_at(top_view_screen(view, UNDER_ROOF));
    step_until(&mut harness, &woken, "the card to come back", |h| {
        card(h).is_some_and(|card| card.starts_with("Ground (2)\n"))
    });
}
