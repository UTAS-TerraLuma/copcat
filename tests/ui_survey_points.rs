//! Survey points over the fixture in the real viewer, driven by
//! egui_kittest: add `tests/data/survey_points.csv` from the command
//! palette, accept the import dialog's guessed columns, then use the points
//! panel's table: hide a point, zoom to one, and pick one by clicking its
//! marker in the 3D view. Then turn off Draw on top, and the building's
//! roof hides the marker under it.
//!
//! Needs a GPU adapter, real or software; without one the test prints
//! SKIPPED and passes, unless `COPCAT_REQUIRE_GPU` is set. Update the
//! snapshot with `UPDATE_SNAPSHOTS=1 cargo test --test ui_survey_points`.

mod common;

use std::sync::mpsc;
use std::time::{Duration, Instant};

use eframe::egui::{self, Key, Modifiers, accesskit::Role, accesskit::Toggled};
use eframe::egui_wgpu::wgpu;
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};

/// Only stops a hang: loading the fixture normally takes well under a second.
const LOAD_TIMEOUT: Duration = Duration::from_secs(60);

/// The fixture's bounds, which the top view is framed on.
const BOUNDS_MIN: [f64; 3] = [500_000.0, 5_400_000.0, 100.0];
const BOUNDS_MAX: [f64; 3] = [500_100.0, 5_400_060.0, 125.0];

/// The points in `survey_points.csv` that have a height, and the one
/// that doesn't.
const IDS: [&str; 7] = [
    "gcp_sw",
    "gcp_se",
    "gcp_ne",
    "roof",
    "tree_tip",
    "above_ground",
    "under_roof",
];
const NO_HEIGHT: &str = "no_fix";
/// Where some points are, in file coordinates: gcp_ne and gcp_sw on open
/// ground, under_roof on the ground under the building's roof.
const GCP_NE: (f64, f64) = (500_090.0, 5_400_050.0);
const GCP_SW: (f64, f64) = (500_010.0, 5_400_010.0);
const UNDER_ROOF: (f64, f64) = (500_026.0, 5_400_040.0);
/// The layer's colour, `survey_points::DEFAULT_COLOR`.
const LAYER_COLOR: [u8; 3] = [255, 40, 220];

fn has_adapter() -> bool {
    let instance =
        wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
    !pollster::block_on(instance.enumerate_adapters(wgpu::Backends::all())).is_empty()
}

fn press(harness: &mut Harness<'_, impl eframe::App>, modifiers: Modifiers, key: Key) {
    harness.key_press_modifiers(modifiers, key);
    harness.run_ok();
}

/// Types `text` into the field with the keyboard focus.
fn type_text(harness: &mut Harness<'_, impl eframe::App>, text: &str) {
    harness.event(egui::Event::Text(text.to_owned()));
    harness.run_ok();
}

/// Runs the palette command found by typing `query`.
fn run_command(harness: &mut Harness<'_, impl eframe::App>, query: &str) {
    press(harness, Modifiers::COMMAND, Key::P);
    type_text(harness, query);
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

/// The label whose text starts with `prefix`.
fn label_starting(harness: &Harness<'_, impl eframe::App>, prefix: &str) -> Option<String> {
    harness
        .query_all_by_role(Role::Label)
        .filter_map(|node| node.value())
        .find(|text| text.starts_with(prefix))
}

/// What the import dialog's drop-down labelled `label` shows.
fn combo_value(harness: &Harness<'_, impl eframe::App>, label: &str) -> Option<String> {
    harness
        .query_all_by_label(label)
        .find(|node| node.accesskit_node().role() == Role::ComboBox)?
        .value()
}

/// Whether the table's row for the point `id` is selected.
fn row_selected(harness: &Harness<'_, impl eframe::App>, id: &str) -> bool {
    // egui reports a selectable's state as toggled.
    harness.get_by_label(id).accesskit_node().toggled() == Some(Toggled::True)
}

/// Steps until every node the views want is drawn, blocking on the loader's
/// repaint requests in between. `woken` gets one message per request.
fn wait_until_loaded(harness: &mut Harness<'_, impl eframe::App>, woken: &mpsc::Receiver<()>) {
    let started = Instant::now();
    loop {
        harness.step();
        // The streaming numbers are in the Diagnostics section, which starts
        // collapsed: open it once the section is there.
        if text_after(harness, "Nodes drawn").is_none()
            && let Some(header) = harness.query_by_label("Diagnostics")
        {
            header.scroll_to_me();
            harness.step();
            harness.get_by_label("Diagnostics").click();
            harness.step();
        }
        let drawn = text_after(harness, "Nodes drawn");
        let requested = text_after(harness, "Requested");
        if let (Some(drawn), Some(requested)) = (&drawn, &requested) {
            let mut numbers = drawn
                .split_whitespace()
                .filter_map(|w| w.parse::<u32>().ok());
            let all_drawn =
                matches!((numbers.next(), numbers.next()), (Some(d), Some(s)) if d == s && s > 0);
            if all_drawn && requested.ends_with("(0 downloading)") {
                return;
            }
        }
        let left = LOAD_TIMEOUT.saturating_sub(started.elapsed());
        assert!(
            !left.is_zero(),
            "the fixture didn't finish loading: nodes drawn {drawn:?}, requested {requested:?}"
        );
        let _ = woken.recv_timeout(left);
    }
}

/// Where a point in file coordinates is in the 3D view `view`, looking
/// straight down at the fixture as the Top view frames it after Reset view:
/// centred on the bounds, `2 × half height` metres tall, north up.
fn top_view_screen(view: egui::Rect, (east, north): (f64, f64)) -> egui::Pos2 {
    let size: Vec<f64> = (0..3).map(|i| BOUNDS_MAX[i] - BOUNDS_MIN[i]).collect();
    // `OrbitCamera::frame_bounds`, then the orthographic view shows what
    // the 45° field of view did at the target.
    let radius = 0.5 * (size[0] * size[0] + size[1] * size[1] + size[2] * size[2]).sqrt();
    let half_fov = 22.5_f64.to_radians();
    let half_height = radius / half_fov.sin() * half_fov.tan();
    let px_per_metre = f64::from(view.height()) / (2.0 * half_height);
    let centre = view.center();
    let dx = (east - (BOUNDS_MIN[0] + BOUNDS_MAX[0]) / 2.0) * px_per_metre;
    let dy = (north - (BOUNDS_MIN[1] + BOUNDS_MAX[1]) / 2.0) * px_per_metre;
    egui::pos2(centre.x + dx as f32, centre.y - dy as f32)
}

/// A click at `at`: pressed and released without moving.
fn click_at(harness: &mut Harness<'_, impl eframe::App>, at: egui::Pos2) {
    harness.hover_at(at);
    harness.run_ok();
    harness.drag_at(at);
    harness.run_ok();
    harness.drop_at(at);
    harness.run_ok();
}

#[test]
fn survey_points_should_be_added_listed_zoomed_to_and_picked() {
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
    wait_until_loaded(&mut harness, &woken);
    // No points, no panel.
    assert!(harness.query_by_label("Survey points").is_none());

    // From the palette, which asks for the path in its own field.
    run_command(&mut harness, "points from path");
    assert!(harness.query_by_label("Add survey points").is_some());
    let csv = common::data_dir().join("survey_points.csv");
    type_text(&mut harness, csv.to_str().unwrap());
    press(&mut harness, Modifiers::NONE, Key::Enter);

    // The import dialog, with the columns guessed from their names: the
    // ellipsoid height, not the pole height.
    let guessed = [
        ("X / Easting", "easting"),
        ("Y / Northing", "northing"),
        ("Z / Height", "ellipsoid_height"),
        ("ID (optional)", "point_code"),
    ];
    for (label, column) in guessed {
        assert_eq!(
            combo_value(&harness, label).as_deref(),
            Some(column),
            "{label}"
        );
    }
    harness.get_by_role_and_label(Role::Button, "Add").click();
    harness.run_ok();
    assert!(
        harness
            .query_by_role_and_label(Role::Button, "Add")
            .is_none(),
        "the dialog should close"
    );

    // The panel counts the points with a height and the one without, and
    // a toast says so.
    assert!(harness.query_by_label("Survey points").is_some());
    assert_eq!(
        label_starting(&harness, "7 points").as_deref(),
        Some("7 points, 1 row skipped")
    );
    let toast = "Skipped 1 row of survey_points whose X, Y or Z isn't a number";
    assert!(harness.query_by_label(toast).is_some(), "a toast says so");

    // It lists every point with a height, once made tall enough to show
    // them all, by dragging its top edge (just below the 3D view) up.
    let view = harness.get_by_label("3D view").rect();
    let edge = egui::pos2(view.center().x, view.bottom() + 4.0);
    let raised = edge - egui::vec2(0.0, 80.0);
    harness.hover_at(edge);
    harness.run_ok();
    harness.drag_at(edge);
    harness.run_ok();
    harness.hover_at(raised);
    harness.run_ok();
    harness.drop_at(raised);
    harness.run_ok();
    for id in IDS {
        assert!(harness.query_by_label(id).is_some(), "no row for {id}");
    }
    assert!(harness.query_by_label(NO_HEIGHT).is_none());

    // Hide one.
    harness.get_by_label("Show tree_tip").click();
    harness.run_ok();
    assert_eq!(
        label_starting(&harness, "7 points").as_deref(),
        Some("7 points, 1 hidden, 1 row skipped")
    );

    // A click on a row selects it; Zoom to selects its point instead.
    harness.get_by_label("gcp_sw").click();
    harness.run_ok();
    assert!(row_selected(&harness, "gcp_sw"));
    harness.get_by_label("Zoom to roof").click();
    harness.run_ok();
    assert!(row_selected(&harness, "roof"));
    assert!(!row_selected(&harness, "gcp_sw"));

    // Zoom to aimed at the roof point: its marker is in the middle of the
    // view, where a click picks it.
    harness.get_by_label("gcp_sw").click();
    harness.run_ok();
    let view = harness.get_by_label("3D view").rect();
    click_at(&mut harness, view.center());
    assert!(
        row_selected(&harness, "roof"),
        "the marker in the middle of the view should be the roof's"
    );

    // Back to the whole fixture, from above, with labels on.
    run_command(&mut harness, "reset view");
    press(&mut harness, Modifiers::NONE, Key::Num7);
    harness.get_by_label("Show labels").click();
    harness.run_ok();

    // gcp_ne's marker is where the file says.
    let view = harness.get_by_label("3D view").rect();
    click_at(&mut harness, top_view_screen(view, GCP_NE));
    assert!(row_selected(&harness, "gcp_ne"));

    // The toast goes by itself after a few seconds of egui's clock, which
    // the steps so far may or may not have run: dismiss it if it's still
    // there, so the snapshot never has it.
    if let Some(dismiss) = harness.query_by_label("Dismiss") {
        dismiss.click();
        harness.run_ok();
    }
    assert!(harness.query_by_label(toast).is_none());

    wait_until_loaded(&mut harness, &woken);
    harness.run_ok();
    harness.remove_cursor();
    harness.run_ok();

    // Drawn on top, every marker shows, the one under the roof too.
    let under_roof = top_view_screen(view, UNDER_ROOF);
    let gcp_sw = top_view_screen(view, GCP_SW);
    assert!(shows_layer_color(&mut harness, under_roof));
    assert!(shows_layer_color(&mut harness, gcp_sw));
    masked_snapshot(&mut harness, "survey_points_over_fixture");

    // Not drawn on top, the roof hides the marker under it, but not those
    // on open ground.
    harness.get_by_label("Draw on top").click();
    harness.run_ok();
    harness.remove_cursor();
    harness.run_ok();
    assert!(!shows_layer_color(&mut harness, under_roof));
    assert!(shows_layer_color(&mut harness, gcp_sw));
    // A hidden marker can't be picked; one in sight can.
    click_at(&mut harness, under_roof);
    assert!(row_selected(&harness, "gcp_ne"), "under_roof is hidden");
    click_at(&mut harness, gcp_sw);
    assert!(row_selected(&harness, "gcp_sw"));
    harness.remove_cursor();
    harness.run_ok();
    masked_snapshot(&mut harness, "survey_points_under_cloud");
}

/// Whether the pixel at `at` (in points, at one pixel a point) is the
/// layer's colour.
fn shows_layer_color(harness: &mut Harness<'_, impl eframe::App>, at: egui::Pos2) -> bool {
    let image = harness.render().expect("the picture");
    let pixel = image.get_pixel(at.x as u32, at.y as u32).0;
    pixel[..3] == LAYER_COLOR
}

/// Compares a snapshot of the viewer, its run-to-run text masked.
fn masked_snapshot(harness: &mut Harness<'_, impl eframe::App>, name: &str) {
    // The open time and the fixture's absolute path change between runs.
    let mut masks: Vec<egui::Rect> = harness
        .query_all_by_value(common::fixture().to_str().unwrap())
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
    common::snapshot(harness, name);
}
