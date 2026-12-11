//! Comparing two clouds in the real viewer, driven by egui_kittest: open
//! the fixture, compare it with itself, check the Layers section lists both
//! and that hiding, showing and closing the second changes the points drawn;
//! and colour the fixture and fixture B by difference.
//!
//! Needs a GPU adapter, real or software; without one the test prints
//! SKIPPED and passes, unless `COPCAT_REQUIRE_GPU` is set.

mod common;

use std::sync::{Mutex, mpsc};
use std::time::{Duration, Instant};

use eframe::egui;
use eframe::egui_wgpu::wgpu;
use egui::accesskit::{Role, Toggled};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};

/// Only stops a hang: loading the fixture normally takes well under a second.
const LOAD_TIMEOUT: Duration = Duration::from_secs(60);

/// Held by each test while its viewer is alive, as in `ui_settings.rs`: two
/// wgpu harnesses on parallel test threads crash now and then on Windows.
static ONE_VIEWER_AT_A_TIME: Mutex<()> = Mutex::new(());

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

/// The first two numbers in `text`, as in "3 of 4".
fn two_numbers(text: &str) -> Option<(u32, u32)> {
    let mut numbers = text.split_whitespace().filter_map(|w| w.parse().ok());
    Some((numbers.next()?, numbers.next()?))
}

/// The status bar's "… points drawn".
fn points_drawn(harness: &Harness<'_, impl eframe::App>) -> Option<String> {
    harness
        .query_all_by_role(Role::Label)
        .filter_map(|node| node.value())
        .find(|text| text.ends_with("points drawn"))
}

/// The Layers section's checkbox for layer `label` ("A" or "B"), if it's
/// there: whether it's ticked.
fn layer_ticked(harness: &Harness<'_, impl eframe::App>, label: &str) -> Option<bool> {
    harness
        .query_all_by_label(label)
        .find(|node| node.accesskit_node().role() == Role::CheckBox)
        .map(|node| node.accesskit_node().data().toggled() == Some(Toggled::True))
}

/// Clicks layer `label`'s checkbox, scrolled into view first: waiting for
/// the clouds scrolled the panel down to Diagnostics.
fn click_layer(harness: &mut Harness<'_, impl eframe::App>, label: &str) {
    fn checkbox<'h>(
        harness: &'h Harness<'_, impl eframe::App>,
        label: &'h str,
    ) -> egui_kittest::Node<'h> {
        harness
            .query_all_by_label(label)
            .find(|node| node.accesskit_node().role() == Role::CheckBox)
            .unwrap_or_else(|| panic!("no layer {label}"))
    }
    checkbox(harness, label).scroll_to_me();
    harness.run_ok();
    checkbox(harness, label).click();
    harness.run_ok();
}

/// Steps until both clouds are open and every node of both is drawn,
/// blocking on the loaders' repaint requests in between. `woken` gets one
/// message per request.
fn wait_until_both_loaded(harness: &mut Harness<'_, impl eframe::App>, woken: &mpsc::Receiver<()>) {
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
        let in_files = text_after(harness, "Nodes in file");
        let b_open = layer_ticked(harness, "B").is_some();
        if let (true, Some(drawn), Some(requested), Some(in_files)) =
            (b_open, &drawn, &requested, &in_files)
            && let Some((drawn, selected)) = two_numbers(drawn)
            // The fixture is small enough to be drawn whole: every node of
            // both files, once both are open and chosen.
            && drawn == selected
            && in_files.parse() == Ok(selected)
            && requested.ends_with("(0 downloading)")
        {
            return;
        }
        let left = LOAD_TIMEOUT.saturating_sub(started.elapsed());
        assert!(
            !left.is_zero(),
            "the clouds didn't finish loading: B open {b_open}, nodes drawn {drawn:?}, \
             in files {in_files:?}, requested {requested:?}"
        );
        let _ = woken.recv_timeout(left);
    }
}

/// A viewer comparing `a` with `b`, once both have loaded whole.
fn viewer_comparing(a: String, b: String) -> Harness<'static, impl eframe::App> {
    let (wake, woken) = mpsc::channel();
    let mut harness = Harness::builder()
        .with_size(egui::vec2(960.0, 700.0))
        .with_pixels_per_point(1.0)
        .wgpu()
        .build_eframe(|cc| {
            cc.egui_ctx.set_request_repaint_callback(move |_| {
                let _ = wake.send(());
            });
            copcat::viewer_app_comparing(cc, a, b, copcat::HeightSettings::default())
                .expect("the viewer needs the wgpu renderer")
        });
    wait_until_both_loaded(&mut harness, &woken);
    harness.run_ok();
    harness
}

/// The Colour drop-down, scrolled into view.
fn colour<'h>(harness: &'h mut Harness<'_, impl eframe::App>) -> egui_kittest::Node<'h> {
    fn find<'h>(harness: &'h Harness<'_, impl eframe::App>) -> egui_kittest::Node<'h> {
        harness
            .query_all_by_label("Colour")
            .find(|node| node.accesskit_node().role() == Role::ComboBox)
            .expect("a Colour drop-down")
    }
    find(harness).scroll_to_me();
    harness.run_ok();
    find(harness)
}

/// How many pixels of the 3D view are vermilion (only in A) and sky blue
/// (only in B), as Graphite Dark colours them, through eye-dome lighting.
fn only_in_one_pixels(harness: &mut Harness<'_, impl eframe::App>) -> [usize; 2] {
    let view = harness.get_by_label("3D view").rect();
    let image = harness.render().expect("a frame");
    let mut counts = [0; 2];
    for y in view.top() as u32..view.bottom() as u32 {
        for x in view.left() as u32..view.right() as u32 {
            let [r, g, b, _] = image.get_pixel(x, y).0.map(i32::from);
            if r > g + 30 && r > b + 50 {
                counts[0] += 1;
            } else if b > r + 50 {
                counts[1] += 1;
            }
        }
    }
    counts
}

/// Whether some label reads `text`.
fn has_label(harness: &Harness<'_, impl eframe::App>, text: &str) -> bool {
    harness
        .query_all_by_role(Role::Label)
        .any(|node| node.value().as_deref() == Some(text))
}

#[test]
fn comparing_should_list_both_layers_and_hide_show_and_close_the_second() {
    if !has_adapter() {
        common::skip_or_fail_without_gpu("couldn't find a GPU: no wgpu adapters");
        return;
    }
    let _gpu = ONE_VIEWER_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let fixture = common::fixture().to_str().unwrap().to_owned();
    let mut harness = viewer_comparing(fixture.clone(), fixture);

    // Both layers, shown, each named by its file: the summary names A too.
    assert_eq!(layer_ticked(&harness, "A"), Some(true));
    assert_eq!(layer_ticked(&harness, "B"), Some(true));
    let names = harness.query_all_by_value("fixture.copc.laz").count();
    assert_eq!(names, 3, "the summary's source and both layers' names");
    // The same file twice, each drawn whole: 7739 points each.
    assert_eq!(
        points_drawn(&harness).as_deref(),
        Some("15.5 k points drawn")
    );

    click_layer(&mut harness, "B");
    assert_eq!(layer_ticked(&harness, "B"), Some(false));
    assert_eq!(
        points_drawn(&harness).as_deref(),
        Some("7.7 k points drawn")
    );

    // Its nodes stayed on the GPU, so it's drawn whole again straight away.
    click_layer(&mut harness, "B");
    assert_eq!(layer_ticked(&harness, "B"), Some(true));
    assert_eq!(
        points_drawn(&harness).as_deref(),
        Some("15.5 k points drawn")
    );

    click_layer(&mut harness, "A");
    assert_eq!(
        points_drawn(&harness).as_deref(),
        Some("7.7 k points drawn")
    );
    click_layer(&mut harness, "A");

    harness.get_by_label("Close comparison").scroll_to_me();
    harness.run_ok();
    harness.get_by_label("Close comparison").click();
    harness.run_ok();
    // Back to showing A alone: no A and B checkboxes, but B stays open, a
    // radio button to switch to in the Layers section.
    assert_eq!(layer_ticked(&harness, "B"), None);
    assert_eq!(layer_ticked(&harness, "A"), None);
    let radios = harness
        .query_all_by_label("fixture.copc.laz")
        .filter(|node| node.accesskit_node().role() == Role::RadioButton)
        .count();
    assert_eq!(radios, 2, "both clouds stay listed");
    assert_eq!(
        points_drawn(&harness).as_deref(),
        Some("7.7 k points drawn")
    );
}

#[test]
fn colouring_by_difference_should_show_a_legend_naming_both_files() {
    if !has_adapter() {
        common::skip_or_fail_without_gpu("couldn't find a GPU: no wgpu adapters");
        return;
    }
    let _gpu = ONE_VIEWER_AT_A_TIME
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let fixture = common::fixture().to_str().unwrap().to_owned();
    let fixture_b = common::fixture_b().to_str().unwrap().to_owned();
    let mut harness = viewer_comparing(fixture, fixture_b);

    colour(&mut harness).click();
    harness.run_ok();
    harness
        .query_all_by_label("Difference")
        .find(|node| node.accesskit_node().role() == Role::Button)
        .expect("a Difference option")
        .click();
    harness.run_ok();
    assert_eq!(colour(&mut harness).value().as_deref(), Some("Difference"));
    for row in [
        "Both",
        "Only in A (fixture.copc.laz)",
        "Only in B (fixture-b.copc.laz)",
    ] {
        assert!(has_label(&harness, row), "no legend row {row:?}");
    }
    assert!(harness.query_by_label("Tolerance (px)").is_some());

    // Depth must match by default, so the removed tree and the new shed
    // show in their colours. Without it, anything in front of the other
    // cloud's ground matches it, and they don't. (The gizmo's axes are
    // orange and blue as well, hence counting what changes.)
    assert!(harness.query_by_label("Depth (m)").is_some());
    let with = only_in_one_pixels(&mut harness);
    let match_depth = harness.get_by_label("Match depth");
    match_depth.scroll_to_me();
    harness.run_ok();
    harness.get_by_label("Match depth").click();
    harness.run_ok();
    assert!(harness.query_by_label("Depth (m)").is_none());
    let without = only_in_one_pixels(&mut harness);
    eprintln!("pixels only in A and only in B: {with:?}, then {without:?}");
    assert!(
        with[0] > without[0] + 30 && with[1] > without[1] + 30,
        "pixels only in A and only in B: {with:?} with the depth check, {without:?} without"
    );

    // With B hidden there's nothing to compare: the legend makes way for
    // why, and the points are coloured by height.
    click_layer(&mut harness, "B");
    assert!(!has_label(&harness, "Only in B (fixture-b.copc.laz)"));
    assert!(
        harness
            .query_all_by_role(Role::Label)
            .filter_map(|node| node.value())
            .any(|text| text.starts_with("Show both layers to compare them")),
        "no word on why there's nothing to compare"
    );
    click_layer(&mut harness, "B");
    assert!(has_label(&harness, "Only in B (fixture-b.copc.laz)"));
}
