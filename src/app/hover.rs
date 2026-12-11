//! The point under the pointer in a 3D view: asking the renderer to pick
//! it each frame the pointer rests on the view or the view changes under
//! it, and its hover card, like a survey point's: classification, where it
//! is in the file's coordinates, and whatever else its node was loaded
//! with. Only what's on the GPU already: nothing is read from the file for
//! it. Turned off by `view.toggle_hover_info`; the camera controls use the
//! picks either way.

use eframe::egui::{self, Rect};

use crate::classification;
use crate::cloud::CloudSlot;
use crate::heights::HeightKind;
use crate::pick::{self, PickedPoint};
use crate::renderer::Viewport;

use super::scene::{Scene, ViewArea};

/// How far below and right of the pointer the card sits, in points: clear
/// of the cursor's arrow.
const CARD_OFFSET: f32 = 16.0;

/// Asks for the point under the pointer in the next draw of the view in
/// `area`, or none while the pointer is off it or a button is down: a drag
/// picks its point when it starts, and the view changes every frame of it.
pub(crate) fn request_pick(ui: &egui::Ui, area: &ViewArea, viewport: &mut Viewport) {
    let busy = ui.input(|i| i.pointer.any_down());
    let [width, height] = area.size_px;
    let pixel = area
        .response
        .hover_pos()
        .filter(|_| !busy)
        .map(|at| (at - area.rect.min) * area.pixels_per_point)
        .filter(|at| at.x >= 0.0 && at.y >= 0.0)
        .map(|at| [at.x as u32, at.y as u32])
        .filter(|[x, y]| *x < width && *y < height);
    viewport.request_pick(pixel);
}

/// Paints the hover card of the point under the pointer over the 3D view
/// in `area`, seen by `camera`, unless hover info is off or `marker_hovered`
/// (a survey point's card shows instead).
pub(crate) fn show_card(
    ui: &egui::Ui,
    area: &ViewArea,
    camera: &crate::camera::OrbitCamera,
    scene: &Scene<'_>,
    marker_hovered: bool,
) {
    let viewport = &scene.viewports.main;
    if viewport.is_picking() {
        // The answer comes back on a later frame.
        ui.ctx().request_repaint();
    }
    if !scene.settings.hover_info || marker_hovered || ui.input(|i| i.pointer.any_down()) {
        return;
    }
    let Some(pointer) = area.response.hover_pos() else {
        return;
    };
    let view_projection = camera.view_projection(area.rect.aspect_ratio());
    let size_px = glam::vec2(area.rect.width(), area.rect.height()) * area.pixels_per_point;
    let offset = (pointer - area.rect.min) * area.pixels_per_point;
    let Some(hit) = viewport
        .pick()
        .and_then(|pick| pick.under(view_projection, size_px, glam::vec2(offset.x, offset.y)))
    else {
        return;
    };
    let Some(point) = &hit.point else {
        return;
    };
    let clouds = scene.clouds.as_ref();
    // Name the cloud only when there's more than one to tell apart.
    let cloud = (clouds.all().count() > 1).then(|| match clouds.b {
        Some(b) if b.id == hit.node.cloud => CloudSlot::B.label(),
        _ => CloudSlot::A.label(),
    });
    let text = card_text(point, clouds.a.info.origin, cloud);

    let theme = scene.theme;
    let font = egui::TextStyle::Small.resolve(ui.style());
    let galley = ui
        .painter()
        .layout_no_wrap(text.clone(), font.clone(), theme.colors.text);
    // As a survey point's card: below right, kept on the view, on a backing
    // 5 points bigger all round with 4 point corners.
    let size = galley.size();
    let mut pos = pointer + egui::Vec2::splat(CARD_OFFSET);
    pos.x = pos.x.min(area.rect.right() - size.x - 6.0);
    pos.y = pos.y.min(area.rect.bottom() - size.y - 6.0);
    let backing = Rect::from_min_size(pos, size).expand(5.0);
    // An area of its own, above the view, which the pointer passes through:
    // a label, so screen readers (and UI tests) can read it.
    egui::Area::new(area.response.id.with("point_card"))
        .order(egui::Order::Tooltip)
        .fixed_pos(backing.min)
        .interactable(false)
        .show(ui.ctx(), |ui| {
            egui::Frame::NONE
                .fill(theme.colors.overlay)
                .corner_radius(4.0)
                .inner_margin(5.0)
                .show(ui, |ui| {
                    let text = egui::RichText::new(text)
                        .font(font)
                        .color(theme.colors.text);
                    ui.add(egui::Label::new(text).extend().selectable(false));
                });
        });
}

/// The card's text for `point`, in the coordinates of the cloud whose local
/// origin is `origin`, naming its `cloud` if given.
pub(crate) fn card_text(point: &PickedPoint, origin: [f64; 3], cloud: Option<&str>) -> String {
    let [east, north, _] = pick::to_world(point.position, origin);
    let height = |kind| {
        point
            .height(kind)
            .map(|height| origin[2] + f64::from(height))
    };
    let mut lines = vec![
        format!("{} ({})", classification::name(point.class), point.class),
        format!("E {east:.3}"),
        format!("N {north:.3}"),
    ];
    if let Some(elevation) = height(HeightKind::Elevation) {
        lines.push(format!("H {elevation:.3}"));
    }
    if let Some(above) = height(HeightKind::AboveGround) {
        lines.push(format!("Above ground {above:.2} m"));
    }
    if let Some([r, g, b]) = point.color {
        lines.push(format!("RGB {r} {g} {b}"));
    }
    if let Some((dimension, value)) = &point.scalar {
        lines.push(format!("{} {}", dimension.label(), format_value(*value)));
    }
    if let Some(cloud) = cloud {
        lines.push(format!("Cloud {cloud}"));
    }
    lines.join("\n")
}

/// A dimension's value: whole numbers as they are, others to three
/// decimals without trailing zeros. NaN, a value that couldn't be read, as
/// "none".
fn format_value(value: f64) -> String {
    if value.is_nan() {
        return "none".to_owned();
    }
    let text = format!("{value:.3}");
    let text = text.trim_end_matches('0').trim_end_matches('.');
    text.to_owned()
}

#[cfg(test)]
mod tests {
    use glam::Vec3;

    use super::*;
    use crate::dimensions::{ScalarDimension, StandardDimension};
    use crate::heights::PerHeight;

    fn point() -> PickedPoint {
        PickedPoint {
            position: Vec3::new(1.25, -2.5, 8.0),
            class: 6,
            color: Some([200, 40, 30]),
            scalar: None,
            extra_heights: PerHeight::default(),
        }
    }

    #[test]
    fn card_should_give_the_class_and_the_files_coordinates() {
        let text = card_text(&point(), [500_050.0, 5_400_030.0, 112.5], None);
        assert_eq!(
            text,
            "Building (6)\nE 500051.250\nN 5400027.500\nH 120.500\nRGB 200 40 30"
        );
    }

    #[test]
    fn card_should_add_height_above_ground_a_value_and_the_cloud_when_known() {
        let mut point = point();
        point.color = None;
        point.extra_heights[HeightKind::AboveGround] = Some(-110.0);
        point.scalar = Some((
            ScalarDimension::Standard(StandardDimension::Intensity),
            1234.0,
        ));
        let text = card_text(&point, [0.0, 0.0, 112.5], Some("B"));
        assert!(
            text.ends_with("H 120.500\nAbove ground 2.50 m\nIntensity 1234\nCloud B"),
            "{text}"
        );
    }

    #[test]
    fn format_value_should_drop_trailing_zeros() {
        assert_eq!(format_value(0.35), "0.35");
        assert_eq!(format_value(65_535.0), "65535");
        assert_eq!(format_value(f64::NAN), "none");
    }
}
