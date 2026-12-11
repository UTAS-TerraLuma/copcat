//! Filtering points in the real viewer, driven by egui_kittest: with
//! `tests/data/fixture-dims.copc.laz` open, Add filter in the Filters section
//! adds "Classification ≥ 0", which hides nothing; the filter's drop-downs and
//! number field then make it "Confidence > 0.6", which hides the trees, the hedge
//! and the eastern half of the ground, and removing it draws them again.
//! Changing a filter's dimension keeps its comparison and number, and Add
//! filter stops at four.
//!
//! Needs a GPU adapter, real or software; without one the test prints
//! SKIPPED and passes, unless `COPCAT_REQUIRE_GPU` is set. Update the
//! snapshot with `UPDATE_SNAPSHOTS=1 cargo test --test ui_filters`.

mod common;

use std::sync::mpsc;
use std::time::{Duration, Instant};

use eframe::egui::{self, Key, accesskit::Role};
use eframe::egui_wgpu::wgpu;
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};

/// Only stops a hang: loading the fixture normally takes well under a second.
const LOAD_TIMEOUT: Duration = Duration::from_secs(60);

fn has_adapter() -> bool {
    let instance =
        wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
    !pollster::block_on(instance.enumerate_adapters(wgpu::Backends::all())).is_empty()
}

/// The text of the label after the one reading `name`.
fn text_after(harness: &Harness<'_, impl eframe::App>, name: &str) -> Option<String> {
    let labels: Vec<_> = harness.query_all_by_role(Role::Label).collect();
    let at = labels
        .iter()
        .position(|node| node.value().as_deref() == Some(name))?;
    labels.get(at + 1)?.value()
}

/// The first node with `role` labelled `label`, if there is one.
fn find<'h>(
    harness: &'h Harness<'_, impl eframe::App>,
    role: Role,
    label: &'h str,
) -> Option<egui_kittest::Node<'h>> {
    harness
        .query_all_by_label(label)
        .find(|node| node.accesskit_node().role() == role)
}

/// The first node with `role` labelled `label`.
fn by_role_and_label<'h>(
    harness: &'h Harness<'_, impl eframe::App>,
    role: Role,
    label: &'h str,
) -> egui_kittest::Node<'h> {
    find(harness, role, label).unwrap_or_else(|| panic!("no {role:?} labelled {label}"))
}

/// Scrolls the node with `role` labelled `label` into view and clicks it.
fn click(harness: &mut Harness<'_, impl eframe::App>, role: Role, label: &str) {
    by_role_and_label(harness, role, label).scroll_to_me();
    harness.run_ok();
    by_role_and_label(harness, role, label).click();
    harness.run_ok();
}

/// Picks `option` from the drop-down labelled `label`.
fn choose(harness: &mut Harness<'_, impl eframe::App>, label: &str, option: &str) {
    click(harness, Role::ComboBox, label);
    click(harness, Role::Button, option);
}

/// What the drop-down labelled `label` shows.
fn chosen(harness: &Harness<'_, impl eframe::App>, label: &str) -> String {
    by_role_and_label(harness, Role::ComboBox, label)
        .value()
        .expect("a drop-down shows its choice")
}

/// The value of the number field labelled `label`.
fn field_value(harness: &Harness<'_, impl eframe::App>, label: &str) -> f64 {
    by_role_and_label(harness, Role::SpinButton, label)
        .accesskit_node()
        .numeric_value()
        .expect("a number field has a value")
}

/// Types `text` into the number field labelled `label`.
fn type_into(harness: &mut Harness<'_, impl eframe::App>, label: &str, text: &str) {
    click(harness, Role::SpinButton, label);
    let field = by_role_and_label(harness, Role::SpinButton, label);
    assert!(field.is_focused(), "clicking {label} should start typing");
    field.type_text(text);
    harness.run_ok();
    harness.key_press(Key::Enter);
    harness.run_ok();
}

/// Whether the Add filter button can be clicked.
fn can_add(harness: &Harness<'_, impl eframe::App>) -> bool {
    !by_role_and_label(harness, Role::Button, "Add filter")
        .accesskit_node()
        .is_disabled()
}

/// Steps until the cloud is open and its Rendering controls are showing.
fn wait_for_rendering(harness: &mut Harness<'_, impl eframe::App>, woken: &mpsc::Receiver<()>) {
    let started = Instant::now();
    loop {
        harness.step();
        if harness.query_by_label("Eye-dome lighting").is_some() {
            // Let the panel's layout settle so clicks land where widgets are.
            harness.run_ok();
            return;
        }
        let left = LOAD_TIMEOUT.saturating_sub(started.elapsed());
        assert!(!left.is_zero(), "the fixture didn't open");
        let _ = woken.recv_timeout(left);
    }
}

/// Steps until every node the view wants is drawn with the dimensions
/// filtered by, blocking on the loader's repaint requests in between.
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
                harness.run_ok();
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

/// The 3D view's pixels, row by row.
fn view_pixels(harness: &mut Harness<'_, impl eframe::App>) -> Vec<[u8; 4]> {
    let view = harness.get_by_label("3D view").rect();
    let image = harness.render().expect("a frame");
    let mut pixels = Vec::new();
    for y in view.top() as u32..view.bottom() as u32 {
        for x in view.left() as u32..view.right() as u32 {
            pixels.push(image.get_pixel(x, y).0);
        }
    }
    pixels
}

/// How many pixels differ between two pictures of the 3D view.
fn changed(before: &[[u8; 4]], after: &[[u8; 4]]) -> usize {
    assert_eq!(before.len(), after.len(), "the view changed size");
    before.iter().zip(after).filter(|(a, b)| a != b).count()
}

#[test]
fn filters_should_hide_the_points_that_fail_them_until_removed() {
    if !has_adapter() {
        common::skip_or_fail_without_gpu("couldn't find a GPU: no wgpu adapters");
        return;
    }
    let scratch = common::scratch_dir("ui_filters");
    // No settings files: the defaults, and never ~/.copcat.
    let locations = copcat::ConfigLocations {
        user_dir: Some(scratch.join("home").join(".copcat")),
        workspace: Some(scratch.join("project")),
    };
    let source = common::fixture_dims().to_str().unwrap().to_owned();
    let (wake, woken) = mpsc::channel();
    let mut harness = Harness::builder()
        .with_size(egui::vec2(960.0, 700.0))
        .with_pixels_per_point(1.0)
        .wgpu()
        .build_eframe(move |cc| {
            cc.egui_ctx.set_request_repaint_callback(move |_| {
                let _ = wake.send(());
            });
            copcat::viewer_app_with_settings(
                cc,
                Some(source),
                copcat::HeightSettings::default(),
                locations,
            )
            .expect("the viewer needs the wgpu renderer")
        });
    wait_for_rendering(&mut harness, &woken);
    wait_until_loaded(&mut harness, &woken);
    // From above, where hidden points leave the grid showing.
    harness.key_press(Key::Num7);
    harness.run_ok();
    harness.remove_cursor();
    harness.run_ok();
    let unfiltered = view_pixels(&mut harness);

    // No filters at first, only a way to add one.
    assert_eq!(common::section_header(&harness, "Filters"), Some(true));
    assert!(find(&harness, Role::ComboBox, "Filter 1").is_none());
    assert!(can_add(&harness));

    // A new filter tests the classification and hides nothing.
    click(&mut harness, Role::Button, "Add filter");
    assert_eq!(chosen(&harness, "Filter 1"), "Classification");
    assert_eq!(chosen(&harness, "Filter 1 comparison"), "≥");
    assert_eq!(field_value(&harness, "Filter 1 value"), 0.0);
    wait_until_loaded(&mut harness, &woken);
    harness.remove_cursor();
    harness.run_ok();
    assert_eq!(
        changed(&unfiltered, &view_pixels(&mut harness)),
        0,
        "Classification ≥ 0 should hide nothing"
    );

    // The drop-down lists classification, then what the file can be
    // coloured by.
    click(&mut harness, Role::ComboBox, "Filter 1");
    for name in ["Classification", "Intensity", "Scan angle", "Confidence"] {
        assert!(
            find(&harness, Role::Button, name).is_some(),
            "no {name} to filter by"
        );
    }
    harness.key_press(Key::Escape);
    harness.run_ok();

    // Confidence > 0.6: the trees (0.1–0.3), the hedge (0.5) and the
    // eastern ground go.
    choose(&mut harness, "Filter 1", "Confidence");
    choose(&mut harness, "Filter 1 comparison", ">");
    type_into(&mut harness, "Filter 1 value", "0.6");
    assert_eq!(chosen(&harness, "Filter 1 comparison"), ">");
    assert_eq!(field_value(&harness, "Filter 1 value"), 0.6);

    // Another dimension keeps the comparison and the number.
    choose(&mut harness, "Filter 1", "Classification");
    assert_eq!(chosen(&harness, "Filter 1"), "Classification");
    assert_eq!(chosen(&harness, "Filter 1 comparison"), ">");
    assert_eq!(field_value(&harness, "Filter 1 value"), 0.6);
    choose(&mut harness, "Filter 1", "Confidence");
    assert_eq!(chosen(&harness, "Filter 1"), "Confidence");
    assert_eq!(field_value(&harness, "Filter 1 value"), 0.6);

    wait_until_loaded(&mut harness, &woken);
    harness.remove_cursor();
    harness.run_ok();
    let filtered = view_pixels(&mut harness);
    let hidden = changed(&unfiltered, &filtered);
    eprintln!(
        "pixels changed by Confidence > 0.6: {hidden} of {}",
        filtered.len()
    );
    assert!(
        hidden > filtered.len() / 20,
        "Confidence > 0.6 should hide much of the cloud, but only {hidden} of {} pixels changed",
        filtered.len()
    );
    // The open time and the fixture's absolute path change between runs.
    let mut masks: Vec<egui::Rect> = harness
        .query_all_by_value(common::fixture_dims().to_str().unwrap())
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
    // The filter's rows, scrolled into view for the picture.
    by_role_and_label(&harness, Role::ComboBox, "Filter 1").scroll_to_me();
    harness.run_ok();
    harness.remove_cursor();
    harness.run_ok();
    for rect in masks {
        common::mask_shown(&mut harness, rect);
    }
    common::snapshot(&mut harness, "viewer_fixture_dims_filter_confidence");

    // Four filters at most.
    for _ in 1..4 {
        assert!(can_add(&harness));
        click(&mut harness, Role::Button, "Add filter");
    }
    assert!(find(&harness, Role::ComboBox, "Filter 4").is_some());
    assert!(!can_add(&harness), "Add filter should stop at four");
    for _ in 1..4 {
        click(&mut harness, Role::Button, "Remove filter 2");
    }
    assert!(find(&harness, Role::ComboBox, "Filter 2").is_none());
    assert!(can_add(&harness));
    assert_eq!(field_value(&harness, "Filter 1 value"), 0.6, "kept");

    // Removing the last draws every point again.
    click(&mut harness, Role::Button, "Remove filter 1");
    assert!(find(&harness, Role::ComboBox, "Filter 1").is_none());
    wait_until_loaded(&mut harness, &woken);
    harness.remove_cursor();
    harness.run_ok();
    assert_eq!(
        changed(&unfiltered, &view_pixels(&mut harness)),
        0,
        "without filters every point should be drawn again"
    );
}
