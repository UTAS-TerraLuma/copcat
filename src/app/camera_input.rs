//! Mouse control of a 3D view's camera. Keyboard shortcuts are commands,
//! in [`commands`](super::commands).
//!
//! Everything works about the point under the pointer, as the renderer last
//! picked it ([`crate::renderer::Viewport::pick`]): a drag orbits about
//! the point it started on, scrolling zooms towards the point under the
//! pointer, and panning keeps the point grabbed under the pointer, however
//! deep it is. Where no point is drawn under the pointer (or the pick isn't
//! back yet), it's the place on the pointer's ray as deep as the target.
//! Each first slides the target to that point's depth
//! ([`OrbitCamera::anchor_at`]), which changes nothing on screen.

use eframe::egui;
use glam::Vec3;

use crate::camera::OrbitCamera;
use crate::pick::{self, PointPick};

/// Input over a 3D view that the caller acts on, beyond moving the camera.
pub(crate) struct ViewInput {
    /// Double-clicked: go back to the default view.
    pub(crate) reset: bool,
    /// A Ctrl+scroll or touchpad pinch, as the scroll distance in logical
    /// pixels that would make the same zoom. egui reports Ctrl+scroll as a
    /// zoom gesture rather than a scroll. Positive is scrolling up.
    pub(crate) pinch_px: f32,
    /// Shift was held, as in Ctrl+Shift+scroll. egui still reports that
    /// as the same zoom, just with Shift down.
    pub(crate) sideways: bool,
    /// The point under the pointer, to zoom a pinch towards; `None` when the
    /// pointer isn't over the view.
    pub(crate) under_pointer: Option<Vec3>,
}

/// Mouse control of a 3D view's camera. A left-drag orbits only if
/// `orbit`; otherwise something else (a subcloud tool) has it. `picked` is
/// the view's last pick, which says what's under the pointer.
pub(crate) fn camera_controls(
    ui: &egui::Ui,
    response: &egui::Response,
    camera: &mut OrbitCamera,
    orbit: bool,
    picked: Option<&PointPick>,
) -> ViewInput {
    let pixels_per_point = ui.ctx().pixels_per_point();
    let under = |camera: &OrbitCamera, at: egui::Pos2| {
        point_under(camera, response.rect, pixels_per_point, picked, at)
    };
    // Where the drag started, which a drag moves away from before egui
    // calls it one.
    let pressed_at = || {
        ui.input(|i| i.pointer.press_origin())
            .or_else(|| response.interact_pointer_pos())
    };
    let drag = glam::vec2(response.drag_delta().x, response.drag_delta().y);

    let pivot_id = response.id.with("orbit_pivot");
    if orbit
        && response.drag_started_by(egui::PointerButton::Primary)
        && let Some(at) = pressed_at()
    {
        let pivot = under(camera, at);
        camera.anchor_at(pivot);
        ui.data_mut(|data| data.insert_temp(pivot_id, pivot));
    }
    if orbit && response.dragged_by(egui::PointerButton::Primary) {
        let pivot = ui
            .data(|data| data.get_temp::<Vec3>(pivot_id))
            .unwrap_or(camera.target);
        camera.orbit_about(pivot, drag);
    }

    let pan_buttons = [egui::PointerButton::Secondary, egui::PointerButton::Middle];
    if pan_buttons
        .iter()
        .any(|&button| response.drag_started_by(button))
        && let Some(at) = pressed_at()
    {
        // Panning moves the target in its plane, so at the grabbed point's
        // depth it keeps that point under the pointer.
        camera.anchor_at(under(camera, at));
    }
    if pan_buttons
        .iter()
        .any(|&button| response.dragged_by(button))
    {
        camera.pan(drag, response.rect.height());
    }

    let mut input = ViewInput {
        reset: response.double_clicked(),
        pinch_px: 0.0,
        sideways: ui.input(|i| i.modifiers.shift),
        under_pointer: None,
    };
    if response.hovered() {
        let (scroll, zoom_delta) = ui.input(|i| (i.smooth_scroll_delta.y, i.zoom_delta()));
        input.under_pointer = response.hover_pos().map(|at| under(camera, at));
        if scroll != 0.0 {
            match input.under_pointer {
                Some(point) => camera.zoom_towards(point, scroll),
                None => camera.zoom(scroll),
            }
        }
        // egui turned these pixels into a zoom factor of exp(px × speed).
        let zoom_speed = ui.ctx().options(|o| o.input_options.scroll_zoom_speed);
        input.pinch_px = zoom_delta.ln() / zoom_speed;
    }
    input
}

/// What's under `at` (a position on screen) in a 3D view of `rect` seen by
/// `camera`: the place on the pointer's ray as deep as the point `picked`
/// found there (or a few pixels off, between points), if it's still there,
/// or else as deep as the target.
pub(crate) fn point_under(
    camera: &OrbitCamera,
    rect: egui::Rect,
    pixels_per_point: f32,
    picked: Option<&PointPick>,
    at: egui::Pos2,
) -> Vec3 {
    let view_projection = camera.view_projection(rect.aspect_ratio());
    let size_px = glam::vec2(rect.width(), rect.height()) * pixels_per_point;
    let offset = at - rect.min;
    let pointer_px = glam::vec2(offset.x, offset.y) * pixels_per_point;
    let hit = picked.and_then(|pick| pick.under(view_projection, size_px, pointer_px));
    let ndc = pick::to_ndc(
        glam::vec2(offset.x, offset.y),
        glam::vec2(rect.width(), rect.height()),
    );
    let Some(ray) = pick::ray_through(view_projection, ndc) else {
        return hit.map_or(camera.target, |hit| hit.surface);
    };
    match hit {
        Some(hit) => {
            // As far along the ray as the point is deep.
            let towards = -ray.direction.dot(camera.backward());
            if towards < 1e-6 {
                return hit.surface;
            }
            let depth = camera.depth_of(hit.surface) - camera.depth_of(ray.origin);
            ray.origin + ray.direction * (depth / towards)
        }
        None => camera.at_target_depth(ray),
    }
}
