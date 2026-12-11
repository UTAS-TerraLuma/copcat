//! Measuring distances and heights between points, as pure functions: the
//! geometry of a segment (its length, how far it runs across the ground,
//! how far it rises), holding Shift to make one level or plumb, where a
//! click on empty space lands in an orthographic view, the measurements
//! themselves, and how they're written out.
//!
//! Points are kept in the file's coordinates, as `f64`, so they stay put
//! whichever cloud is shown and wherever the frame moves; the measure tool
//! (`app::measure_tool`) draws them relative to the frame's origin.

use glam::{DVec3, Vec3};

use crate::pick::Ray;

/// Lengths this long or longer are given to the centimetre; shorter ones to
/// the millimetre.
const CENTIMETRES_FROM_M: f64 = 10.0;

/// What a segment from one point to another measures, in metres.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SegmentStats {
    /// Straight from one end to the other.
    pub distance: f64,
    /// Across the ground: the distance seen from above.
    pub horizontal: f64,
    /// How far the end is above the start: negative going down.
    pub dz: f64,
}

impl SegmentStats {
    pub fn between(from: DVec3, to: DVec3) -> Self {
        let delta = to - from;
        Self {
            distance: delta.length(),
            horizontal: delta.truncate().length(),
            dz: delta.z,
        }
    }

    /// The angle above level, in degrees: negative going down, ±90 straight
    /// up or down. `None` for two points in the same place.
    pub fn slope_degrees(&self) -> Option<f64> {
        (self.distance > 0.0).then(|| self.dz.atan2(self.horizontal).to_degrees())
    }
}

/// A length in metres: to the millimetre below 10 m, to the centimetre from
/// there.
pub fn format_length(metres: f64) -> String {
    if metres.abs() < CENTIMETRES_FROM_M {
        format!("{metres:.3} m")
    } else {
        format!("{metres:.2} m")
    }
}

/// A height difference, as [`format_length`] with its sign always shown.
pub fn format_signed(metres: f64) -> String {
    let length = format_length(metres.abs());
    // Rounded to nothing, it has no sign.
    if length
        .trim_end_matches(" m")
        .chars()
        .all(|c| c == '0' || c == '.')
    {
        return length;
    }
    let sign = if metres < 0.0 { '-' } else { '+' };
    format!("{sign}{length}")
}

/// An angle in degrees, to a tenth.
pub fn format_slope(degrees: f64) -> String {
    format!("{degrees:.1}°")
}

/// Which way Shift made a segment run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Constraint {
    /// Level: the end at the start's height. A width.
    Horizontal,
    /// Plumb: the end straight above or below the start. A height.
    Vertical,
}

/// `to` moved so the segment from `from` is level or plumb, whichever it's
/// nearer: plumb if it rises more than it runs across, else level.
pub fn constrain(from: DVec3, to: DVec3) -> (DVec3, Constraint) {
    let stats = SegmentStats::between(from, to);
    if stats.dz.abs() > stats.horizontal {
        (DVec3::new(from.x, from.y, to.z), Constraint::Vertical)
    } else {
        (DVec3::new(to.x, to.y, from.z), Constraint::Horizontal)
    }
}

/// Where `ray` meets the plane through `through` facing `normal`, or `None`
/// if it runs along the plane. Either side of the ray's origin counts: in
/// an orthographic view the ray is a line of sight, and its near plane may
/// be in front of the plane or behind it.
///
/// With `normal` the camera's backward direction this is a free point in an
/// orthographic view: as deep as `through`, wherever on screen the pointer
/// is, so empty space in a side view can be measured across.
pub fn on_plane(ray: Ray, through: Vec3, normal: Vec3) -> Option<Vec3> {
    let towards = ray.direction.dot(normal);
    if towards.abs() < 1e-6 {
        return None;
    }
    let t = (through - ray.origin).dot(normal) / towards;
    let point = ray.origin + ray.direction * t;
    point.is_finite().then_some(point)
}

/// A local point (relative to `origin`) in the file's coordinates.
pub fn to_world(local: Vec3, origin: [f64; 3]) -> DVec3 {
    DVec3::from_array(origin) + local.as_dvec3()
}

/// A point in the file's coordinates relative to `origin`, to draw.
pub fn to_local(world: DVec3, origin: [f64; 3]) -> Vec3 {
    (world - DVec3::from_array(origin)).as_vec3()
}

/// One measurement: points joined in order, two or more once finished.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Measurement {
    /// In the file's coordinates.
    pub points: Vec<DVec3>,
}

impl Measurement {
    /// Each segment's ends, in order.
    pub fn segments(&self) -> impl Iterator<Item = (DVec3, DVec3)> + '_ {
        self.points.windows(2).map(|pair| (pair[0], pair[1]))
    }

    /// Each segment's stats, in order.
    pub fn stats(&self) -> impl Iterator<Item = SegmentStats> + '_ {
        self.segments()
            .map(|(from, to)| SegmentStats::between(from, to))
    }

    /// The length of the whole line, segment after segment.
    pub fn total(&self) -> f64 {
        self.stats().map(|stats| stats.distance).sum()
    }

    /// The whole line from its first point to its last: for one segment,
    /// that segment's.
    pub fn overall(&self) -> Option<SegmentStats> {
        Some(SegmentStats::between(
            *self.points.first()?,
            *self.points.last()?,
        ))
    }

    /// Tab-separated text, a header and then a row per segment: its number,
    /// its ends in the file's coordinates at full precision, and what it
    /// measures in metres (and degrees), then a total row for more than one
    /// segment.
    pub fn tsv(&self) -> String {
        let mut lines = vec![
            [
                "segment",
                "from_x",
                "from_y",
                "from_z",
                "to_x",
                "to_y",
                "to_z",
                "distance_m",
                "horizontal_m",
                "dz_m",
                "slope_deg",
            ]
            .join("\t"),
        ];
        let slope = |stats: &SegmentStats| {
            stats
                .slope_degrees()
                .map_or_else(String::new, |degrees| format!("{degrees:.2}"))
        };
        let values = |stats: &SegmentStats| {
            format!(
                "{:.4}\t{:.4}\t{:.4}\t{}",
                stats.distance,
                stats.horizontal,
                stats.dz,
                slope(stats)
            )
        };
        for (index, (from, to)) in self.segments().enumerate() {
            let stats = SegmentStats::between(from, to);
            lines.push(format!(
                "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
                index + 1,
                from.x,
                from.y,
                from.z,
                to.x,
                to.y,
                to.z,
                values(&stats)
            ));
        }
        if self.points.len() > 2
            && let Some(overall) = self.overall()
        {
            let horizontal: f64 = self.stats().map(|stats| stats.horizontal).sum();
            lines.push(format!(
                "total\t\t\t\t\t\t\t{:.4}\t{horizontal:.4}\t{:.4}\t",
                self.total(),
                overall.dz
            ));
        }
        let mut text = lines.join("\n");
        text.push('\n');
        text
    }
}

/// Every measurement made, and the one being made.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Measurements {
    pub finished: Vec<Measurement>,
    /// The points placed so far of the measurement being made, if any.
    pub active: Vec<DVec3>,
}

impl Measurements {
    /// Adds a point to the measurement being made, starting one if there's
    /// none. A point where the last one is is left out: it would make a
    /// segment of nothing.
    pub fn add(&mut self, point: DVec3) {
        if self.active.last() != Some(&point) {
            self.active.push(point);
        }
    }

    /// Finishes the measurement being made, keeping it if it has a segment.
    /// The next point starts a new one.
    pub fn finish(&mut self) {
        let points = std::mem::take(&mut self.active);
        if points.len() >= 2 {
            self.finished.push(Measurement { points });
        }
    }

    /// Takes away the last point placed: of the measurement being made, or
    /// if there's none, of the last one finished, which is then being made
    /// again.
    pub fn undo(&mut self) {
        if self.active.is_empty()
            && let Some(last) = self.finished.pop()
        {
            self.active = last.points;
        }
        self.active.pop();
    }

    pub fn clear(&mut self) {
        self.finished.clear();
        self.active.clear();
    }

    pub fn is_empty(&self) -> bool {
        self.finished.is_empty() && self.active.is_empty()
    }

    /// The measurements to list: those finished, then the one being made if
    /// it has a segment yet.
    pub fn listed(&self) -> Vec<Measurement> {
        let mut listed = self.finished.clone();
        if self.active.len() >= 2 {
            listed.push(Measurement {
                points: self.active.clone(),
            });
        }
        listed
    }

    /// Removes the measurement at `index` of [`Self::listed`].
    pub fn remove(&mut self, index: usize) {
        if index < self.finished.len() {
            self.finished.remove(index);
        } else if index == self.finished.len() {
            self.active.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::camera::{OrbitCamera, Projection, ViewPreset};
    use crate::pick;

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    #[test]
    fn stats_should_split_a_segment_into_across_and_up() {
        let stats = SegmentStats::between(DVec3::new(1.0, 2.0, 3.0), DVec3::new(4.0, 6.0, 15.0));
        assert!(close(stats.horizontal, 5.0), "{stats:?}");
        assert!(close(stats.dz, 12.0));
        assert!(close(stats.distance, 13.0));
        let slope = stats.slope_degrees().unwrap();
        assert!(close(slope, 12f64.atan2(5.0).to_degrees()), "{slope}");
    }

    #[test]
    fn stats_should_sign_the_height_and_slope_going_down() {
        let stats = SegmentStats::between(DVec3::new(0.0, 0.0, 10.0), DVec3::new(3.0, 0.0, 7.0));
        assert!(close(stats.dz, -3.0));
        assert!(close(stats.slope_degrees().unwrap(), -45.0));
        let plumb = SegmentStats::between(DVec3::ZERO, DVec3::new(0.0, 0.0, -2.0));
        assert!(close(plumb.slope_degrees().unwrap(), -90.0));
        assert_eq!(
            SegmentStats::between(DVec3::ONE, DVec3::ONE).slope_degrees(),
            None
        );
    }

    #[test]
    fn stats_should_keep_millimetres_far_from_zero() {
        // A UTM northing: f32 would lose the millimetres.
        let from = DVec3::new(500_000.001, 5_400_000.002, 100.003);
        let to = DVec3::new(500_000.001, 5_400_000.002, 100.010);
        let stats = SegmentStats::between(from, to);
        assert!((stats.dz - 0.007).abs() < 1e-9, "{stats:?}");
    }

    #[test]
    fn lengths_should_be_millimetres_below_ten_metres_and_centimetres_above() {
        assert_eq!(format_length(0.0), "0.000 m");
        assert_eq!(format_length(9.8765), "9.877 m");
        assert_eq!(format_length(10.0), "10.00 m");
        assert_eq!(format_length(123.456), "123.46 m");
    }

    #[test]
    fn height_differences_should_always_show_their_sign() {
        assert_eq!(format_signed(7.0), "+7.000 m");
        assert_eq!(format_signed(-0.25), "-0.250 m");
        assert_eq!(format_signed(-12.345), "-12.35 m");
        assert_eq!(format_signed(0.0), "0.000 m");
        assert_eq!(format_signed(-0.0001), "0.000 m");
        assert_eq!(format_slope(-12.345), "-12.3°");
    }

    #[test]
    fn constrain_should_make_a_steep_segment_plumb_and_a_shallow_one_level() {
        let from = DVec3::new(10.0, 20.0, 100.0);
        let (steep, how) = constrain(from, DVec3::new(11.0, 21.0, 109.0));
        assert_eq!(how, Constraint::Vertical);
        assert_eq!(steep, DVec3::new(10.0, 20.0, 109.0));
        let stats = SegmentStats::between(from, steep);
        assert_eq!(stats.horizontal, 0.0);
        assert!(close(stats.distance, 9.0));

        let (shallow, how) = constrain(from, DVec3::new(16.0, 28.0, 101.0));
        assert_eq!(how, Constraint::Horizontal);
        assert_eq!(shallow, DVec3::new(16.0, 28.0, 100.0));
        assert!(close(SegmentStats::between(from, shallow).distance, 10.0));
    }

    #[test]
    fn on_plane_should_meet_the_plane_facing_the_viewer() {
        let ray = Ray {
            origin: Vec3::new(0.0, -100.0, 5.0),
            direction: Vec3::Y,
        };
        let at = on_plane(ray, Vec3::new(3.0, 7.0, -2.0), Vec3::NEG_Y).unwrap();
        assert!(at.abs_diff_eq(Vec3::new(0.0, 7.0, 5.0), 1e-5), "{at}");
        // Behind the ray's origin too.
        let at = on_plane(ray, Vec3::new(0.0, -150.0, 0.0), Vec3::NEG_Y).unwrap();
        assert!(at.abs_diff_eq(Vec3::new(0.0, -150.0, 5.0), 1e-4), "{at}");
        // Along the plane: nowhere.
        assert_eq!(on_plane(ray, Vec3::ZERO, Vec3::X), None);
    }

    /// A free point in an orthographic side view lands as deep as the point
    /// it's measured from, so the segment is what the screen shows: across
    /// is a width, up is a height.
    #[test]
    fn free_points_in_a_side_view_should_measure_what_the_screen_shows() {
        let mut camera = OrbitCamera::default();
        camera.frame_sphere(Vec3::new(10.0, 20.0, 5.0), 30.0);
        camera.set_view(ViewPreset::Front);
        camera.set_projection(Projection::Orthographic);
        let aspect = 1.5;
        let view_projection = camera.view_projection(aspect);
        let from = Vec3::new(4.0, 27.0, 3.0);
        let ndc = view_projection.project_point3(from).truncate();
        let free = |ndc: glam::Vec2| {
            let ray = pick::ray_through(view_projection, ndc).unwrap();
            on_plane(ray, from, camera.backward()).unwrap()
        };
        // The pointer on `from` itself gives `from`.
        assert!(free(ndc).abs_diff_eq(from, 1e-3), "{}", free(ndc));
        // A view `2 h` tall: 0.25 up in NDC is 0.25 h up, whatever the depth.
        let half_height = camera.half_height();
        let up = free(ndc + glam::Vec2::new(0.0, 0.25));
        let stats = SegmentStats::between(from.as_dvec3(), up.as_dvec3());
        assert!(
            (stats.dz - f64::from(0.25 * half_height)).abs() < 1e-3,
            "{stats:?}"
        );
        assert!(stats.horizontal < 1e-3, "{stats:?}");
        let right = free(ndc + glam::Vec2::new(0.5, 0.0));
        let stats = SegmentStats::between(from.as_dvec3(), right.as_dvec3());
        let across = f64::from(0.5 * half_height * aspect);
        assert!((stats.horizontal - across).abs() < 1e-3, "{stats:?}");
        assert!(stats.dz.abs() < 1e-3, "{stats:?}");
    }

    #[test]
    fn world_and_local_should_round_trip_in_f64() {
        let origin = [500_050.0, 5_400_030.0, 112.5];
        let world = to_world(Vec3::new(1.25, -2.5, 8.0), origin);
        assert_eq!(world, DVec3::new(500_051.25, 5_400_027.5, 120.5));
        assert_eq!(to_local(world, origin), Vec3::new(1.25, -2.5, 8.0));
    }

    fn polyline() -> Measurement {
        Measurement {
            points: vec![
                DVec3::new(0.0, 0.0, 0.0),
                DVec3::new(3.0, 4.0, 0.0),
                DVec3::new(3.0, 4.0, 2.5),
            ],
        }
    }

    #[test]
    fn a_polyline_should_total_its_segments() {
        let line = polyline();
        assert!(close(line.total(), 7.5));
        let overall = line.overall().unwrap();
        assert!(close(overall.dz, 2.5));
        assert!(close(overall.horizontal, 5.0));
    }

    #[test]
    fn tsv_should_give_each_segment_at_full_precision_then_the_total() {
        let mut line = polyline();
        line.points[0] = DVec3::new(500_000.123456789, 5_400_000.5, 101.25);
        let text = line.tsv();
        let rows: Vec<Vec<&str>> = text
            .lines()
            .map(|line| line.split('\t').collect())
            .collect();
        assert_eq!(rows.len(), 4, "{text}");
        assert!(rows.iter().all(|row| row.len() == 11), "{text}");
        assert_eq!(rows[0][0], "segment");
        assert_eq!(
            rows[1][..4],
            ["1", "500000.123456789", "5400000.5", "101.25"]
        );
        assert_eq!(rows[2][0], "2");
        assert_eq!(rows[2][9], "2.5000");
        assert_eq!(rows[2][10], "90.00");
        assert_eq!(rows[3][0], "total");
        assert!(text.ends_with('\n'));
        // One segment: no total.
        line.points.pop();
        assert_eq!(line.tsv().lines().count(), 2);
    }

    #[test]
    fn measurements_should_finish_undo_and_clear() {
        let mut measurements = Measurements::default();
        let [a, b, c] = [DVec3::ZERO, DVec3::X, DVec3::Y];
        measurements.add(a);
        // A point on the last one adds nothing.
        measurements.add(a);
        assert_eq!(measurements.active, [a]);
        assert!(measurements.listed().is_empty(), "no segment yet");
        measurements.add(b);
        assert_eq!(measurements.listed().len(), 1, "listed while being made");
        measurements.finish();
        assert_eq!(measurements.finished.len(), 1);
        assert!(measurements.active.is_empty());
        // A lone point isn't kept.
        measurements.add(c);
        measurements.finish();
        assert_eq!(measurements.finished.len(), 1);

        // Undo with nothing being made takes the last point of the last one,
        // which is being made again.
        measurements.undo();
        assert!(measurements.finished.is_empty());
        assert_eq!(measurements.active, [a]);
        measurements.undo();
        assert!(measurements.is_empty());
        measurements.undo();
        assert!(measurements.is_empty());

        measurements.add(a);
        measurements.add(b);
        measurements.finish();
        measurements.add(c);
        measurements.add(a);
        assert_eq!(measurements.listed().len(), 2);
        measurements.remove(1);
        assert!(measurements.active.is_empty());
        measurements.remove(0);
        assert!(measurements.is_empty());
        measurements.add(a);
        measurements.clear();
        assert!(measurements.is_empty());
    }
}
