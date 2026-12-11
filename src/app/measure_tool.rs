//! The measure tool, over either mode's 3D view: click to place a point,
//! click again for the next, joined by a line labelled with its length;
//! double-click or Enter finishes a measurement, Backspace takes back the
//! last point, Shift makes a segment level or plumb, and Esc (or the
//! command again) puts the tool down. A click that doesn't drag places a
//! point; a drag still moves the camera.
//!
//! A click lands on the cloud point under the pointer, as the renderer last
//! picked it ([`crate::renderer::Viewport::pick`]); with none there, in an
//! orthographic view on the plane facing the viewer through the last point
//! placed (or the camera's target), and in perspective nowhere. The geometry
//! is in [`crate::measure`].
//!
//! Measurements are kept in the file's coordinates, drawn relative to the
//! frame's origin, and painted by egui over the image, so the cloud never
//! hides them and saved images leave them out. They're listed in the
//! panel's Measurements section.

use eframe::egui::{self, Color32, CursorIcon, Key, Modifiers, Pos2, Rect, Stroke};
use glam::{DVec3, Mat4, Vec2};

use crate::camera::{OrbitCamera, Projection};
use crate::measure::{self, Constraint, Measurement, Measurements, SegmentStats};
use crate::pick;
use crate::renderer::Viewport;
use crate::theme::Theme;

use super::commands::Command;
use super::scene::ViewArea;
use super::survey_overlay::project;
use super::tool_strip::{Icon, STRIP_RESERVED_WIDTH, icon_button};

/// The lines' colour: amber, with a dark halo, so it reads on light and dark
/// backgrounds and over any colouring of the points.
const INK: Color32 = Color32::from_rgb(255, 190, 20);
const HALO: Color32 = Color32::from_black_alpha(190);
/// How near a segment the pointer is to hover it, in points.
const HOVER_SLOP: f32 = 5.0;
/// The ring round the point a click would snap to, in points.
const SNAP_RING: f32 = 6.0;
/// How far below and right of the pointer the readout sits, in points.
const READOUT_OFFSET: f32 = 16.0;

/// The tool, and every measurement made. Measurements last until cleared
/// or the viewer closes, whether the tool is on or not.
#[derive(Debug, Default)]
pub(crate) struct MeasureTool {
    on: bool,
    pub(crate) measurements: Measurements,
    /// A click whose point is still being picked.
    pending: Option<PendingClick>,
}

#[derive(Clone, Copy, Debug)]
struct PendingClick {
    at: Pos2,
    shift: bool,
}

/// Where a click puts a point, in the file's coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Spot {
    /// On the cloud point under the pointer.
    Snapped(DVec3),
    /// In empty space in an orthographic view.
    Free(DVec3),
}

impl Spot {
    fn point(self) -> DVec3 {
        match self {
            Self::Snapped(point) | Self::Free(point) => point,
        }
    }

    fn moved_to(self, point: DVec3) -> Self {
        match self {
            Self::Snapped(_) => Self::Snapped(point),
            Self::Free(_) => Self::Free(point),
        }
    }
}

/// What's under the pointer for the tool.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Found {
    Spot(Spot, Option<Constraint>),
    /// The point under the pointer is still being picked.
    Waiting,
    /// No point, and nowhere to put one (perspective, off the cloud).
    Nothing,
}

/// The 3D view the tool works over this frame.
pub(crate) struct MeasureView<'a> {
    pub(crate) area: &'a ViewArea,
    pub(crate) camera: &'a OrbitCamera,
    pub(crate) viewport: &'a Viewport,
    /// The frame's origin, which local coordinates are relative to.
    pub(crate) origin: [f64; 3],
}

impl MeasureView<'_> {
    fn view_projection(&self) -> Mat4 {
        self.camera.view_projection(self.area.rect.aspect_ratio())
    }

    /// Where the point at `world` is on screen, if it's in front.
    fn screen(&self, world: DVec3) -> Option<Pos2> {
        let local = measure::to_local(world, self.origin);
        project(self.view_projection(), self.area.rect, local)
    }
}

impl MeasureTool {
    pub(crate) fn is_on(&self) -> bool {
        self.on
    }

    pub(crate) fn start(&mut self) {
        self.on = true;
    }

    /// Puts the tool down, keeping the measurement being made if it has a
    /// segment.
    pub(crate) fn stop(&mut self) {
        self.on = false;
        self.pending = None;
        self.measurements.finish();
    }

    pub(crate) fn clear(&mut self) {
        self.measurements.clear();
        self.pending = None;
    }

    /// Handles the keys, and clicks on the view, while the tool is on.
    pub(crate) fn interact(&mut self, ui: &egui::Ui, view: &MeasureView<'_>) {
        if !self.on {
            return;
        }
        if !ui.ctx().text_edit_focused() {
            let (escape, enter, backspace) = ui.input_mut(|input| {
                (
                    input.consume_key(Modifiers::NONE, Key::Escape),
                    input.consume_key(Modifiers::NONE, Key::Enter),
                    input.consume_key(Modifiers::NONE, Key::Backspace),
                )
            });
            if escape {
                self.stop();
                return;
            }
            if enter {
                self.place_pending(view, false);
                self.measurements.finish();
            }
            if backspace {
                self.pending = None;
                self.measurements.undo();
            }
        }
        let response = &view.area.response;
        if response.hovered() {
            ui.ctx().set_cursor_icon(CursorIcon::Crosshair);
        }
        if response.double_clicked() {
            // Its first click placed the point.
            self.place_pending(view, false);
            self.measurements.finish();
        } else if response.clicked()
            && let Some(at) = response.interact_pointer_pos()
        {
            self.place_pending(view, false);
            let shift = ui.input(|input| input.modifiers.shift);
            self.pending = Some(PendingClick { at, shift });
        }
        self.place_pending(view, true);
        if self.pending.is_some() {
            ui.ctx().request_repaint();
        }
    }

    /// Places the point of the click waiting for its pick, if it's back, or
    /// whatever is there now unless `wait`.
    fn place_pending(&mut self, view: &MeasureView<'_>, wait: bool) {
        let Some(click) = self.pending else { return };
        match self.find(view, click.at, click.shift, wait) {
            Found::Waiting => return,
            Found::Spot(spot, _) => self.measurements.add(spot.point()),
            Found::Nothing => {}
        }
        self.pending = None;
    }

    /// Where a click at `at` puts a point, Shift held if `shift`. If `wait`,
    /// a point being picked under it is waited for, rather than falling
    /// back to empty space.
    fn find(&self, view: &MeasureView<'_>, at: Pos2, shift: bool, wait: bool) -> Found {
        let rect = view.area.rect;
        let view_projection = view.view_projection();
        let size_px = Vec2::new(rect.width(), rect.height()) * view.area.pixels_per_point;
        let offset = at - rect.min;
        let pointer_px = Vec2::new(offset.x, offset.y) * view.area.pixels_per_point;
        let picking = wait && view.viewport.is_picking();
        let hit = view
            .viewport
            .pick()
            .and_then(|pick| pick.under(view_projection, size_px, pointer_px));
        let last = self.measurements.active.last().copied();
        let spot = match hit {
            // Its values are read back a frame after the rest: the point
            // itself, rather than where the pointer's ray meets its disc.
            Some(hit) => match &hit.point {
                Some(point) => Spot::Snapped(measure::to_world(point.position, view.origin)),
                None if picking => return Found::Waiting,
                None => Spot::Snapped(measure::to_world(hit.surface, view.origin)),
            },
            None if picking => return Found::Waiting,
            None if view.camera.projection() == Projection::Orthographic => {
                let through = last.map_or(view.camera.target, |point| {
                    measure::to_local(point, view.origin)
                });
                let ndc = pick::to_ndc(
                    Vec2::new(offset.x, offset.y),
                    Vec2::new(rect.width(), rect.height()),
                );
                let Some(point) = pick::ray_through(view_projection, ndc)
                    .and_then(|ray| measure::on_plane(ray, through, view.camera.backward()))
                else {
                    return Found::Nothing;
                };
                Spot::Free(measure::to_world(point, view.origin))
            }
            None => return Found::Nothing,
        };
        match last.filter(|_| shift) {
            Some(from) => {
                let (point, constraint) = measure::constrain(from, spot.point());
                Found::Spot(spot.moved_to(point), Some(constraint))
            }
            None => Found::Spot(spot, None),
        }
    }

    /// Paints the measurements over the view, and while the tool is on, a
    /// hint, the point a click would place with a line to it from the last
    /// one, and a readout of what's measured. Returns whether the tool is
    /// on, so the hover card stays out of its way.
    pub(crate) fn paint(&self, ui: &egui::Ui, view: &MeasureView<'_>, theme: &Theme) -> bool {
        let area = view.area;
        let painter = ui.painter().with_clip_rect(area.rect);
        let font = egui::TextStyle::Small.resolve(ui.style());
        let pointer = area
            .response
            .hover_pos()
            .filter(|_| !ui.input(|input| input.pointer.any_down()));

        let found = match pointer {
            Some(at) if self.on => {
                let shift = ui.input(|input| input.modifiers.shift);
                self.find(view, at, shift, false)
            }
            _ => Found::Nothing,
        };
        let rubber_band = match (found, self.measurements.active.last()) {
            (Found::Spot(spot, constraint), Some(&from)) => Some((from, spot, constraint)),
            _ => None,
        };

        // The segment under the pointer, while nothing is being drawn.
        let listed = self.measurements.listed();
        let hovered = match (pointer, rubber_band) {
            (Some(at), None) if self.on => hovered_segment(view, &listed, at),
            _ => None,
        };

        for (index, measurement) in listed.iter().enumerate() {
            let highlight = hovered.map(|(listed, _)| listed) == Some(index);
            paint_line(&painter, view, measurement, highlight, &font, theme);
        }
        // The points of a measurement just started.
        if self.measurements.active.len() == 1
            && let Some(at) = view.screen(self.measurements.active[0])
        {
            paint_point(&painter, at);
        }

        if !self.on {
            return false;
        }
        paint_hint(&painter, area.rect, view.camera.projection(), &font, theme);

        let Some(pointer) = pointer else { return true };
        let readout = if let Some((from, spot, constraint)) = rubber_band {
            if let (Some(a), Some(b)) = (view.screen(from), view.screen(spot.point())) {
                paint_segment(&painter, a, b, 1.5);
            }
            paint_spot(&painter, view, spot);
            let stats = SegmentStats::between(from, spot.point());
            let mut points = self.measurements.active.clone();
            points.push(spot.point());
            let total = Measurement { points }.total();
            let mut text = segment_text(&stats);
            if self.measurements.active.len() > 1 {
                text.push_str(&format!("\nTotal {}", measure::format_length(total)));
            }
            match constraint {
                Some(Constraint::Horizontal) => text.push_str("\nLevel (Shift)"),
                Some(Constraint::Vertical) => text.push_str("\nPlumb (Shift)"),
                None => {}
            }
            Some((text, theme.colors.text))
        } else if let Some((index, segment)) = hovered {
            let stats = listed[index].stats().nth(segment).expect("hovered");
            Some((
                format!("Measurement {}\n{}", index + 1, segment_text(&stats)),
                theme.colors.text,
            ))
        } else {
            match found {
                Found::Spot(spot, _) => {
                    paint_spot(&painter, view, spot);
                    let [east, north, height] = spot.point().to_array();
                    let what = match spot {
                        Spot::Snapped(_) => "Point",
                        Spot::Free(_) => "Free point",
                    };
                    Some((
                        format!("{what}\nE {east:.3}\nN {north:.3}\nH {height:.3}"),
                        theme.colors.text,
                    ))
                }
                // Perspective, off the cloud: say so faintly.
                Found::Nothing | Found::Waiting => Some((
                    "No point under the pointer".to_owned(),
                    theme.colors.text_tertiary,
                )),
            }
        };
        if let Some((text, color)) = readout {
            show_readout(ui, area, pointer, text, color, theme);
        }
        true
    }
}

/// A segment's distance, how far across and up, and its slope.
fn segment_text(stats: &SegmentStats) -> String {
    let mut text = format!(
        "Distance {}\nHorizontal {}\nΔZ {}",
        measure::format_length(stats.distance),
        measure::format_length(stats.horizontal),
        measure::format_signed(stats.dz),
    );
    if let Some(slope) = stats.slope_degrees() {
        text.push_str(&format!("\nSlope {}", measure::format_slope(slope)));
    }
    text
}

/// The measurement (its index in `listed`) and segment nearest `pointer`, if
/// the pointer's on one.
fn hovered_segment(
    view: &MeasureView<'_>,
    listed: &[Measurement],
    pointer: Pos2,
) -> Option<(usize, usize)> {
    listed
        .iter()
        .enumerate()
        .flat_map(|(index, measurement)| {
            measurement
                .segments()
                .enumerate()
                .filter_map(move |(segment, (from, to))| {
                    let (a, b) = (view.screen(from)?, view.screen(to)?);
                    let distance = distance_to_segment(pointer, a, b);
                    (distance <= HOVER_SLOP).then_some(((index, segment), distance))
                })
        })
        .min_by(|(_, a), (_, b)| a.total_cmp(b))
        .map(|(at, _)| at)
}

/// How far `p` is from the segment `a`–`b`, on screen.
fn distance_to_segment(p: Pos2, a: Pos2, b: Pos2) -> f32 {
    let along = b - a;
    let length_sq = along.length_sq();
    let t = if length_sq > 0.0 {
        ((p - a).dot(along) / length_sq).clamp(0.0, 1.0)
    } else {
        0.0
    };
    p.distance(a + along * t)
}

/// A measurement's segments, each labelled with its length, and from the
/// second on, the length so far.
fn paint_line(
    painter: &egui::Painter,
    view: &MeasureView<'_>,
    measurement: &Measurement,
    highlight: bool,
    font: &egui::FontId,
    theme: &Theme,
) {
    let width = if highlight { 3.0 } else { 2.0 };
    let mut total = 0.0;
    for (index, (from, to)) in measurement.segments().enumerate() {
        let stats = SegmentStats::between(from, to);
        total += stats.distance;
        let (Some(a), Some(b)) = (view.screen(from), view.screen(to)) else {
            continue;
        };
        paint_segment(painter, a, b, width);
        let mut label = measure::format_length(stats.distance);
        if index > 0 {
            label.push_str(&format!(" · Σ {}", measure::format_length(total)));
        }
        paint_label(painter, a + (b - a) * 0.5, label, font, theme);
    }
    for point in &measurement.points {
        if let Some(at) = view.screen(*point) {
            paint_point(painter, at);
        }
    }
}

fn paint_segment(painter: &egui::Painter, a: Pos2, b: Pos2, width: f32) {
    painter.line_segment([a, b], Stroke::new(width + 2.0, HALO));
    painter.line_segment([a, b], Stroke::new(width, INK));
}

fn paint_point(painter: &egui::Painter, at: Pos2) {
    painter.circle_filled(at, 4.0, HALO);
    painter.circle_filled(at, 3.0, INK);
}

/// A label on a backing, centred on `at`.
fn paint_label(
    painter: &egui::Painter,
    at: Pos2,
    text: String,
    font: &egui::FontId,
    theme: &Theme,
) {
    let galley = painter.layout_no_wrap(text, font.clone(), theme.colors.text);
    let pos = at - galley.size() / 2.0;
    let backing = Rect::from_min_size(pos, galley.size()).expand2(egui::vec2(4.0, 2.0));
    painter.rect(
        backing,
        3.0,
        theme.colors.overlay,
        Stroke::new(1.0, INK),
        egui::StrokeKind::Outside,
    );
    painter.galley(pos, galley, theme.colors.text);
}

/// Where a click would put a point: a ring round a cloud point, or a small
/// cross in empty space.
fn paint_spot(painter: &egui::Painter, view: &MeasureView<'_>, spot: Spot) {
    let Some(at) = view.screen(spot.point()) else {
        return;
    };
    match spot {
        Spot::Snapped(_) => {
            painter.circle_stroke(at, SNAP_RING, Stroke::new(3.5, HALO));
            painter.circle_stroke(at, SNAP_RING, Stroke::new(1.5, INK));
        }
        Spot::Free(_) => {
            for (a, b) in [
                (egui::vec2(-5.0, 0.0), egui::vec2(5.0, 0.0)),
                (egui::vec2(0.0, -5.0), egui::vec2(0.0, 5.0)),
            ] {
                painter.line_segment([at + a, at + b], Stroke::new(3.5, HALO));
                painter.line_segment([at + a, at + b], Stroke::new(1.5, INK));
            }
        }
    }
}

/// How to use the tool, over the top of the view right of the tools' strip.
fn paint_hint(
    painter: &egui::Painter,
    rect: Rect,
    projection: Projection,
    font: &egui::FontId,
    theme: &Theme,
) {
    let mut hint = "Click: add a point · Double-click or Enter: finish · Backspace: undo · \
                    Shift: level or plumb · Esc: done"
        .to_owned();
    if projection == Projection::Perspective {
        hint.push_str("\nSnaps to points; in orthographic, empty space can be measured too");
    }
    let text_pos = rect.left_top() + egui::vec2(STRIP_RESERVED_WIDTH + 12.0, 12.0);
    let galley = painter.layout_no_wrap(hint, font.clone(), theme.colors.text);
    let backing = Rect::from_min_size(text_pos, galley.size()).expand(6.0);
    painter.rect_filled(backing, 4.0, theme.colors.overlay);
    painter.galley(text_pos, galley, theme.colors.text);
}

/// The readout beside the pointer, in place of the hover card: a label in
/// an area of its own, so screen readers (and UI tests) can read it.
fn show_readout(
    ui: &egui::Ui,
    area: &ViewArea,
    pointer: Pos2,
    text: String,
    color: Color32,
    theme: &Theme,
) {
    let font = egui::TextStyle::Small.resolve(ui.style());
    let size = ui
        .painter()
        .layout_no_wrap(text.clone(), font.clone(), color)
        .size();
    let mut pos = pointer + egui::Vec2::splat(READOUT_OFFSET);
    pos.x = pos.x.min(area.rect.right() - size.x - 6.0);
    pos.y = pos.y.min(area.rect.bottom() - size.y - 6.0);
    let backing = Rect::from_min_size(pos, size).expand(5.0);
    egui::Area::new(area.response.id.with("measure_readout"))
        .order(egui::Order::Tooltip)
        .fixed_pos(backing.min)
        .interactable(false)
        .show(ui.ctx(), |ui| {
            egui::Frame::NONE
                .fill(theme.colors.overlay)
                .corner_radius(4.0)
                .inner_margin(5.0)
                .show(ui, |ui| {
                    let text = egui::RichText::new(text).font(font).color(color);
                    ui.add(egui::Label::new(text).extend().selectable(false));
                });
        });
}

/// The Measurements section's rows: each measurement's length, what it
/// measures, a Copy button putting it on the clipboard as tab-separated
/// text, and a button to delete it; then Clear all.
pub(crate) fn measurements_ui(
    ui: &mut egui::Ui,
    theme: &Theme,
    tool: &mut MeasureTool,
    commands: &mut Vec<Command>,
) {
    let mut remove = None;
    for (index, measurement) in tool.measurements.listed().iter().enumerate() {
        let name = format!("Measurement {}", index + 1);
        ui.horizontal(|ui| {
            ui.label(&name);
            ui.strong(measure::format_length(measurement.total()));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let side = ui.spacing().interact_size.y;
                if icon_button(ui, theme, side, Icon::Close, &format!("Delete {name}"))
                    .on_hover_text("Delete this measurement")
                    .clicked()
                {
                    remove = Some(index);
                }
                if ui
                    .button("Copy")
                    .on_hover_text(
                        "Copy each segment's ends (in the file's coordinates) and what it \
                         measures, as tab-separated text",
                    )
                    .clicked()
                {
                    ui.ctx().copy_text(measurement.tsv());
                }
            });
        });
        let segments = measurement.points.len() - 1;
        if let Some(overall) = measurement.overall() {
            let detail = if segments == 1 {
                let mut detail = format!(
                    "Horizontal {} · ΔZ {}",
                    measure::format_length(overall.horizontal),
                    measure::format_signed(overall.dz)
                );
                if let Some(slope) = overall.slope_degrees() {
                    detail.push_str(&format!(" · {}", measure::format_slope(slope)));
                }
                detail
            } else {
                format!(
                    "{segments} segments · ΔZ {} end to end",
                    measure::format_signed(overall.dz)
                )
            };
            ui.weak(detail);
        }
    }
    if let Some(index) = remove {
        tool.measurements.remove(index);
    }
    if ui.button("Clear all").clicked() {
        commands.push(Command::ClearMeasurements);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distance_to_segment_should_measure_to_the_nearest_point_on_it() {
        let (a, b) = (Pos2::new(0.0, 0.0), Pos2::new(10.0, 0.0));
        assert_eq!(distance_to_segment(Pos2::new(5.0, 3.0), a, b), 3.0);
        assert_eq!(distance_to_segment(Pos2::new(-4.0, 3.0), a, b), 5.0);
        assert_eq!(distance_to_segment(Pos2::new(1.0, 1.0), a, a), 2f32.sqrt());
    }

    #[test]
    fn segment_text_should_give_distance_across_up_and_slope() {
        let stats = SegmentStats::between(DVec3::ZERO, DVec3::new(3.0, 4.0, -5.0));
        assert_eq!(
            segment_text(&stats),
            "Distance 7.071 m\nHorizontal 5.000 m\nΔZ -5.000 m\nSlope -45.0°"
        );
    }

    #[test]
    fn stopping_should_keep_the_measurement_being_made() {
        let mut tool = MeasureTool::default();
        tool.start();
        tool.measurements.add(DVec3::ZERO);
        tool.measurements.add(DVec3::X);
        tool.stop();
        assert!(!tool.is_on());
        assert_eq!(tool.measurements.finished.len(), 1);
        tool.clear();
        assert!(tool.measurements.is_empty());
    }
}
