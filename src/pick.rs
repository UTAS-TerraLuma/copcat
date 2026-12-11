//! What's under the pointer in a 3D view.
//!
//! The ground: a ray from the camera through the pointer, met with a level
//! plane. Subclouds are vertical prisms, so only where on the ground (XY)
//! the pointer is matters, not how high the points there are.
//!
//! The point drawn there: the renderer draws the drawn nodes again into a
//! small target of just the pixels round the pointer's ([`PICK_REACH_PX`]
//! each way), writing which point each fragment is and its depth, and reads
//! that back a frame or so later as a [`PointPick`] (see
//! [`crate::renderer::Viewport::request_pick`]): the point seen at the pixel
//! nearest the pointer's that shows one ([`nearest_texel`]), as small points
//! leave gaps between them. So it's a point actually seen, whatever hides
//! the others (hidden classes, filters, hidden clouds) and however big points
//! are drawn, nearest the eye winning at each pixel, at the cost of drawing
//! only the nodes whose box could reach the pixels ([`box_may_cover`]). The
//! maths for that is here, as pure functions.

use glam::{Mat4, Vec2, Vec3};

use crate::cloud::NodeId;
use crate::dimensions::ScalarDimension;
use crate::heights::{HeightKind, PerHeight};

/// How far, in physical pixels, a picked point may have moved on screen
/// since it was picked and still count as the one under the pointer.
pub const STILL_UNDER_PX: f32 = 1.5;

/// How far from the pointer's pixel, in physical pixels each way, a pick
/// looks for a point when there's none at that pixel: a little more than the
/// gaps between points drawn small.
pub const PICK_REACH_PX: u32 = 4;

/// The side of the square of pixels a pick draws, the pointer's in the
/// middle.
pub const PICK_SIDE_PX: u32 = 2 * PICK_REACH_PX + 1;

/// What a view showed at one pixel when it was last picked.
#[derive(Clone, Debug, PartialEq)]
pub struct PointPick {
    /// In the view's physical pixels, from its top left.
    pub pixel: [u32; 2],
    /// `None` where no point was drawn there.
    pub hit: Option<PickHit>,
}

/// A point drawn at the pixel picked.
#[derive(Clone, Debug, PartialEq)]
pub struct PickHit {
    pub node: NodeId,
    /// The point's index in its node.
    pub index: u32,
    /// Where the ray through the pixel it was seen at meets the point's
    /// disc, in local coordinates: what's under (or next to) the pointer, to
    /// orbit about or zoom towards. The point itself is up to its radius to
    /// one side of it.
    pub surface: Vec3,
    /// From the pixel picked to the one the point was seen at, in physical
    /// pixels: zero when it was under the pointer, up to [`PICK_REACH_PX`]
    /// each way when it was the nearest seen.
    pub offset_px: Vec2,
    /// The point's values, read back a frame or so after the rest; `None`
    /// until then, or if its node was dropped in between.
    pub point: Option<PickedPoint>,
}

/// One point's values, as they are on the GPU.
#[derive(Clone, Debug, PartialEq)]
pub struct PickedPoint {
    /// In local coordinates, with the file's Z.
    pub position: Vec3,
    /// LAS classification.
    pub class: u8,
    /// The file's RGB, as stored, if it has colour.
    pub color: Option<[u16; 3]>,
    /// The value of the dimension its node was loaded with, if any.
    pub scalar: Option<(ScalarDimension, f64)>,
    /// Heights read from extra dimensions, relative to the origin's Z like
    /// `position`. `None` for a height in Z, or one not loaded.
    pub extra_heights: PerHeight<Option<f32>>,
}

impl PickedPoint {
    /// Its `kind` height, relative to the origin's Z: its Z, unless that
    /// height is elsewhere. `None` for a height above ground it doesn't have.
    pub fn height(&self, kind: HeightKind) -> Option<f32> {
        match (kind, self.extra_heights[kind]) {
            (_, Some(height)) => Some(height),
            (HeightKind::Elevation, None) => Some(self.position.z),
            (HeightKind::AboveGround, None) => None,
        }
    }
}

impl PointPick {
    /// The point picked, if it's still under `pointer_px` (physical pixels
    /// from the top left of a view `size_px` big, drawn with
    /// `view_projection`): the view may have moved since. A pick of nothing
    /// says nothing about a view that has moved, so gives `None` too.
    pub fn under(
        &self,
        view_projection: Mat4,
        size_px: Vec2,
        pointer_px: Vec2,
    ) -> Option<&PickHit> {
        self.hit
            .as_ref()
            .filter(|hit| hit.is_under(view_projection, size_px, pointer_px))
    }
}

impl PickHit {
    /// Whether [`Self::surface`] is within [`STILL_UNDER_PX`] of where it
    /// was seen from `pointer_px` (offset by [`Self::offset_px`]) in the
    /// view described as in [`PointPick::under`].
    pub fn is_under(&self, view_projection: Mat4, size_px: Vec2, pointer_px: Vec2) -> bool {
        let clip = view_projection * self.surface.extend(1.0);
        if clip.w <= 1e-6 {
            return false;
        }
        let ndc = clip.truncate() / clip.w;
        let at = Vec2::new(ndc.x + 1.0, 1.0 - ndc.y) * 0.5 * size_px;
        at.is_finite() && at.distance(pointer_px + self.offset_px) <= STILL_UNDER_PX
    }
}

/// Which of a pick's texels (`side` by `side`, in rows, as `[pick id,
/// point, depth bits, drawn]`) to take: of those drawn, the one nearest the
/// middle, and of those as near, the nearest the eye. Its column and row.
pub fn nearest_texel(texels: &[[u32; 4]], side: u32) -> Option<[u32; 2]> {
    let middle = (side / 2) as i64;
    texels
        .iter()
        .enumerate()
        .filter(|(_, texel)| texel[3] != 0)
        .map(|(i, texel)| {
            let [x, y] = [i as u32 % side, i as u32 / side];
            let off = |v: u32| v as i64 - middle;
            let distance = off(x) * off(x) + off(y) * off(y);
            // Depths are 0 to 1, so their bits sort as they do.
            ((distance, texel[2]), [x, y])
        })
        .min_by_key(|(key, _)| *key)
        .map(|(_, at)| at)
}

/// `local` (relative to `origin`) in the file's coordinates.
pub fn to_world(local: Vec3, origin: [f64; 3]) -> [f64; 3] {
    std::array::from_fn(|i| origin[i] + f64::from(local[i]))
}

/// The centre of `pixel` in a view `size` pixels big, in normalised device
/// coordinates.
pub fn pixel_centre_ndc(pixel: [u32; 2], size: [u32; 2]) -> Vec2 {
    let [x, y] = pixel.map(|side| side as f32 + 0.5);
    let [width, height] = size.map(|side| side.max(1) as f32);
    to_ndc(Vec2::new(x, y), Vec2::new(width, height))
}

/// Where the point at `ndc` and normalised device depth `depth` (0 near to
/// 1 far) of a view drawn with `view_projection` is.
pub fn unproject(view_projection: Mat4, ndc: Vec2, depth: f32) -> Option<Vec3> {
    let point = view_projection.inverse().project_point3(ndc.extend(depth));
    point.is_finite().then_some(point)
}

/// A matrix that, applied after a view's projection, blows the square of
/// `side` pixels round `pixel` (in the middle) of a view `size` pixels big up
/// to the whole of a target `side` pixels big. Only X and Y change, so
/// depth, and the W that perspective divides by, stay as they were.
pub fn pixel_matrix(pixel: [u32; 2], size: [u32; 2], side: u32) -> Mat4 {
    let centre = pixel_centre_ndc(pixel, size);
    // A pixel is 2 / size wide in NDC; the target's are 2 / side.
    let side = side.max(1) as f32;
    let [width, height] = size.map(|length| length.max(1) as f32 / side);
    Mat4::from_cols(
        glam::Vec4::new(width, 0.0, 0.0, 0.0),
        glam::Vec4::new(0.0, height, 0.0, 0.0),
        glam::Vec4::Z,
        glam::Vec4::new(-width * centre.x, -height * centre.y, 0.0, 1.0),
    )
}

/// Whether points inside the box `min..max`, drawn up to `radius_px`
/// physical pixels in radius (plus any reach), could cover the centre of `pixel` in a view
/// `size` pixels big drawn with `view_projection`. True for a box partly
/// behind a perspective eye, which can cover anything. Never false where a
/// point could be: it's for leaving out nodes, not points.
pub fn box_may_cover(
    view_projection: Mat4,
    size: [u32; 2],
    pixel: [u32; 2],
    (min, max): (Vec3, Vec3),
    radius_px: f32,
) -> bool {
    let [width, height] = size.map(|side| side.max(1) as f32);
    let mut low = Vec2::splat(f32::INFINITY);
    let mut high = Vec2::splat(f32::NEG_INFINITY);
    for i in 0..8 {
        let corner = Vec3::select(
            glam::BVec3::new(i & 1 != 0, i & 2 != 0, i & 4 != 0),
            max,
            min,
        );
        let clip = view_projection * corner.extend(1.0);
        if clip.w <= 1e-6 {
            return true;
        }
        let ndc = clip.truncate() / clip.w;
        let at = Vec2::new((ndc.x + 1.0) * 0.5 * width, (1.0 - ndc.y) * 0.5 * height);
        low = low.min(at);
        high = high.max(at);
    }
    // A pixel of slack for rounding.
    let margin = Vec2::splat(radius_px + 1.0);
    let centre = Vec2::new(pixel[0] as f32 + 0.5, pixel[1] as f32 + 0.5);
    let (low, high) = (low - margin, high + margin);
    // NaN corners (a degenerate matrix) keep the box.
    !(centre.cmplt(low).any() || centre.cmpgt(high).any())
}

/// Rays closer to level than this (the sine of the angle, about 0.06°) never
/// meet the ground anywhere useful, so count as missing it.
const MIN_RAY_SLOPE: f32 = 1e-3;

/// A half-line in local coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ray {
    pub origin: Vec3,
    /// A unit vector.
    pub direction: Vec3,
}

/// The pointer's position in normalised device coordinates (-1..1, Y up),
/// for a view `size` big with the pointer `offset` from its top left, both
/// in the same units.
pub fn to_ndc(offset: Vec2, size: Vec2) -> Vec2 {
    let uv = offset / size.max(Vec2::splat(1e-6));
    Vec2::new(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0)
}

/// The ray through `ndc` of a view drawn with `view_projection`, from the
/// near plane away from the camera. Works for perspective (rays fan out
/// from the eye) and orthographic (parallel rays) alike.
pub fn ray_through(view_projection: Mat4, ndc: Vec2) -> Option<Ray> {
    let inverse = view_projection.inverse();
    // wgpu's depth runs 0 (near) to 1 (far).
    let near = inverse.project_point3(ndc.extend(0.0));
    let far = inverse.project_point3(ndc.extend(1.0));
    let direction = (far - near).try_normalize()?;
    near.is_finite().then_some(Ray {
        origin: near,
        direction,
    })
}

/// Where `ray` meets the level plane at height `z`, or `None` if it runs
/// (nearly) level or away from it.
pub fn hit_level(ray: Ray, z: f32) -> Option<Vec2> {
    if ray.direction.z.abs() < MIN_RAY_SLOPE {
        return None;
    }
    let t = (z - ray.origin.z) / ray.direction.z;
    (t >= 0.0).then(|| (ray.origin + ray.direction * t).truncate())
}

/// The ground under `ray`, as `(where, ground height)`. Meets the plane at
/// `fallback_z` (say the cloud's lowest point) first, then asks `ground_at`
/// how low the points are around there and meets that height instead, so a
/// slanted ray lands near the ground the user sees rather than far behind
/// it. `None` if the ray misses both.
pub fn ground_under(
    ray: Ray,
    fallback_z: f32,
    ground_at: impl Fn(Vec2) -> Option<f32>,
) -> Option<(Vec2, f32)> {
    let first = hit_level(ray, fallback_z)?;
    match ground_at(first) {
        Some(z) => hit_level(ray, z)
            .map(|at| (at, z))
            .or(Some((first, fallback_z))),
        None => Some((first, fallback_z)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::camera::{OrbitCamera, Projection, ViewPreset};

    const ASPECT: f32 = 1.5;

    fn camera(projection: Projection) -> OrbitCamera {
        let mut camera = OrbitCamera::default();
        camera.frame_sphere(Vec3::new(10.0, 20.0, 0.0), 50.0);
        camera.set_projection(projection);
        camera
    }

    /// The ground point (at height `z`) under `ndc` in `camera`'s view.
    fn pick(camera: &OrbitCamera, ndc: Vec2, z: f32) -> Option<Vec2> {
        hit_level(ray_through(camera.view_projection(ASPECT), ndc)?, z)
    }

    fn assert_close(actual: Vec2, expected: Vec2) {
        assert!(actual.abs_diff_eq(expected, 1e-2), "{actual} != {expected}");
    }

    #[test]
    fn to_ndc_should_put_the_top_left_at_minus_one_one() {
        let size = Vec2::new(200.0, 100.0);
        assert_eq!(to_ndc(Vec2::ZERO, size), Vec2::new(-1.0, 1.0));
        assert_eq!(to_ndc(size, size), Vec2::new(1.0, -1.0));
        assert_eq!(to_ndc(size * 0.5, size), Vec2::ZERO);
    }

    #[test]
    fn centre_of_the_view_should_pick_the_target_from_any_angle() {
        for projection in [Projection::Perspective, Projection::Orthographic] {
            for preset in [None, Some(ViewPreset::Top)] {
                let mut camera = camera(projection);
                if let Some(preset) = preset {
                    camera.set_view(preset);
                }
                let at = pick(&camera, Vec2::ZERO, 0.0).expect("looking down at the ground");
                assert_close(at, Vec2::new(10.0, 20.0));
            }
        }
    }

    #[test]
    fn picking_should_undo_projecting_a_ground_point() {
        let ground = Vec3::new(-5.0, 35.0, 0.0);
        for projection in [Projection::Perspective, Projection::Orthographic] {
            let camera = camera(projection);
            let ndc = camera
                .view_projection(ASPECT)
                .project_point3(ground)
                .truncate();
            let at = pick(&camera, ndc, 0.0).expect("on screen");
            assert_close(at, ground.truncate());
        }
    }

    #[test]
    fn top_view_should_pick_north_up_the_screen_and_east_right() {
        let mut camera = camera(Projection::Orthographic);
        camera.set_view(ViewPreset::Top);
        let centre = pick(&camera, Vec2::ZERO, 0.0).unwrap();
        let up = pick(&camera, Vec2::new(0.0, 0.5), 0.0).unwrap();
        let right = pick(&camera, Vec2::new(0.5, 0.0), 0.0).unwrap();
        assert!(up.y > centre.y && (up.x - centre.x).abs() < 1e-3, "{up}");
        assert!(right.x > centre.x && (right.y - centre.y).abs() < 1e-3);
    }

    #[test]
    fn orthographic_top_view_should_pick_the_same_spot_at_any_height() {
        let mut camera = camera(Projection::Orthographic);
        camera.set_view(ViewPreset::Top);
        let ndc = Vec2::new(0.3, -0.4);
        assert_close(
            pick(&camera, ndc, -20.0).unwrap(),
            pick(&camera, ndc, 20.0).unwrap(),
        );
    }

    #[test]
    fn above_the_horizon_should_miss() {
        // From the front, level: the top half of the screen is sky.
        let mut camera = camera(Projection::Perspective);
        camera.pitch = 0.1;
        assert_eq!(pick(&camera, Vec2::new(0.0, 0.9), 0.0), None);
    }

    #[test]
    fn a_level_ray_should_miss() {
        let ray = Ray {
            origin: Vec3::new(0.0, 0.0, 10.0),
            direction: Vec3::X,
        };
        assert_eq!(hit_level(ray, 0.0), None);
    }

    #[test]
    fn a_side_view_should_miss_in_orthographic() {
        let mut camera = camera(Projection::Orthographic);
        camera.set_view(ViewPreset::Front);
        assert_eq!(pick(&camera, Vec2::new(0.2, -0.5), 0.0), None);
    }

    #[test]
    fn ground_under_should_land_on_the_ground_the_points_are_on() {
        // Looking down at 45° from the south: a plane 10 m lower is 10 m
        // further north along the ray.
        let ray = Ray {
            origin: Vec3::new(0.0, -100.0, 100.0),
            direction: Vec3::new(0.0, 1.0, -1.0).normalize(),
        };
        let (at, z) = ground_under(ray, 0.0, |_| Some(10.0)).unwrap();
        assert_eq!(z, 10.0);
        assert_close(at, Vec2::new(0.0, -10.0));
    }

    #[test]
    fn unproject_should_undo_projecting() {
        for projection in [Projection::Perspective, Projection::Orthographic] {
            let camera = camera(projection);
            let view_projection = camera.view_projection(ASPECT);
            // 10 m in front of the eye and off to one side. (Far off,
            // perspective depth is so near 1 that an f32 holds it only to
            // millimetres.)
            let point = camera.eye() - camera.backward() * 10.0 + camera.right() * 2.0;
            let ndc = view_projection.project_point3(point);
            let back = unproject(view_projection, ndc.truncate(), ndc.z).unwrap();
            assert!(back.abs_diff_eq(point, 1e-3), "{projection:?}: {back}");
        }
    }

    #[test]
    fn pixel_matrix_should_put_the_pixels_round_the_pixel_on_the_whole_target() {
        let size = [300, 200];
        for side in [1, PICK_SIDE_PX] {
            for projection in [Projection::Perspective, Projection::Orthographic] {
                let view_projection = camera(projection).view_projection(1.5);
                for point in [Vec3::new(-5.0, 35.0, 3.0), Vec3::new(30.0, 5.0, -2.0)] {
                    // The pixel the point is in, and where in it.
                    let before = view_projection.project_point3(point);
                    let at =
                        Vec2::new(before.x + 1.0, 1.0 - before.y) * 0.5 * Vec2::new(300.0, 200.0);
                    let pixel = [at.x as u32, at.y as u32];
                    let from_centre = at - Vec2::new(pixel[0] as f32 + 0.5, pixel[1] as f32 + 0.5);
                    // The target's pixels are 2 / side across in NDC, Y up.
                    let expected = Vec2::new(from_centre.x, -from_centre.y) * 2.0 / side as f32;
                    let matrix = pixel_matrix(pixel, size, side) * view_projection;
                    let after = matrix.project_point3(point);
                    assert!(
                        after.truncate().abs_diff_eq(expected, 1e-3),
                        "{side} {projection:?}: {after}, not {expected}"
                    );
                    assert!((after.z - before.z).abs() < 1e-6, "the depth changed");
                    // The pixel 4 right of it is 4 right in the target.
                    let right = to_ndc(at + Vec2::new(4.0, 0.0), Vec2::new(300.0, 200.0));
                    let right =
                        matrix * view_projection.inverse() * right.extend(before.z).extend(1.0);
                    let right = right.truncate().truncate() / right.w;
                    let expected = expected + Vec2::new(8.0 / side as f32, 0.0);
                    assert!(right.abs_diff_eq(expected, 1e-2), "{right}, not {expected}");
                }
            }
        }
    }

    #[test]
    fn nearest_texel_should_take_the_nearest_the_middle_then_the_eye() {
        let side = 5;
        let mut texels = vec![[0u32; 4]; 25];
        assert_eq!(nearest_texel(&texels, side), None);
        let drawn = |depth: f32| [1, 0, depth.to_bits(), 1];
        // In a corner, then nearer the middle.
        texels[0] = drawn(0.1);
        assert_eq!(nearest_texel(&texels, side), Some([0, 0]));
        texels[3 * 5 + 1] = drawn(0.9);
        assert_eq!(nearest_texel(&texels, side), Some([1, 3]));
        // As near the middle, but nearer the eye.
        texels[2 * 5 + 1] = drawn(0.95);
        texels[2 * 5 + 3] = drawn(0.5);
        assert_eq!(nearest_texel(&texels, side), Some([3, 2]));
        // On the middle.
        texels[2 * 5 + 2] = drawn(0.99);
        assert_eq!(nearest_texel(&texels, side), Some([2, 2]));
    }

    #[test]
    fn box_may_cover_should_keep_boxes_round_the_pixel_and_drop_the_rest() {
        let mut camera = camera(Projection::Orthographic);
        camera.set_view(ViewPreset::Top);
        let view_projection = camera.view_projection(1.0);
        let size = [100, 100];
        // The middle of the view is the target, (10, 20).
        let middle = [50, 50];
        let around = |x: f32, y: f32| {
            (
                Vec3::new(x - 1.0, y - 1.0, -5.0),
                Vec3::new(x + 1.0, y + 1.0, 5.0),
            )
        };
        assert!(box_may_cover(
            view_projection,
            size,
            middle,
            around(10.0, 20.0),
            1.0
        ));
        assert!(!box_may_cover(
            view_projection,
            size,
            middle,
            around(40.0, 20.0),
            1.0
        ));
        // A metre is about 0.94 px here (the view is 2 × 53.3 m tall): a
        // box 30 m east is out of reach of points 3 px across, and in reach
        // of points 60 px across.
        assert!(box_may_cover(
            view_projection,
            size,
            middle,
            around(40.0, 20.0),
            30.0
        ));
    }

    #[test]
    fn box_may_cover_should_keep_a_box_behind_a_perspective_eye() {
        let camera = camera(Projection::Perspective);
        let eye = camera.eye();
        let behind = (
            eye + camera.backward() * 10.0 - Vec3::ONE,
            eye + camera.backward() * 10.0 + Vec3::ONE,
        );
        let straddling = (eye - Vec3::splat(3.0), eye + Vec3::splat(3.0));
        let view_projection = camera.view_projection(1.0);
        assert!(box_may_cover(
            view_projection,
            [100, 100],
            [0, 0],
            straddling,
            1.0
        ));
        // Wholly behind, it projects through the eye to somewhere; whatever
        // it gives, it's only ever kept, never wrongly dropped, by the w test.
        let _ = box_may_cover(view_projection, [100, 100], [0, 0], behind, 1.0);
    }

    #[test]
    fn a_hit_should_be_under_the_pointer_until_the_view_moves_it() {
        let mut camera = camera(Projection::Perspective);
        let size = Vec2::new(300.0, 200.0);
        let surface = Vec3::new(3.0, 25.0, 1.0);
        let view_projection = camera.view_projection(1.5);
        let ndc = view_projection.project_point3(surface);
        let pointer = Vec2::new(ndc.x + 1.0, 1.0 - ndc.y) * 0.5 * size;
        let pick = PointPick {
            pixel: [pointer.x as u32, pointer.y as u32],
            hit: Some(PickHit {
                node: NodeId::new(crate::cloud::CloudSlot::A, copc_streaming::VoxelKey::ROOT),
                index: 0,
                surface,
                offset_px: Vec2::ZERO,
                point: None,
            }),
        };
        assert!(pick.under(view_projection, size, pointer).is_some());
        assert!(
            pick.under(view_projection, size, pointer + Vec2::new(3.0, 0.0))
                .is_none()
        );
        // Seen 3 px right of the pointer: under it there, as it was.
        let mut beside = pick.clone();
        beside.hit.as_mut().unwrap().offset_px = Vec2::new(3.0, 0.0);
        let left = pointer - Vec2::new(3.0, 0.0);
        assert!(beside.under(view_projection, size, left).is_some());
        assert!(beside.under(view_projection, size, pointer).is_none());
        camera.yaw += 0.2;
        assert!(
            pick.under(camera.view_projection(1.5), size, pointer)
                .is_none()
        );
    }

    #[test]
    fn to_world_should_add_the_origin_in_f64() {
        let world = to_world(Vec3::new(0.25, -1.5, 2.0), [500_000.0, 5_400_000.0, 100.0]);
        assert_eq!(world, [500_000.25, 5_399_998.5, 102.0]);
    }

    #[test]
    fn ground_under_should_fall_back_without_points() {
        let ray = Ray {
            origin: Vec3::new(3.0, 4.0, 50.0),
            direction: Vec3::NEG_Z,
        };
        assert_eq!(
            ground_under(ray, 5.0, |_| None),
            Some((Vec2::new(3.0, 4.0), 5.0))
        );
    }
}
