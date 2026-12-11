//! A raster opened with a cloud in the real viewer, driven by egui_kittest:
//! it's listed in the Layers section after the cloud and drawn under it;
//! its checkbox and the palette's Show or hide rasters hide and show it; and
//! its X closes it.
//!
//! Needs a GPU adapter, real or software; without one the test prints
//! SKIPPED and passes, unless `COPCAT_REQUIRE_GPU` is set.

mod common;

use std::sync::mpsc;
use std::time::{Duration, Instant};

use eframe::egui;
use eframe::egui_wgpu::wgpu;
use egui::accesskit::{Role, Toggled};
use egui::{Key, Modifiers};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};

/// Only stops a hang: opening the fixture and the raster normally takes well
/// under a second.
const LOAD_TIMEOUT: Duration = Duration::from_secs(60);

const RASTER: &str = "rgb-cog.tif";
const ONE_FIXTURE_DRAWN: &str = "7.7 k points drawn";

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

/// Whether the raster's checkbox is ticked, or `None` with no checkbox.
fn raster_ticked(harness: &Harness<'_, impl eframe::App>) -> Option<bool> {
    by_role_and_label(harness, Role::CheckBox, RASTER)
        .map(|node| node.accesskit_node().toggled() == Some(Toggled::True))
}

/// The status bar's "… points drawn".
fn points_drawn(harness: &Harness<'_, impl eframe::App>) -> Option<String> {
    harness
        .query_all_by_role(Role::Label)
        .filter_map(|node| node.value())
        .find(|text| text.ends_with("points drawn"))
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

/// The 3D view's pixels, as RGB.
fn view_pixels(harness: &mut Harness<'_, impl eframe::App>) -> Vec<[u8; 3]> {
    let view = harness.get_by_label("3D view").rect();
    let image = harness.render().expect("a frame");
    let mut pixels = Vec::new();
    for y in view.top() as u32..view.bottom() as u32 {
        for x in view.left() as u32..view.right() as u32 {
            let [r, g, b, _] = image.get_pixel(x, y).0;
            pixels.push([r, g, b]);
        }
    }
    pixels
}

/// How many pixels differ by more than a little between `a` and `b`.
fn pixels_changed(a: &[[u8; 3]], b: &[[u8; 3]]) -> usize {
    a.iter()
        .zip(b)
        .filter(|(a, b)| a.iter().zip(*b).any(|(a, b)| a.abs_diff(*b) > 24))
        .count()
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

#[test]
fn a_raster_opened_with_a_cloud_should_toggle_and_close() {
    if !has_adapter() {
        common::skip_or_fail_without_gpu("couldn't find a GPU: no wgpu adapters");
        return;
    }
    let raster = common::data_dir().join("raster").join(RASTER);
    // The raster first: the cloud is still the one shown.
    let sources = [raster, common::fixture()]
        .map(|path| path.to_str().unwrap().to_owned())
        .to_vec();
    let (wake, woken) = mpsc::channel();
    let mut harness = Harness::builder()
        .with_size(egui::vec2(960.0, 700.0))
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
        |h| points_drawn(h).as_deref() == Some(ONE_FIXTURE_DRAWN) && raster_ticked(h) == Some(true),
    );
    assert!(
        by_role_and_label(&harness, Role::RadioButton, "fixture.copc.laz").is_some(),
        "the cloud is listed too"
    );

    // Hidden, only the cloud is drawn; shown, the raster fills the gaps
    // between the ground's points.
    click(&mut harness, Role::CheckBox, RASTER);
    assert_eq!(raster_ticked(&harness), Some(false));
    let hidden = view_pixels(&mut harness);
    run_command(&mut harness, "show or hide rasters");
    assert_eq!(raster_ticked(&harness), Some(true));
    let mut changed = 0;
    wait_for(&mut harness, &woken, "the raster wasn't drawn", |h| {
        changed = pixels_changed(&hidden, &view_pixels(h));
        changed > 200
    });
    eprintln!("the raster changed {changed} pixels");
    run_command(&mut harness, "show or hide rasters");
    assert_eq!(raster_ticked(&harness), Some(false));
    assert_eq!(pixels_changed(&hidden, &view_pixels(&mut harness)), 0);

    // Closing it takes it out of the list and the view; the cloud stays.
    click(&mut harness, Role::CheckBox, RASTER);
    click(&mut harness, Role::Button, &format!("Close {RASTER}"));
    assert_eq!(raster_ticked(&harness), None);
    assert!(by_role_and_label(&harness, Role::Button, &format!("Close {RASTER}")).is_none());
    assert_eq!(points_drawn(&harness).as_deref(), Some(ONE_FIXTURE_DRAWN));
    assert_eq!(pixels_changed(&hidden, &view_pixels(&mut harness)), 0);
}
