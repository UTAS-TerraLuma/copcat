use std::f32::consts::{FRAC_PI_2, PI};

use glam::camera::rh::{proj, view};
use glam::{Mat4, Quat, Vec2, Vec3};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Projection {
    Perspective,
    /// No foreshortening: parallel lines stay parallel, which suits measuring
    /// and straight-on side or top views.
    Orthographic,
}

impl Projection {
    pub fn toggled(self) -> Self {
        match self {
            Self::Perspective => Self::Orthographic,
            Self::Orthographic => Self::Perspective,
        }
    }
}

/// Which way a camera's X and Y axes point, for its view presets and the
/// gizmo. Z is always up.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Axes {
    /// X east, Y north, as in projected coordinate systems.
    World,
    /// X along a transect from start to end, Y across it (to the left).
    /// `heading` is X's angle anticlockwise from east, in radians.
    Transect { heading: f32 },
    /// Turned with a circle or square plot: Y towards its rotate handle, X
    /// 90° clockwise from that, pointing `heading` from east.
    Plot { heading: f32 },
}

impl Axes {
    /// The angle X is turned from east.
    fn heading(self) -> f32 {
        match self {
            Self::World => 0.0,
            Self::Transect { heading } | Self::Plot { heading } => heading,
        }
    }

    /// A direction in these axes, as a world direction.
    pub fn to_world(self, local: Vec3) -> Vec3 {
        glam::Quat::from_rotation_z(self.heading()) * local
    }
}

/// Looking straight along one of a camera's axes (see `Axes`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewPreset {
    Top,
    Bottom,
    Front,
    Back,
    Left,
    Right,
}

impl ViewPreset {
    pub const ALL: [Self; 6] = [
        Self::Top,
        Self::Bottom,
        Self::Front,
        Self::Back,
        Self::Left,
        Self::Right,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Top => "Top",
            Self::Bottom => "Bottom",
            Self::Front => "Front",
            Self::Back => "Back",
            Self::Left => "Left",
            Self::Right => "Right",
        }
    }

    pub fn description(self, axes: Axes) -> &'static str {
        match (axes, self) {
            (Axes::World, Self::Top) => "From above, north up",
            (Axes::World, Self::Bottom) => "From below, north up",
            (Axes::World, Self::Front) => "From the south, looking north",
            (Axes::World, Self::Back) => "From the north, looking south",
            (Axes::World, Self::Left) => "From the west, looking east",
            (Axes::World, Self::Right) => "From the east, looking west",
            (Axes::Transect { .. }, Self::Top) => "From above, A on the left",
            (Axes::Transect { .. }, Self::Bottom) => "From below",
            (Axes::Transect { .. }, Self::Front) => "Side-on, A on the left",
            (Axes::Transect { .. }, Self::Back) => "Side-on from the other side, A on the right",
            (Axes::Transect { .. }, Self::Left) => "Along the transect from A, looking towards B",
            (Axes::Transect { .. }, Self::Right) => "Along the transect from B, looking towards A",
            (Axes::Plot { .. }, Self::Top) => "From above, the round handle at the top",
            (Axes::Plot { .. }, Self::Bottom) => "From below",
            (Axes::Plot { .. }, Self::Front) => "Side-on, looking the way the round handle points",
            (Axes::Plot { .. }, Self::Back) => "Side-on, looking back towards you",
            (Axes::Plot { .. }, Self::Left) => "Side-on from the left, looking right",
            (Axes::Plot { .. }, Self::Right) => "Side-on from the right, looking left",
        }
    }

    /// The `(yaw, pitch)` that puts the eye on this side of the target, in
    /// world axes.
    fn angles(self) -> (f32, f32) {
        match self {
            // Yaw only sets which way is up on screen when looking straight
            // down or up; these keep +Y at the top.
            Self::Top => (-FRAC_PI_2, FRAC_PI_2),
            Self::Bottom => (FRAC_PI_2, -FRAC_PI_2),
            Self::Front => (-FRAC_PI_2, 0.0),
            Self::Back => (FRAC_PI_2, 0.0),
            Self::Left => (PI, 0.0),
            Self::Right => (0.0, 0.0),
        }
    }
}

/// A camera that orbits around a target point, with Z up (the LiDAR convention).
#[derive(Clone)]
pub struct OrbitCamera {
    pub target: Vec3,
    /// Distance from the eye to the target. In orthographic mode it only
    /// sets the zoom, through `half_height`.
    pub distance: f32,
    /// Angle around the Z axis, in radians. 0 puts the eye on +X, looking along -X.
    pub yaw: f32,
    /// Angle above the XY plane, in radians, from -π/2 (below) to π/2 (above).
    pub pitch: f32,
    pub fov_y: f32,
    /// The axes `set_view` and the gizmo work in.
    pub axes: Axes,
    /// Private so every change goes through `set_projection`, `set_view` or
    /// `orbit`, which keep `projection_is_automatic` in step.
    projection: Projection,
    /// Switch to orthographic when snapping to an axis view, and back to
    /// perspective when orbiting away from it (Blender's "Auto Perspective").
    pub auto_orthographic: bool,
    /// The current orthographic projection came from `auto_orthographic`
    /// rather than the user, so orbiting should undo it.
    projection_is_automatic: bool,
    /// Radius of the loaded scene, used to choose clip planes.
    scene_radius: f32,
}

const ORBIT_RADIANS_PER_PIXEL: f32 = 0.005;
const ZOOM_PER_SCROLL_PIXEL: f32 = 0.002;
/// The closest the eye gets to the target, in metres.
const MIN_DISTANCE: f32 = 1e-3;

impl Default for OrbitCamera {
    fn default() -> Self {
        Self {
            target: Vec3::ZERO,
            distance: 100.0,
            yaw: -FRAC_PI_2,
            pitch: 0.5,
            fov_y: 45_f32.to_radians(),
            axes: Axes::World,
            projection: Projection::Perspective,
            auto_orthographic: true,
            projection_is_automatic: false,
            scene_radius: 100.0,
        }
    }
}

impl OrbitCamera {
    /// Points the camera at a bounding box so the whole box is in view.
    pub fn frame_bounds(&mut self, min: Vec3, max: Vec3) {
        self.frame_sphere((min + max) * 0.5, (max - min).length() * 0.5);
    }

    /// Points the camera at a sphere so all of it is in view, and sets the
    /// clip planes to cover it.
    pub fn frame_sphere(&mut self, centre: Vec3, radius: f32) {
        let radius = radius.max(1e-3);
        self.target = centre;
        self.scene_radius = radius;
        self.distance = radius / (self.fov_y * 0.5).sin();
    }

    pub fn projection(&self) -> Projection {
        self.projection
    }

    /// A projection the user chose, which orbiting leaves alone.
    pub fn set_projection(&mut self, projection: Projection) {
        self.projection = projection;
        self.projection_is_automatic = false;
    }

    /// Looks along an axis, switching to orthographic if `auto_orthographic`
    /// is on and the view is currently perspective.
    pub fn set_view(&mut self, preset: ViewPreset) {
        let (yaw, pitch) = preset.angles();
        // Turning the axes turns every preset with them.
        (self.yaw, self.pitch) = (yaw + self.axes.heading(), pitch);
        if self.auto_orthographic && self.projection == Projection::Perspective {
            self.projection = Projection::Orthographic;
            self.projection_is_automatic = true;
        }
    }

    /// Half the height of the view at the target, in world units. Orthographic
    /// mode shows this much at every depth, so switching projection keeps
    /// whatever is at the target the same size on screen.
    pub fn half_height(&self) -> f32 {
        self.distance * (self.fov_y * 0.5).tan()
    }

    /// Zooms so the view at the target is `half_height` tall (each way).
    pub fn set_half_height(&mut self, half_height: f32) {
        self.distance = (half_height / (self.fov_y * 0.5).tan()).max(1e-3);
    }

    pub fn eye(&self) -> Vec3 {
        self.target + self.backward() * self.distance
    }

    /// Unit vector from the target towards the eye.
    pub fn backward(&self) -> Vec3 {
        let (sin_yaw, cos_yaw) = self.yaw.sin_cos();
        let (sin_pitch, cos_pitch) = self.pitch.sin_cos();
        Vec3::new(cos_pitch * cos_yaw, cos_pitch * sin_yaw, sin_pitch)
    }

    /// Screen-up as a world direction. Tilting with the pitch, rather than
    /// always using +Z, keeps it valid when looking straight down.
    pub fn up(&self) -> Vec3 {
        let (sin_yaw, cos_yaw) = self.yaw.sin_cos();
        let (sin_pitch, cos_pitch) = self.pitch.sin_cos();
        Vec3::new(-sin_pitch * cos_yaw, -sin_pitch * sin_yaw, cos_pitch)
    }

    /// Screen-right as a world direction. Always horizontal.
    pub fn right(&self) -> Vec3 {
        let (sin_yaw, cos_yaw) = self.yaw.sin_cos();
        Vec3::new(-sin_yaw, cos_yaw, 0.0)
    }

    /// Near and far clip distances. In perspective they scale with distance so
    /// depth precision follows the zoom level. Orthographic depth is linear, so
    /// the near plane can sit behind the eye and nothing gets clipped up close.
    pub fn clip_planes(&self) -> (f32, f32) {
        let depth_range = self.scene_radius * 4.0;
        let near = match self.projection {
            Projection::Perspective => (self.distance * 0.01).max(1e-3),
            Projection::Orthographic => self.distance - depth_range,
        };
        (near, self.distance + depth_range)
    }

    /// World to view space: X right, Y up, looking along -Z.
    pub fn view_matrix(&self) -> Mat4 {
        view::look_at_mat4(self.eye(), self.target, self.up())
    }

    pub fn view_projection(&self, aspect: f32) -> Mat4 {
        let (near, far) = self.clip_planes();
        // glam's "directx" convention (depth 0..1, Y up) is also wgpu's.
        let projection = match self.projection {
            Projection::Perspective => proj::directx::perspective(self.fov_y, aspect, near, far),
            Projection::Orthographic => {
                let half_height = self.half_height();
                let half_width = half_height * aspect;
                proj::directx::orthographic(
                    -half_width,
                    half_width,
                    -half_height,
                    half_height,
                    near,
                    far,
                )
            }
        };
        projection * self.view_matrix()
    }

    /// Rotates around the target from a mouse drag, in screen pixels.
    pub fn orbit(&mut self, drag: Vec2) {
        if drag == Vec2::ZERO {
            return;
        }
        // Rotating away from an axis view undoes its automatic orthographic.
        if self.projection_is_automatic {
            self.set_projection(Projection::Perspective);
        }
        self.yaw -= drag.x * ORBIT_RADIANS_PER_PIXEL;
        self.pitch = (self.pitch + drag.y * ORBIT_RADIANS_PER_PIXEL).clamp(-FRAC_PI_2, FRAC_PI_2);
    }

    /// Slides the target so the scene follows the cursor.
    pub fn pan(&mut self, drag: Vec2, viewport_height: f32) {
        let world_per_pixel = 2.0 * self.half_height() / viewport_height;
        self.target += (-drag.x * self.right() + drag.y * self.up()) * world_per_pixel;
    }

    /// Moves towards or away from the target. Positive `scroll` zooms in.
    pub fn zoom(&mut self, scroll: f32) {
        self.distance *= (-scroll * ZOOM_PER_SCROLL_PIXEL).exp();
        self.distance = self.distance.max(MIN_DISTANCE);
    }

    /// How far in front of the eye `point` is, along the line of sight.
    pub fn depth_of(&self, point: Vec3) -> f32 {
        (self.eye() - point).dot(self.backward())
    }

    /// Where `ray` (through the view, away from the eye) is as deep as the
    /// target: on the plane through the target facing the camera. The
    /// target if the ray runs along that plane.
    pub fn at_target_depth(&self, ray: crate::pick::Ray) -> Vec3 {
        let backward = self.backward();
        let towards = -ray.direction.dot(backward);
        if towards < 1e-6 {
            return self.target;
        }
        ray.origin + ray.direction * ((ray.origin - self.target).dot(backward) / towards)
    }

    /// Slides the target along the line of sight to `pivot`'s depth,
    /// without changing what's on screen, so orbiting, zooming and panning
    /// work at the depth of what's under the pointer rather than wherever
    /// the target was left.
    ///
    /// In perspective the eye stays put and the distance becomes the
    /// pivot's depth. In orthographic the distance (the zoom) stays and the
    /// eye moves with the target, which nothing on screen shows; and in a
    /// tilted view the target goes level with the pivot instead, so the
    /// grid lies at the pivot's height, if that's no further than the
    /// scene's radius from its depth.
    pub fn anchor_at(&mut self, pivot: Vec3) {
        let backward = self.backward();
        let to_depth = (pivot - self.target).dot(backward);
        match self.projection {
            Projection::Perspective => {
                let distance = self.distance - to_depth;
                if distance > MIN_DISTANCE {
                    self.target += backward * to_depth;
                    self.distance = distance;
                }
            }
            Projection::Orthographic => {
                let to_level = (backward.z.abs() > crate::grid::LEVEL_TOLERANCE)
                    .then(|| (pivot.z - self.target.z) / backward.z)
                    .filter(|to_level| (to_level - to_depth).abs() <= self.scene_radius);
                self.target += backward * to_level.unwrap_or(to_depth);
            }
        }
    }

    /// Rotates around `pivot` from a mouse drag, as `orbit` does around the
    /// target: `pivot` stays where it is on screen. Call [`Self::anchor_at`]
    /// with it first, when the drag starts, so nothing jumps.
    pub fn orbit_about(&mut self, pivot: Vec3, drag: Vec2) {
        if drag == Vec2::ZERO {
            return;
        }
        let before = self.rotation();
        let offset = self.target - pivot;
        self.orbit(drag);
        // The turn the camera made, eye, target and all, about the pivot.
        let turn = self.rotation() * before.inverse();
        self.target = pivot + turn * offset;
        // Keeps the target level with the pivot in orthographic, for the grid.
        self.anchor_at(pivot);
    }

    /// Zooms like `zoom`, but towards `point` rather than the target, so
    /// whatever is at `point` stays where it is on screen, in either
    /// projection.
    pub fn zoom_towards(&mut self, point: Vec3, scroll: f32) {
        if scroll == 0.0 {
            return;
        }
        self.anchor_at(point);
        let before = self.distance;
        self.zoom(scroll);
        // Scaling eye and target alike about `point` keeps the direction to
        // it (perspective) and its offset in view widths (orthographic).
        self.target = point + (self.target - point) * (self.distance / before);
    }

    /// Turns the camera's X (towards the eye), Y (right) and Z (up) into
    /// world directions: `backward`, `right` and `up`.
    fn rotation(&self) -> Quat {
        Quat::from_rotation_z(self.yaw) * Quat::from_rotation_y(-self.pitch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ASPECT: f32 = 16.0 / 9.0;

    fn assert_close(actual: Vec3, expected: Vec3) {
        assert!(actual.abs_diff_eq(expected, 1e-3), "{actual} != {expected}");
    }

    #[test]
    fn frame_bounds_should_keep_every_box_corner_on_screen() {
        // Autzen's bounds relative to its octree centre.
        let min = Vec3::new(-2327.8, -2327.8, -2327.8);
        let max = Vec3::new(1098.2, 2327.8, -2118.6);
        for projection in [Projection::Perspective, Projection::Orthographic] {
            let mut camera = OrbitCamera {
                projection,
                ..OrbitCamera::default()
            };
            camera.frame_bounds(min, max);

            let view_proj = camera.view_projection(ASPECT);
            for i in 0..8 {
                let corner = Vec3::select(
                    glam::BVec3::new(i & 1 != 0, i & 2 != 0, i & 4 != 0),
                    max,
                    min,
                );
                let ndc = view_proj.project_point3(corner);
                assert!(
                    ndc.x.abs() <= 1.0 && ndc.y.abs() <= 1.0 && (0.0..=1.0).contains(&ndc.z),
                    "{projection:?}: {corner} projects to {ndc}"
                );
            }
        }
    }

    #[test]
    fn top_view_should_look_straight_down_with_north_up() {
        let mut camera = OrbitCamera::default();
        camera.set_view(ViewPreset::Top);
        assert_close(camera.eye(), Vec3::new(0.0, 0.0, camera.distance));

        let view_proj = camera.view_projection(1.0);
        let north = view_proj.project_point3(Vec3::Y);
        let east = view_proj.project_point3(Vec3::X);
        assert!(north.y > 0.0 && north.x.abs() < 1e-4, "north at {north}");
        assert!(east.x > 0.0 && east.y.abs() < 1e-4, "east at {east}");
    }

    #[test]
    fn side_views_should_put_the_eye_on_their_side() {
        let cases = [
            (ViewPreset::Front, Vec3::NEG_Y),
            (ViewPreset::Back, Vec3::Y),
            (ViewPreset::Left, Vec3::NEG_X),
            (ViewPreset::Right, Vec3::X),
            (ViewPreset::Bottom, Vec3::NEG_Z),
        ];
        for (preset, side) in cases {
            let mut camera = OrbitCamera::default();
            camera.set_view(preset);
            assert_close(camera.eye(), side * camera.distance);
        }
    }

    #[test]
    fn switching_projection_should_keep_the_target_plane_the_same_size() {
        let mut camera = OrbitCamera::default();
        // A point one metre right of the target, in the plane facing the camera.
        let beside_target = camera.target + camera.right();
        let perspective = camera.view_projection(ASPECT).project_point3(beside_target);
        camera.set_projection(Projection::Orthographic);
        let orthographic = camera.view_projection(ASPECT).project_point3(beside_target);
        assert!((perspective.x - orthographic.x).abs() < 1e-4);
    }

    #[test]
    fn axis_view_should_be_orthographic_until_orbited_away() {
        let mut camera = OrbitCamera::default();
        camera.set_view(ViewPreset::Front);
        assert_eq!(camera.projection(), Projection::Orthographic);
        camera.orbit(Vec2::new(10.0, 0.0));
        assert_eq!(camera.projection(), Projection::Perspective);
    }

    #[test]
    fn orbit_should_keep_orthographic_the_user_chose() {
        let mut camera = OrbitCamera::default();
        camera.set_projection(Projection::Orthographic);
        camera.set_view(ViewPreset::Top);
        camera.orbit(Vec2::new(10.0, 0.0));
        assert_eq!(camera.projection(), Projection::Orthographic);
    }

    #[test]
    fn orbit_should_keep_orthographic_chosen_after_an_axis_view() {
        let mut camera = OrbitCamera::default();
        camera.set_view(ViewPreset::Top);
        // Choosing it again makes it the user's choice, not an automatic one.
        camera.set_projection(Projection::Orthographic);
        camera.orbit(Vec2::new(10.0, 0.0));
        assert_eq!(camera.projection(), Projection::Orthographic);
    }

    #[test]
    fn axis_view_should_stay_perspective_with_auto_orthographic_off() {
        let mut camera = OrbitCamera {
            auto_orthographic: false,
            ..OrbitCamera::default()
        };
        camera.set_view(ViewPreset::Top);
        assert_eq!(camera.projection(), Projection::Perspective);
    }

    #[test]
    fn front_view_in_transect_axes_should_look_across_the_transect() {
        // A transect heading north-east.
        let along = Vec2::new(1.0, 1.0).normalize();
        let mut camera = OrbitCamera {
            axes: Axes::Transect {
                heading: along.y.atan2(along.x),
            },
            ..OrbitCamera::default()
        };
        camera.set_view(ViewPreset::Front);

        // The eye is on the right of the line (-Y in transect axes)...
        assert_close(camera.eye(), -along.perp().extend(0.0) * camera.distance);
        // ...so the transect runs left to right across the screen.
        let ahead = camera
            .view_projection(1.0)
            .project_point3(along.extend(0.0));
        assert!(ahead.x > 0.0 && ahead.y.abs() < 1e-4, "{ahead}");
    }

    /// Where `point` is on screen, in NDC, and how deep (0 near, 1 far).
    fn on_screen(camera: &OrbitCamera, point: Vec3) -> Vec3 {
        camera.view_projection(ASPECT).project_point3(point)
    }

    /// Cameras to try: perspective and orthographic, from above and tilted,
    /// zoomed far in near the edge of a 100 × 60 × 25 m cloud.
    fn zoomed_in_cameras() -> Vec<OrbitCamera> {
        let mut cameras = Vec::new();
        for projection in [Projection::Perspective, Projection::Orthographic] {
            for preset in [Some(ViewPreset::Top), None] {
                let mut camera = OrbitCamera::default();
                camera.frame_bounds(Vec3::new(0.0, 0.0, 100.0), Vec3::new(100.0, 60.0, 125.0));
                camera.set_projection(projection);
                if let Some(preset) = preset {
                    camera.set_view(preset);
                }
                camera.set_half_height(3.0);
                camera.target = Vec3::new(97.0, 30.0, camera.target.z);
                cameras.push(camera);
            }
        }
        cameras
    }

    /// A point on the ground off to one side of the view, as the pointer
    /// would pick it: 1 m north-east of the middle, 4.5 m below the target.
    fn pivot_of(camera: &OrbitCamera) -> Vec3 {
        let ray =
            crate::pick::ray_through(camera.view_projection(ASPECT), Vec2::new(0.3, 0.2)).unwrap();
        crate::pick::hit_level(ray, 108.0)
            .map(|at| at.extend(108.0))
            .unwrap_or(camera.target)
    }

    #[test]
    fn anchoring_should_change_nothing_on_screen() {
        for mut camera in zoomed_in_cameras() {
            let pivot = pivot_of(&camera);
            let elsewhere = [
                pivot,
                Vec3::new(90.0, 25.0, 120.0),
                Vec3::new(99.0, 33.0, 101.0),
            ];
            let before = elsewhere.map(|point| on_screen(&camera, point));
            camera.anchor_at(pivot);
            for (point, before) in elsewhere.into_iter().zip(before) {
                let after = on_screen(&camera, point);
                assert!(
                    after.truncate().abs_diff_eq(before.truncate(), 1e-4),
                    "{:?}: {point} moved from {before} to {after}",
                    camera.projection()
                );
                // Whatever was between the clip planes still is.
                let drawn = |ndc: Vec3| (0.0..=1.0).contains(&ndc.z);
                assert!(!drawn(before) || drawn(after), "{point} clipped: {after}");
            }
            // The target is as deep as the pivot, or in orthographic level
            // with it, where the grid then lies.
            match camera.projection() {
                Projection::Perspective => {
                    assert!((camera.depth_of(pivot) - camera.distance).abs() < 1e-3);
                }
                Projection::Orthographic => assert!((camera.target.z - pivot.z).abs() < 1e-3),
            }
        }
    }

    #[test]
    fn orbiting_about_a_pivot_should_keep_it_still_on_screen() {
        for mut camera in zoomed_in_cameras() {
            let pivot = pivot_of(&camera);
            let before = on_screen(&camera, pivot);
            camera.anchor_at(pivot);
            for drag in [
                Vec2::new(0.0, -20.0),
                Vec2::new(35.0, 10.0),
                Vec2::new(-5.0, 40.0),
            ] {
                camera.orbit_about(pivot, drag);
                let after = on_screen(&camera, pivot);
                assert!(
                    after.truncate().abs_diff_eq(before.truncate(), 1e-3),
                    "{:?}: the pivot moved from {before} to {after}",
                    camera.projection()
                );
                assert!((0.0..=1.0).contains(&after.z), "clipped: {after}");
            }
            if camera.projection() == Projection::Orthographic {
                assert!(
                    (camera.target.z - pivot.z).abs() < 1e-3,
                    "the grid's height"
                );
            }
        }
    }

    #[test]
    fn orbiting_about_a_pivot_should_turn_like_orbiting_about_the_target() {
        let mut about_pivot = OrbitCamera::default();
        let mut about_target = about_pivot.clone();
        let pivot = Vec3::new(10.0, -5.0, 3.0);
        about_pivot.anchor_at(pivot);
        about_pivot.orbit_about(pivot, Vec2::new(25.0, -12.0));
        about_target.orbit(Vec2::new(25.0, -12.0));
        assert_eq!(about_pivot.yaw, about_target.yaw);
        assert_eq!(about_pivot.pitch, about_target.pitch);
        assert_eq!(about_pivot.projection(), about_target.projection());
    }

    #[test]
    fn orbiting_from_an_automatic_top_view_should_keep_the_ground_under_the_pointer() {
        // The complaint: from the top view (orthographic because it's an
        // axis view), zoomed in near the cloud's edge, a small drag swung
        // the view and switched to perspective with the eye a few metres
        // above the target, which was at the middle of the cloud's height.
        let mut camera = zoomed_in_cameras()
            .into_iter()
            .find(|camera| camera.projection() == Projection::Orthographic && camera.pitch > 1.5)
            .unwrap();
        camera.projection_is_automatic = true;
        let pivot = pivot_of(&camera);
        let before = on_screen(&camera, pivot);
        camera.anchor_at(pivot);
        camera.orbit_about(pivot, Vec2::new(0.0, -20.0));
        assert_eq!(camera.projection(), Projection::Perspective);
        let after = on_screen(&camera, pivot);
        assert!(
            after.truncate().abs_diff_eq(before.truncate(), 1e-3),
            "{before} {after}"
        );
        // The ground there is as big on screen as it was: the eye is as
        // far from it as the orthographic zoom showed.
        let beside = pivot + camera.right();
        let width = on_screen(&camera, beside).x - after.x;
        let mut flat = camera.clone();
        flat.set_projection(Projection::Orthographic);
        let flat_width = on_screen(&flat, beside).x - on_screen(&flat, pivot).x;
        assert!((width - flat_width).abs() < 1e-3, "{width} {flat_width}");
    }

    #[test]
    fn zooming_towards_a_point_should_keep_it_still_on_screen() {
        for mut camera in zoomed_in_cameras() {
            let point = pivot_of(&camera);
            let before = on_screen(&camera, point);
            for scroll in [120.0, 360.0, -500.0, 2000.0] {
                camera.zoom_towards(point, scroll);
                let after = on_screen(&camera, point);
                assert!(
                    after.truncate().abs_diff_eq(before.truncate(), 1e-3),
                    "{:?} after {scroll}: {before} -> {after}",
                    camera.projection()
                );
                assert!((0.0..=1.0).contains(&after.z), "clipped: {after}");
            }
        }
    }

    #[test]
    fn zooming_towards_the_target_should_zoom_as_before() {
        let mut towards = OrbitCamera::default();
        let mut plain = towards.clone();
        towards.zoom_towards(towards.target, 240.0);
        plain.zoom(240.0);
        assert_close(towards.target, plain.target);
        assert!((towards.distance - plain.distance).abs() < 1e-3);
    }

    #[test]
    fn panning_after_anchoring_should_drag_the_point_grabbed_with_the_pointer() {
        let mut camera = OrbitCamera::default();
        let viewport_height = 600.0;
        // Nearer than the target: it moves more pixels for each metre the
        // camera pans than the target does.
        let grabbed = camera.target + camera.backward() * 60.0 + camera.right() * 5.0;
        let before = on_screen(&camera, grabbed);
        camera.anchor_at(grabbed);
        let drag = Vec2::new(40.0, -25.0);
        camera.pan(drag, viewport_height);
        let after = on_screen(&camera, grabbed);
        // NDC is 2 across the view's height, and its width.
        let pixels = Vec2::new(viewport_height * ASPECT, viewport_height) / 2.0;
        let moved = (after - before).truncate() * pixels;
        // Screen Y runs down, NDC Y up.
        assert!(
            moved.abs_diff_eq(Vec2::new(drag.x, -drag.y), 1e-2),
            "{moved}"
        );
    }

    #[test]
    fn at_target_depth_should_meet_the_plane_through_the_target() {
        for projection in [Projection::Perspective, Projection::Orthographic] {
            let mut camera = OrbitCamera::default();
            camera.set_projection(projection);
            let ray =
                crate::pick::ray_through(camera.view_projection(ASPECT), Vec2::new(0.4, -0.3))
                    .unwrap();
            let at = camera.at_target_depth(ray);
            assert!(
                (camera.depth_of(at) - camera.distance).abs() < 1e-2,
                "{projection:?}"
            );
            let ndc = on_screen(&camera, at);
            assert!(
                ndc.truncate().abs_diff_eq(Vec2::new(0.4, -0.3), 1e-4),
                "{ndc}"
            );
        }
    }

    #[test]
    fn axes_to_world_should_turn_x_to_the_heading() {
        let axes = Axes::Transect { heading: FRAC_PI_2 };
        assert_close(axes.to_world(Vec3::X), Vec3::Y);
        assert_close(axes.to_world(Vec3::Z), Vec3::Z);
    }
}
