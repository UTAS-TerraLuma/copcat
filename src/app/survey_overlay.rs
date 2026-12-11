//! The survey points' markers over a 3D view: a dot per point in its
//! layer's colour, outlined so it reads on any background, with its ID
//! beside it if the layer shows labels. Hovering a marker shows its ID and
//! coordinates; clicking one selects it.
//!
//! A layer drawn on top (the default) is painted by egui over the rendered
//! image, so the cloud never hides it. Any other layer's markers are drawn
//! by the renderer, after eye-dome lighting, hidden where the points of any
//! cloud shown (the open cloud, or the one compared with it) are in front of
//! them ([`prepare`]), counting the gaps between points as
//! covered (`markers.wgsl`). The depth under each marker's centre is read
//! back, so labels, hovering and clicking leave out the markers the cloud
//! hides. Either way Save image leaves the markers out.
//!
//! Every marker's outline is drawn before any marker's fill, so where
//! markers crowd together they read as their colour, not as their outlines.

use eframe::egui::{self, Color32, CursorIcon, Pos2, Rect, Stroke};
use glam::{Mat4, Vec3};

use crate::camera::{OrbitCamera, Projection};
use crate::renderer::{DepthProbe, MarkerDisc};
use crate::subcloud::Footprint;
use crate::survey_points;
use crate::theme::relative_luminance;

use super::scene::{Scene, ViewArea};
use super::survey::{PointRef, Survey};

/// How far from a marker's edge the pointer still hovers it, in points.
const HIT_SLOP: f32 = 3.0;
/// How much bigger than its marker the selected point's ring is, in points.
const SELECTED_RING: f32 = 5.0;
/// The gap between a marker and its label, in points.
const LABEL_GAP: f32 = 4.0;
/// The width of a marker's outline, in points: half outside its dot's
/// radius, half inside.
const OUTLINE_WIDTH: f32 = 1.5;

/// How much of the cloud may be in front of a marker drawn under the cloud
/// (a layer not drawn on top) without hiding it, in metres.
///
/// A GNSS rover point sits on the ground, and so inside the band of ground
/// points around it, not above it: photogrammetry and LiDAR ground is a few
/// tenths of a metre thick, and the rover's height is the ground's, give or
/// take its own error. On the real drone (photogrammetry) cloud this was
/// picked from, the ground points in a metre square round one rover point
/// ran from 0.28 m below it to 0.51 m above it (the rover at their 25th
/// percentile), and the next points up, understorey then canopy, from
/// 2.15 m to 6.8 m above it. So 0.75 m keeps markers on open ground in
/// sight from any angle, while vegetation or a roof a couple of metres or
/// more above them still hides them. A marker is also pulled by its own radius on screen, in
/// metres there (see [`pulled_towards_camera`]), so the ground beside it,
/// nearer the camera in an oblique view, doesn't cut into its disc.
pub(crate) const OCCLUSION_TOLERANCE_M: f32 = 0.75;

/// A marker on screen.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Marker {
    pub(crate) point: PointRef,
    /// Its point, in the cloud's local coordinates.
    pub(crate) local: Vec3,
    pub(crate) at: Pos2,
    pub(crate) radius: f32,
}

/// Where `local` (in the cloud's local coordinates) is in a view of `rect`
/// drawn with `view_projection`, or `None` if it's behind the camera or
/// nearer than its near plane. Points beyond the far plane are kept: a
/// marker is worth seeing even where the cloud isn't drawn.
pub(crate) fn project(view_projection: Mat4, rect: Rect, local: Vec3) -> Option<Pos2> {
    let clip = view_projection * local.extend(1.0);
    if clip.w <= 1e-6 {
        return None;
    }
    let ndc = clip.truncate() / clip.w;
    // wgpu's depth runs 0 (near) to 1 (far).
    if ndc.z < 0.0 || !ndc.is_finite() {
        return None;
    }
    // NDC Y is up, screen Y is down.
    Some(rect.min + egui::vec2(ndc.x + 1.0, 1.0 - ndc.y) * 0.5 * rect.size())
}

/// The markers to draw in a view of `rect`, in drawing order: the shown
/// points of the shown layers, inside `footprint` if given, that land on
/// the view. `origin` is the open (primary) cloud's, whose coordinates a
/// compared cloud is drawn in too.
pub(crate) fn markers(
    survey: &Survey,
    origin: [f64; 3],
    view_projection: Mat4,
    rect: Rect,
    footprint: Option<&Footprint>,
) -> Vec<Marker> {
    let mut markers = Vec::new();
    for (layer_index, layer) in survey.layers.iter().enumerate() {
        if !layer.visible {
            continue;
        }
        let radius = layer.marker_size / 2.0;
        for (index, point) in layer.points.iter().enumerate() {
            if !point.visible {
                continue;
            }
            let local = survey_points::to_local(point, origin);
            if footprint.is_some_and(|footprint| !footprint.contains(local.truncate())) {
                continue;
            }
            let Some(at) = project(view_projection, rect, local) else {
                continue;
            };
            if !rect.expand(radius).contains(at) {
                continue;
            }
            markers.push(Marker {
                point: PointRef {
                    layer: layer_index,
                    index,
                },
                local,
                at,
                radius,
            });
        }
    }
    markers
}

/// The marker under `pointer`, if any: the nearest whose dot (and a little
/// around it) the pointer is on.
pub(crate) fn hit(markers: &[Marker], pointer: Pos2) -> Option<Marker> {
    markers
        .iter()
        .map(|marker| (marker, marker.at.distance(pointer)))
        .filter(|(marker, distance)| *distance <= marker.radius + HIT_SLOP)
        .min_by(|(_, a), (_, b)| a.total_cmp(b))
        .map(|(marker, _)| *marker)
}

/// Where to draw a marker for the point at `local` so that the cloud hides
/// it only when more than [`OCCLUSION_TOLERANCE_M`] of it is in front:
/// moved that far towards the camera, plus the marker's `radius_px` (in a
/// view `view_height_px` tall, both physical pixels) in metres at that
/// depth. The disc is flat to the screen, so without that ground rising
/// towards the camera at up to 45° would cover its near edge. Never more
/// than halfway to a perspective camera's eye.
pub(crate) fn pulled_towards_camera(
    camera: &OrbitCamera,
    local: Vec3,
    radius_px: f32,
    view_height_px: f32,
) -> Vec3 {
    let eye = camera.eye();
    let view_height_px = view_height_px.max(1.0);
    let (towards, metres_per_px, most) = match camera.projection() {
        Projection::Perspective => {
            let distance = eye.distance(local);
            let metres_per_px = 2.0 * distance * (camera.fov_y * 0.5).tan() / view_height_px;
            (
                (eye - local).normalize_or_zero(),
                metres_per_px,
                distance * 0.5,
            )
        }
        Projection::Orthographic => (
            (eye - camera.target).normalize_or_zero(),
            2.0 * camera.half_height() / view_height_px,
            f32::INFINITY,
        ),
    };
    let pull = (OCCLUSION_TOLERANCE_M + radius_px * metres_per_px).min(most);
    local + towards * pull
}

/// How a marker is known to the renderer's depth probes.
fn probe_key(point: PointRef) -> u64 {
    ((point.layer as u64) << 32) | point.index as u64
}

/// The discs the renderer draws for the `markers` of layers not drawn on
/// top, in a view of `rect` seen by `camera`, every outline before any
/// fill, and a probe of the depth under each one's centre. Sizes are scaled
/// by `pixels_per_point` to the renderer's physical pixels.
pub(crate) fn occluded_discs(
    survey: &Survey,
    markers: &[Marker],
    camera: &OrbitCamera,
    rect: Rect,
    pixels_per_point: f32,
) -> (Vec<MarkerDisc>, Vec<DepthProbe>) {
    let view_projection = camera.view_projection(rect.aspect_ratio());
    let size_px = rect.size() * pixels_per_point;
    let mut outlines = Vec::new();
    let mut fills = Vec::new();
    let mut probes = Vec::new();
    for marker in markers {
        let layer = &survey.layers[marker.point.layer];
        if layer.draw_on_top {
            continue;
        }
        let fill = layer_color(layer.color);
        let outer_px = (marker.radius + OUTLINE_WIDTH / 2.0) * pixels_per_point;
        let inner_px = (marker.radius - OUTLINE_WIDTH / 2.0).max(0.5) * pixels_per_point;
        let position = pulled_towards_camera(camera, marker.local, outer_px, size_px.y);
        outlines.push(MarkerDisc {
            position: position.to_array(),
            diameter_px: outer_px * 2.0,
            color: outline_color(fill).to_srgba_unmultiplied(),
        });
        fills.push(MarkerDisc {
            position: position.to_array(),
            diameter_px: inner_px * 2.0,
            color: fill.to_srgba_unmultiplied(),
        });

        let clip = view_projection * position.extend(1.0);
        let pixel = (marker.at - rect.min) * pixels_per_point;
        let on_view = (0.0..size_px.x).contains(&pixel.x) && (0.0..size_px.y).contains(&pixel.y);
        if clip.w > 1e-6 && on_view {
            probes.push(DepthProbe {
                key: probe_key(marker.point),
                pixel: [pixel.x as u32, pixel.y as u32],
                depth: clip.z / clip.w,
            });
        }
    }
    outlines.append(&mut fills);
    (outlines, probes)
}

/// Gives the renderer the markers of layers not drawn on top, for the next
/// draw of the 3D view in `area` seen by `camera`; see [`show`]. Called
/// before every draw of it, so markers turned back on top stop being drawn.
pub(crate) fn prepare(
    scene: &mut Scene<'_>,
    area: &ViewArea,
    camera: &OrbitCamera,
    footprint: Option<&Footprint>,
) {
    let survey = &*scene.survey;
    let any = survey
        .layers
        .iter()
        .any(|layer| layer.visible && !layer.draw_on_top);
    let (discs, probes) = if any {
        let view_projection = camera.view_projection(area.rect.aspect_ratio());
        let origin = scene.clouds.as_ref().a.info.origin;
        let markers = markers(survey, origin, view_projection, area.rect, footprint);
        occluded_discs(survey, &markers, camera, area.rect, area.pixels_per_point)
    } else {
        Default::default()
    };
    scene.viewports.main.set_markers(discs, probes);
}

/// Paints the survey points over the 3D view in `area`, seen by `camera`,
/// into its overlay slot: the markers of layers drawn on top, and for every
/// marker the cloud doesn't hide, its label and hover card. The selected
/// point's ring and label are always painted, hidden or not. Only those
/// inside `footprint` if given, as in Subcloud mode. A click on a marker
/// selects it if `can_select` (not while a subcloud tool has the view).
/// Returns whether the pointer is on a marker, whose card then shows rather
/// than the cloud point's under it.
///
/// Markers sit at their file's Z. If a cloud is drawn at height above
/// ground (`HeightKind::AboveGround`), its points no longer are, so the
/// markers float above them by the ground's elevation; that's left as it is.
pub(crate) fn show(
    ui: &egui::Ui,
    area: &ViewArea,
    camera: &OrbitCamera,
    scene: &mut Scene<'_>,
    footprint: Option<Footprint>,
    can_select: bool,
) -> bool {
    let survey = &mut *scene.survey;
    if survey.layers.is_empty() {
        return false;
    }
    let viewport = &scene.viewports.main;
    if viewport.is_probing() {
        // The probes' answers come back on a later frame.
        ui.ctx().request_repaint();
    }
    let view_projection = camera.view_projection(area.rect.aspect_ratio());
    let origin = scene.clouds.as_ref().a.info.origin;
    let markers = markers(
        survey,
        origin,
        view_projection,
        area.rect,
        footprint.as_ref(),
    );
    // Those not hidden by the cloud. Until its probe is answered, a marker
    // under the cloud counts as hidden.
    let seen: Vec<Marker> = markers
        .iter()
        .filter(|marker| {
            survey.layers[marker.point.layer].draw_on_top
                || viewport.marker_visible(probe_key(marker.point)) == Some(true)
        })
        .copied()
        .collect();

    let hovered = area
        .response
        .hover_pos()
        .and_then(|pointer| hit(&seen, pointer));
    if hovered.is_some() && can_select {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    // A click, not a drag: dragging still orbits.
    if can_select
        && area.response.clicked()
        && let Some(marker) = area
            .response
            .interact_pointer_pos()
            .and_then(|pointer| hit(&seen, pointer))
    {
        survey.select(marker.point, true);
    }

    let theme = scene.theme;
    let font = egui::TextStyle::Small.resolve(ui.style());
    let painter = ui.painter().with_clip_rect(area.rect);
    let mut shapes = Vec::new();
    let on_top = || {
        markers
            .iter()
            .filter(|marker| survey.layers[marker.point.layer].draw_on_top)
    };
    for marker in on_top() {
        let fill = layer_color(survey.layers[marker.point.layer].color);
        let radius = marker.radius + OUTLINE_WIDTH / 2.0;
        shapes.push(egui::Shape::circle_filled(
            marker.at,
            radius,
            outline_color(fill),
        ));
    }
    for marker in on_top() {
        let fill = layer_color(survey.layers[marker.point.layer].color);
        let radius = (marker.radius - OUTLINE_WIDTH / 2.0).max(0.5);
        shapes.push(egui::Shape::circle_filled(marker.at, radius, fill));
    }
    let selected = markers
        .iter()
        .find(|marker| survey.selected == Some(marker.point))
        .copied();
    // The selected point's label last, over the others.
    let labelled = seen
        .iter()
        .filter(|marker| {
            survey.layers[marker.point.layer].show_labels && survey.selected != Some(marker.point)
        })
        .chain(selected.iter());
    for marker in labelled {
        let is_selected = survey.selected == Some(marker.point);
        let layer = &survey.layers[marker.point.layer];
        let id = &layer.points[marker.point.index].id;
        // Clear of the selected point's ring.
        let ring = if is_selected {
            SELECTED_RING + 2.0
        } else {
            0.0
        };
        let at = marker.at + egui::vec2(marker.radius + ring + LABEL_GAP, 0.0);
        let galley = painter.layout_no_wrap(id.clone(), font.clone(), theme.colors.text);
        let pos = at - egui::vec2(0.0, galley.size().y / 2.0);
        let backing = Rect::from_min_size(pos, galley.size()).expand2(egui::vec2(3.0, 1.0));
        shapes.push(egui::Shape::rect_filled(backing, 3.0, theme.colors.overlay));
        shapes.push(egui::Shape::galley(pos, galley, theme.colors.text));
    }
    if let Some(marker) = selected {
        let fill = layer_color(survey.layers[marker.point.layer].color);
        let radius = marker.radius + SELECTED_RING;
        shapes.push(egui::Shape::circle_stroke(
            marker.at,
            radius,
            Stroke::new(4.0, outline_color(fill)),
        ));
        shapes.push(egui::Shape::circle_stroke(
            marker.at,
            radius,
            Stroke::new(2.0, fill),
        ));
    }
    if let Some(marker) = hovered
        && let Some(point) = survey.point(marker.point)
    {
        let [east, north, height] = point.position;
        let text = format!("{}\nE {east:.3}\nN {north:.3}\nH {height:.3}", point.id);
        let galley = painter.layout_no_wrap(text, font, theme.colors.text);
        // Below right of the marker, kept on the view.
        let size = galley.size();
        let mut pos = marker.at + egui::Vec2::splat(marker.radius + 8.0);
        pos.x = pos.x.min(area.rect.right() - size.x - 6.0);
        pos.y = pos.y.min(area.rect.bottom() - size.y - 6.0);
        let backing = Rect::from_min_size(pos, size).expand(5.0);
        shapes.push(egui::Shape::rect_filled(backing, 4.0, theme.colors.overlay));
        shapes.push(egui::Shape::galley(pos, galley, theme.colors.text));
    }
    painter.set(area.overlay_slot, egui::Shape::Vec(shapes));
    hovered.is_some()
}

pub(crate) fn layer_color([r, g, b]: [u8; 3]) -> Color32 {
    Color32::from_rgb(r, g, b)
}

/// A thin outline that stands off `fill`: white round a dark colour, black
/// round a light one.
fn outline_color(fill: Color32) -> Color32 {
    if relative_luminance(fill) > 0.4 {
        Color32::from_black_alpha(220)
    } else {
        Color32::from_white_alpha(230)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::camera::ViewPreset;
    use crate::survey_points::{SurveyLayer, SurveyPoint};

    fn rect() -> Rect {
        Rect::from_min_size(egui::pos2(10.0, 20.0), egui::vec2(200.0, 100.0))
    }

    fn point(id: &str, position: [f64; 3]) -> SurveyPoint {
        SurveyPoint {
            id: id.to_owned(),
            position,
            visible: true,
        }
    }

    /// A survey with one layer of `points`, in world coordinates around
    /// `ORIGIN`.
    fn survey(points: Vec<SurveyPoint>) -> Survey {
        let mut survey = Survey::default();
        survey.add(SurveyLayer::new("rover", points, 0));
        survey
    }

    const ORIGIN: [f64; 3] = [500_000.0, 5_400_000.0, 100.0];

    #[test]
    fn project_should_put_the_target_in_the_middle() {
        let camera = OrbitCamera::default();
        let at = project(camera.view_projection(2.0), rect(), Vec3::ZERO).unwrap();
        assert!(at.distance(rect().center()) < 1e-3, "{at:?}");
    }

    #[test]
    fn project_should_put_east_right_and_north_up_from_the_top() {
        let mut camera = OrbitCamera::default();
        camera.set_view(ViewPreset::Top);
        let view_projection = camera.view_projection(2.0);
        let east = project(view_projection, rect(), Vec3::X).unwrap();
        let north = project(view_projection, rect(), Vec3::Y).unwrap();
        assert!(east.x > rect().center().x, "{east:?}");
        assert!(north.y < rect().center().y, "{north:?}");
    }

    #[test]
    fn project_should_cull_points_behind_the_camera() {
        // Looking north from 100 m south, level: 1 km south is behind.
        let mut camera = OrbitCamera::default();
        camera.pitch = 0.0;
        let behind = project(
            camera.view_projection(2.0),
            rect(),
            Vec3::new(0.0, -1000.0, 0.0),
        );
        assert_eq!(behind, None);
    }

    #[test]
    fn markers_should_be_where_the_points_are_in_the_clouds_coordinates() {
        let camera = OrbitCamera::default();
        // On the origin: the camera's target, in the middle of the view.
        let survey = survey(vec![point("a", ORIGIN)]);
        let markers = markers(&survey, ORIGIN, camera.view_projection(2.0), rect(), None);
        assert_eq!(markers.len(), 1);
        assert!(markers[0].at.distance(rect().center()) < 1e-3);
        assert_eq!(markers[0].radius, survey.layers[0].marker_size / 2.0);
    }

    #[test]
    fn markers_should_leave_out_hidden_points_hidden_layers_and_the_off_screen() {
        let camera = OrbitCamera::default();
        let far_east = [ORIGIN[0] + 10_000.0, ORIGIN[1], ORIGIN[2]];
        let mut survey = survey(vec![
            point("shown", ORIGIN),
            point("hidden", ORIGIN),
            point("off screen", far_east),
        ]);
        survey.layers[0].points[1].visible = false;
        let view_projection = camera.view_projection(2.0);
        let shown = markers(&survey, ORIGIN, view_projection, rect(), None);
        let indexes: Vec<_> = shown.iter().map(|marker| marker.point.index).collect();
        assert_eq!(indexes, [0]);

        survey.layers[0].visible = false;
        assert!(markers(&survey, ORIGIN, view_projection, rect(), None).is_empty());
    }

    #[test]
    fn markers_should_keep_to_the_footprint() {
        let camera = OrbitCamera::default();
        let survey = survey(vec![
            point("in", ORIGIN),
            point("out", [ORIGIN[0] + 5.0, ORIGIN[1], ORIGIN[2]]),
        ]);
        let footprint = Footprint::Circle {
            centre: glam::Vec2::ZERO,
            radius: 2.0,
        };
        let shown = markers(
            &survey,
            ORIGIN,
            camera.view_projection(2.0),
            rect(),
            Some(&footprint),
        );
        let indexes: Vec<_> = shown.iter().map(|marker| marker.point.index).collect();
        assert_eq!(indexes, [0]);
    }

    #[test]
    fn hit_should_find_the_nearest_marker_under_the_pointer() {
        let marker = |index, x| Marker {
            point: PointRef { layer: 0, index },
            local: Vec3::ZERO,
            at: egui::pos2(x, 0.0),
            radius: 4.0,
        };
        let markers = [marker(0, 0.0), marker(1, 6.0)];
        assert_eq!(hit(&markers, egui::pos2(4.0, 0.0)).unwrap().point.index, 1);
        assert_eq!(hit(&markers, egui::pos2(-2.0, 0.0)).unwrap().point.index, 0);
        assert_eq!(hit(&markers, egui::pos2(0.0, 20.0)), None);
    }

    #[test]
    fn pulled_towards_camera_should_move_a_point_the_tolerance_towards_the_eye() {
        let camera = OrbitCamera::default();
        let pulled = pulled_towards_camera(&camera, Vec3::ZERO, 0.0, 100.0);
        assert!(
            (pulled.length() - OCCLUSION_TOLERANCE_M).abs() < 1e-4,
            "{pulled}"
        );
        let nearer = camera.eye().distance(Vec3::ZERO) - camera.eye().distance(pulled);
        assert!((nearer - OCCLUSION_TOLERANCE_M).abs() < 1e-4, "{nearer}");
    }

    #[test]
    fn pulled_towards_camera_should_add_the_markers_radius_in_metres() {
        // From the top, orthographic, 100 m tall in 100 px: 1 m a pixel.
        let mut camera = OrbitCamera::default();
        camera.set_view(ViewPreset::Top);
        camera.set_half_height(50.0);
        let pulled = pulled_towards_camera(&camera, Vec3::ZERO, 2.0, 100.0);
        let expected = Vec3::Z * (OCCLUSION_TOLERANCE_M + 2.0);
        assert!(pulled.distance(expected) < 1e-3, "{pulled}");

        // In perspective, by the pixel's size at the point's depth: the
        // view is 2 d tan(fov / 2) tall there.
        let camera = OrbitCamera::default();
        let height = 2.0 * camera.distance * (camera.fov_y * 0.5).tan();
        let pulled = pulled_towards_camera(&camera, Vec3::ZERO, 3.0, 100.0);
        let expected = OCCLUSION_TOLERANCE_M + 3.0 * height / 100.0;
        assert!((pulled.length() - expected).abs() < 1e-3, "{pulled}");
    }

    #[test]
    fn pulled_towards_camera_should_stop_halfway_to_a_perspective_eye() {
        let mut camera = OrbitCamera::default();
        camera.distance = 0.4;
        let pulled = pulled_towards_camera(&camera, Vec3::ZERO, 0.0, 100.0);
        assert!((pulled.length() - 0.2).abs() < 1e-4, "{pulled}");
    }

    /// Two layers of two points on the origin, the first drawn on top.
    fn two_layers() -> Survey {
        let mut survey = Survey::default();
        for (name, color) in [("on top", [255, 0, 0]), ("under", [0, 0, 255])] {
            let points = vec![point("a", ORIGIN), point("b", ORIGIN)];
            let mut layer = SurveyLayer::new(name, points, 0);
            layer.color = color;
            survey.add(layer);
        }
        survey.layers[1].draw_on_top = false;
        survey
    }

    #[test]
    fn occluded_discs_should_draw_only_layers_under_the_cloud_outlines_first() {
        let camera = OrbitCamera::default();
        let survey = two_layers();
        let markers = markers(&survey, ORIGIN, camera.view_projection(2.0), rect(), None);
        assert_eq!(markers.len(), 4);
        let (discs, probes) = occluded_discs(&survey, &markers, &camera, rect(), 2.0);

        let colors: Vec<_> = discs.iter().map(|disc| disc.color).collect();
        let white = Color32::from_white_alpha(230).to_srgba_unmultiplied();
        assert_eq!(
            colors,
            [white, white, [0, 0, 255, 255], [0, 0, 255, 255]],
            "the under layer's two outlines, then its two fills"
        );
        // The outline 0.75 points out from the marker's radius, the fill
        // 0.75 in, at 2 px a point.
        let radius = survey.layers[1].marker_size / 2.0;
        assert_eq!(discs[0].diameter_px, (radius + 0.75) * 2.0 * 2.0);
        assert_eq!(discs[2].diameter_px, (radius - 0.75) * 2.0 * 2.0);
        // Pulled towards the camera.
        let position = Vec3::from_array(discs[0].position);
        assert!(position.length() > OCCLUSION_TOLERANCE_M, "{position}");
        assert!(camera.eye().distance(position) < camera.distance);

        let keys: Vec<_> = probes.iter().map(|probe| probe.key).collect();
        assert_eq!(keys, [1 << 32, (1 << 32) | 1]);
        // The middle of a 400 × 200 px view.
        assert_eq!(probes[0].pixel, [200, 100]);
        // As deep as the pulled disc, so nearer than the point itself.
        let unpulled = camera.view_projection(2.0).project_point3(Vec3::ZERO).z;
        assert!(probes[0].depth < unpulled, "{} {unpulled}", probes[0].depth);
        assert!(probes[0].depth > 0.0);
    }

    #[test]
    fn occluded_discs_should_be_empty_when_every_layer_is_on_top() {
        let camera = OrbitCamera::default();
        let mut survey = two_layers();
        survey.layers[1].draw_on_top = true;
        let markers = markers(&survey, ORIGIN, camera.view_projection(2.0), rect(), None);
        let (discs, probes) = occluded_discs(&survey, &markers, &camera, rect(), 1.0);
        assert!(discs.is_empty());
        assert!(probes.is_empty());
    }
}
