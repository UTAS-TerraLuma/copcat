//! Several clouds open at once in the real viewer, driven by egui_kittest:
//! switching between them from the Layers section, with Ctrl+Tab and from
//! the command palette; keeping the view when the next cloud is under it;
//! comparing a chosen pair and going back to one; and closing clouds,
//! including the one shown and one of a compared pair.
//!
//! Every test opens the fixture, fixture B and the fixture with dimensions,
//! which cover the same ground. Needs a GPU adapter, real or software;
//! without one the tests print SKIPPED and pass, unless `COPCAT_REQUIRE_GPU`
//! is set.

mod common;

use std::sync::{Mutex, mpsc};
use std::time::{Duration, Instant};

use eframe::egui;
use eframe::egui_wgpu::wgpu;
use egui::accesskit::{Role, Toggled};
use egui::{Key, Modifiers};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};

/// Only stops a hang: loading the fixtures normally takes well under a second.
const LOAD_TIMEOUT: Duration = Duration::from_secs(60);

/// Held by each test while its viewer is alive, as in `ui_settings.rs`: two
/// wgpu harnesses on parallel test threads crash now and then on Windows.
static ONE_VIEWER_AT_A_TIME: Mutex<()> = Mutex::new(());

const FIXTURE: &str = "fixture.copc.laz";
const FIXTURE_B: &str = "fixture-b.copc.laz";
const FIXTURE_DIMS: &str = "fixture-dims.copc.laz";

/// Each cloud drawn whole, alone: the fixture and the fixture with
/// dimensions have 7,739 points, fixture B 7,621.
const ONE_FIXTURE_DRAWN: &str = "7.7 k points drawn";
const FIXTURE_B_DRAWN: &str = "7.6 k points drawn";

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

/// The file name the summary gives as the shown cloud's source.
fn shown(harness: &Harness<'_, impl eframe::App>) -> Option<String> {
    text_after(harness, "Source")
}

/// The status bar's "… points drawn".
fn points_drawn(harness: &Harness<'_, impl eframe::App>) -> Option<String> {
    harness
        .query_all_by_role(Role::Label)
        .filter_map(|node| node.value())
        .find(|text| text.ends_with("points drawn"))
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

/// The Layers section's radio buttons, by file name, and whether each is
/// selected: one per open cloud while one is shown.
fn radios(harness: &Harness<'_, impl eframe::App>) -> Vec<(String, bool)> {
    harness
        .query_all_by_role(Role::RadioButton)
        .filter_map(|node| {
            let label = node.accesskit_node().label()?;
            let name = label.ends_with(".copc.laz").then_some(label)?;
            let selected = node.accesskit_node().toggled() == Some(Toggled::True);
            Some((name, selected))
        })
        .collect()
}

/// While comparing, the Layers section's checkbox for `slot` ("A" or "B"):
/// whether it's ticked.
fn layer_ticked(harness: &Harness<'_, impl eframe::App>, slot: &str) -> Option<bool> {
    by_role_and_label(harness, Role::CheckBox, slot)
        .map(|node| node.accesskit_node().toggled() == Some(Toggled::True))
}

/// Clicks the widget with `role` labelled `label`, scrolled into view first.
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

/// Types `text` into the palette's field, which has the keyboard focus.
fn type_text(harness: &mut Harness<'_, impl eframe::App>, text: &str) {
    harness.event(egui::Event::Text(text.to_owned()));
    harness.run_ok();
}

/// Steps until `done` holds, blocking on the loaders' repaint requests in
/// between; `what` says what didn't happen if it never does.
fn wait_for<App: eframe::App>(
    harness: &mut Harness<'_, App>,
    woken: &mpsc::Receiver<()>,
    what: &str,
    done: impl Fn(&Harness<'_, App>) -> bool,
) {
    let started = Instant::now();
    loop {
        harness.step();
        if done(harness) {
            break;
        }
        let left = LOAD_TIMEOUT.saturating_sub(started.elapsed());
        assert!(
            !left.is_zero(),
            "{what}: showing {:?}, {:?}, layers {:?}",
            shown(harness),
            points_drawn(harness),
            radios(harness)
        );
        let _ = woken.recv_timeout(left);
    }
    harness.run_ok();
}

/// Steps until `name` is the cloud shown, drawn whole (`drawn`).
fn wait_until_shown(
    harness: &mut Harness<'_, impl eframe::App>,
    woken: &mpsc::Receiver<()>,
    name: &str,
    drawn: &str,
) {
    wait_for(harness, woken, &format!("{name} wasn't shown"), |harness| {
        shown(harness).as_deref() == Some(name) && points_drawn(harness).as_deref() == Some(drawn)
    });
}

/// A viewer that opened the fixture, fixture B and the fixture with
/// dimensions, in that order, once all three are open and the fixture,
/// shown, is drawn whole.
fn viewer_with_three() -> (Harness<'static, impl eframe::App>, mpsc::Receiver<()>) {
    let sources = [
        common::fixture(),
        common::fixture_b(),
        common::fixture_dims(),
    ]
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
    wait_for(&mut harness, &woken, "the clouds didn't open", |harness| {
        radios(harness).len() == 3
            && shown(harness).as_deref() == Some(FIXTURE)
            && points_drawn(harness).as_deref() == Some(ONE_FIXTURE_DRAWN)
    });
    (harness, woken)
}

fn lock_gpu() -> Option<std::sync::MutexGuard<'static, ()>> {
    if !has_adapter() {
        common::skip_or_fail_without_gpu("couldn't find a GPU: no wgpu adapters");
        return None;
    }
    Some(
        ONE_VIEWER_AT_A_TIME
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()),
    )
}

#[test]
fn opening_three_clouds_should_show_one_and_switch_between_them() {
    let Some(_gpu) = lock_gpu() else {
        return;
    };
    let (mut harness, woken) = viewer_with_three();

    // The first is shown; all three are listed, in the order opened.
    assert_eq!(
        radios(&harness),
        [
            (FIXTURE.to_owned(), true),
            (FIXTURE_B.to_owned(), false),
            (FIXTURE_DIMS.to_owned(), false),
        ]
    );
    assert_eq!(layer_ticked(&harness, "A"), None, "not comparing");

    // A click on another shows it alone.
    click(&mut harness, Role::RadioButton, FIXTURE_B);
    wait_until_shown(&mut harness, &woken, FIXTURE_B, FIXTURE_B_DRAWN);
    assert_eq!(
        radios(&harness)
            .into_iter()
            .filter(|(_, selected)| *selected)
            .collect::<Vec<_>>(),
        [(FIXTURE_B.to_owned(), true)]
    );

    // Ctrl+Tab shows the next, round to the first again; Ctrl+Shift+Tab the
    // one before.
    press(&mut harness, Modifiers::COMMAND, Key::Tab);
    wait_until_shown(&mut harness, &woken, FIXTURE_DIMS, ONE_FIXTURE_DRAWN);
    press(&mut harness, Modifiers::COMMAND, Key::Tab);
    wait_until_shown(&mut harness, &woken, FIXTURE, ONE_FIXTURE_DRAWN);
    press(
        &mut harness,
        Modifiers::COMMAND | Modifiers::SHIFT,
        Key::Tab,
    );
    wait_until_shown(&mut harness, &woken, FIXTURE_DIMS, ONE_FIXTURE_DRAWN);

    // The palette lists the open clouds to switch to.
    press(&mut harness, Modifiers::COMMAND, Key::P);
    type_text(&mut harness, "switch to cloud");
    press(&mut harness, Modifiers::NONE, Key::Enter);
    type_text(&mut harness, "fixture-b");
    press(&mut harness, Modifiers::NONE, Key::Enter);
    wait_until_shown(&mut harness, &woken, FIXTURE_B, FIXTURE_B_DRAWN);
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

#[test]
fn switching_to_a_cloud_under_the_view_should_keep_the_view() {
    let Some(_gpu) = lock_gpu() else {
        return;
    };
    let (mut harness, woken) = viewer_with_three();
    let framed = view_pixels(&mut harness);

    // Zoom in on the middle of the fixture: still over all three clouds.
    harness.get_by_label("3D view").hover();
    harness.run_ok();
    harness.event(egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: egui::vec2(0.0, 400.0),
        phase: egui::TouchPhase::Move,
        modifiers: Modifiers::NONE,
    });
    harness.run_ok();
    wait_for(&mut harness, &woken, "the zoomed view didn't load", |h| {
        points_drawn(h).as_deref() == Some(ONE_FIXTURE_DRAWN)
    });
    let zoomed = view_pixels(&mut harness);
    let zooming = pixels_changed(&framed, &zoomed);

    // Fixture B is the same scene less a tree and plus a shed: shown from
    // the same place it looks nearly the same, and nothing like the framed
    // view.
    click(&mut harness, Role::RadioButton, FIXTURE_B);
    wait_until_shown(&mut harness, &woken, FIXTURE_B, FIXTURE_B_DRAWN);
    let switched = view_pixels(&mut harness);
    let switching = pixels_changed(&zoomed, &switched);
    eprintln!("pixels changed by zooming {zooming}, by switching {switching}");
    assert!(
        zooming > 4 * switching,
        "switching changed {switching} pixels, zooming {zooming}: was the view reframed?"
    );
}

#[test]
fn comparing_a_chosen_pair_should_draw_both_and_closing_it_show_a_alone() {
    let Some(_gpu) = lock_gpu() else {
        return;
    };
    let (mut harness, woken) = viewer_with_three();

    // Compare the fixture, shown, with the fixture with dimensions.
    click(
        &mut harness,
        Role::Button,
        &format!("Compare with {FIXTURE_DIMS}"),
    );
    wait_for(&mut harness, &woken, "the pair wasn't drawn", |h| {
        points_drawn(h).as_deref() == Some("15.5 k points drawn")
    });
    assert_eq!(layer_ticked(&harness, "A"), Some(true));
    assert_eq!(layer_ticked(&harness, "B"), Some(true));
    assert!(radios(&harness).is_empty(), "comparing: no radio buttons");

    // Fixture B in place of A: it and the fixture with dimensions.
    click(
        &mut harness,
        Role::Button,
        &format!("Compare {FIXTURE_B} as A"),
    );
    wait_for(&mut harness, &woken, "the new pair wasn't drawn", |h| {
        points_drawn(h).as_deref() == Some("15.4 k points drawn")
    });
    assert_eq!(shown(&harness).as_deref(), Some(FIXTURE_B), "A's summary");

    // Hiding B draws A alone, and showing it again both.
    click(&mut harness, Role::CheckBox, "B");
    assert_eq!(layer_ticked(&harness, "B"), Some(false));
    assert_eq!(points_drawn(&harness).as_deref(), Some(FIXTURE_B_DRAWN));
    click(&mut harness, Role::CheckBox, "B");

    // Closing the comparison shows A alone, and keeps every cloud open.
    click(&mut harness, Role::Button, "Close comparison");
    wait_until_shown(&mut harness, &woken, FIXTURE_B, FIXTURE_B_DRAWN);
    assert_eq!(layer_ticked(&harness, "B"), None);
    assert_eq!(
        radios(&harness),
        [
            (FIXTURE.to_owned(), false),
            (FIXTURE_B.to_owned(), true),
            (FIXTURE_DIMS.to_owned(), false),
        ]
    );

    // The palette compares the cloud shown with another open one.
    press(&mut harness, Modifiers::COMMAND, Key::P);
    type_text(&mut harness, "compare with an open cloud");
    press(&mut harness, Modifiers::NONE, Key::Enter);
    type_text(&mut harness, "fixture.copc");
    press(&mut harness, Modifiers::NONE, Key::Enter);
    wait_for(
        &mut harness,
        &woken,
        "the palette's pair wasn't drawn",
        |h| points_drawn(h).as_deref() == Some("15.4 k points drawn"),
    );
    assert_eq!(layer_ticked(&harness, "B"), Some(true));
}

#[test]
fn closing_clouds_should_show_another_and_end_a_comparison() {
    let Some(_gpu) = lock_gpu() else {
        return;
    };
    let (mut harness, woken) = viewer_with_three();

    // Closing A of a compared pair shows B alone.
    click(
        &mut harness,
        Role::Button,
        &format!("Compare with {FIXTURE_B}"),
    );
    wait_for(&mut harness, &woken, "the pair wasn't drawn", |h| {
        layer_ticked(h, "B").is_some()
    });
    click(&mut harness, Role::Button, &format!("Close {FIXTURE}"));
    wait_until_shown(&mut harness, &woken, FIXTURE_B, FIXTURE_B_DRAWN);
    assert_eq!(layer_ticked(&harness, "B"), None, "not comparing");
    assert_eq!(
        radios(&harness),
        [
            (FIXTURE_B.to_owned(), true),
            (FIXTURE_DIMS.to_owned(), false)
        ]
    );

    // Closing B of a compared pair shows A alone.
    click(
        &mut harness,
        Role::Button,
        &format!("Compare with {FIXTURE_DIMS}"),
    );
    wait_for(&mut harness, &woken, "the pair wasn't drawn", |h| {
        layer_ticked(h, "B").is_some()
    });
    click(&mut harness, Role::Button, &format!("Close {FIXTURE_DIMS}"));
    wait_until_shown(&mut harness, &woken, FIXTURE_B, FIXTURE_B_DRAWN);
    // One cloud left: no Layers section.
    assert!(radios(&harness).is_empty());
    assert!(by_role_and_label(&harness, Role::Button, &format!("Close {FIXTURE_B}")).is_none());

    // Closing the last cloud leaves the viewer empty.
    press(&mut harness, Modifiers::COMMAND, Key::P);
    type_text(&mut harness, "close the cloud shown");
    press(&mut harness, Modifiers::NONE, Key::Enter);
    assert_eq!(shown(&harness), None);
    assert_eq!(points_drawn(&harness), None);
}
