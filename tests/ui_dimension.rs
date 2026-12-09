//! Colouring by a dimension in the real viewer, driven by egui_kittest: the
//! workspace settings file asks for colour by dimension, the viewer opens
//! `tests/data/fixture-dims.copc.laz` coloured by intensity over an
//! automatic range, and the Dimension drop-down switches to the file's
//! extra-bytes dimension, Confidence, which the loader then reads instead.
//! Unticking Automatic range keeps the range to change by hand.
//!
//! Needs a GPU adapter, real or software; without one the test prints
//! SKIPPED and passes, unless `COPCAT_REQUIRE_GPU` is set. Update the
//! snapshot with `UPDATE_SNAPSHOTS=1 cargo test --test ui_dimension`.

mod common;

use std::fs;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use eframe::egui::{self, Key, accesskit::Role, accesskit::Toggled};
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

/// The first node with `role` labelled `label`.
fn by_role_and_label<'h>(
    harness: &'h Harness<'_, impl eframe::App>,
    role: Role,
    label: &'h str,
) -> egui_kittest::Node<'h> {
    harness
        .query_all_by_label(label)
        .find(|node| node.accesskit_node().role() == role)
        .unwrap_or_else(|| panic!("no {role:?} labelled {label}"))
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

fn ticked(harness: &Harness<'_, impl eframe::App>, label: &str) -> bool {
    by_role_and_label(harness, Role::CheckBox, label)
        .accesskit_node()
        .toggled()
        == Some(Toggled::True)
}

/// Steps until the cloud is open and its Colour drop-down is showing.
fn wait_for_colour(harness: &mut Harness<'_, impl eframe::App>, woken: &mpsc::Receiver<()>) {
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

/// Steps until every node the view wants is drawn with the dimension
/// coloured by, blocking on the loader's repaint requests in between.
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
                // One more frame, for the range from the last node's values.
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

#[test]
fn the_dimension_drop_down_should_recolour_by_the_chosen_dimension() {
    if !has_adapter() {
        common::skip_or_fail_without_gpu("couldn't find a GPU: no wgpu adapters");
        return;
    }
    let scratch = common::scratch_dir("ui_dimension");
    let workspace = scratch.join("project");
    fs::create_dir_all(workspace.join(".copcat")).unwrap();
    fs::write(
        workspace.join(".copcat").join("settings.json"),
        r#"{ "display": { "colorMode": "dimension" } }"#,
    )
    .unwrap();
    let locations = copcat::ConfigLocations {
        user_dir: Some(scratch.join("home").join(".copcat")),
        workspace: Some(workspace),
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
    wait_for_colour(&mut harness, &woken);

    // Colour by dimension from the settings file, intensity first.
    assert_eq!(chosen(&harness, "Colour"), "Dimension");
    assert_eq!(chosen(&harness, "Dimension"), "Intensity");
    wait_until_loaded(&mut harness, &woken);
    assert!(ticked(&harness, "Automatic range"));
    // The automatic range leaves out the 1% of points saturated at 65535.
    let (min, max) = (field_value(&harness, "Min"), field_value(&harness, "Max"));
    assert!((150.0..700.0).contains(&min), "intensity from {min}");
    assert!((2_500.0..6_000.0).contains(&max), "intensity to {max}");

    // The drop-down lists the dimensions the file has, Confidence last.
    by_role_and_label(&harness, Role::ComboBox, "Dimension").scroll_to_me();
    harness.run_ok();
    by_role_and_label(&harness, Role::ComboBox, "Dimension").click();
    harness.run_ok();
    for name in ["Intensity", "Return number", "Scan angle", "Confidence"] {
        assert!(
            harness
                .query_all_by_label(name)
                .any(|node| node.accesskit_node().role() == Role::Button),
            "no {name} to choose"
        );
    }
    assert!(
        harness.query_by_label("NIR").is_none(),
        "the file has no NIR"
    );
    // The list scrolls, past 200 points tall.
    by_role_and_label(&harness, Role::Button, "Confidence").scroll_to_me();
    harness.run_ok();
    by_role_and_label(&harness, Role::Button, "Confidence").click();
    harness.run_ok();
    assert_eq!(chosen(&harness, "Dimension"), "Confidence");

    // The loader reads Confidence for every node again, and the range
    // follows: 0.1 (trees) to 0.95 (open ground in the west).
    wait_until_loaded(&mut harness, &woken);
    let (min, max) = (field_value(&harness, "Min"), field_value(&harness, "Max"));
    assert!((0.09..0.4).contains(&min), "confidence from {min}");
    assert!((0.85..=0.96).contains(&max), "confidence to {max}");

    // Unticked, the range stays as it was, to change by hand.
    by_role_and_label(&harness, Role::CheckBox, "Automatic range").click();
    harness.run_ok();
    assert!(!ticked(&harness, "Automatic range"));
    assert_eq!(field_value(&harness, "Min"), min);
    by_role_and_label(&harness, Role::SpinButton, "Max").click();
    harness.run_ok();
    let field = by_role_and_label(&harness, Role::SpinButton, "Max");
    assert!(field.is_focused(), "clicking Max should start typing");
    field.type_text("0.6");
    harness.run_ok();
    harness.key_press(Key::Enter);
    harness.run_ok();
    assert_eq!(field_value(&harness, "Max"), 0.6);

    // From above: Confidence past 0.6 (the west, the building) is yellow.
    harness.key_press(Key::Num7);
    harness.run_ok();
    harness.remove_cursor();
    harness.run_ok();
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
    for rect in masks {
        common::mask_shown(&mut harness, rect);
    }
    common::snapshot(&mut harness, "viewer_fixture_dims_confidence");
}
