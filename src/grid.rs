//! The grid drawn behind the points in orthographic views, as a scale
//! reference: light lines every `minor` metres and slightly stronger ones
//! every `major` metres, on whole multiples of those in world coordinates.
//!
//! Which plane it lies in follows the view ([`grid_axes`]): in a level view
//! (front, back, left, right, or any view orbited only sideways) it stands
//! upright, facing the camera, measuring along the screen's horizontal and
//! up the world's Z; in every other view (top, bottom, or tilted) it lies
//! flat at the orbit target's height, measuring world X and Y. Lines fade out
//! as they get too close together on screen to read ([`level_fade`]).
//!
//! `grid.wgsl` draws it in one fullscreen pass after the points, only where
//! no point was drawn, and writes no depth, so eye-dome lighting, survey
//! markers and their probes, and the difference colouring see the points
//! alone. [`uniforms`] works out everything the shader needs on the CPU, so
//! it's tested here.

use glam::{Vec2, Vec3};

use crate::camera::{OrbitCamera, Projection};

/// The defaults, shared by the viewer and the command line.
pub const DEFAULT_MINOR: f32 = 1.0;
pub const DEFAULT_MAJOR: f32 = 10.0;
pub const DEFAULT_STRENGTH: f32 = 1.0;

/// Lines this close together on screen, in physical pixels, aren't drawn:
/// any closer and they'd make a wash or moiré rather than lines.
const FADE_OUT_PX: f32 = 4.0;
/// Lines at least this far apart are drawn at their full strength.
const FADE_IN_PX: f32 = 12.0;

/// How far from level, as the sine of the view's pitch, a view still counts
/// as level, so the grid stands upright facing it.
pub(crate) const LEVEL_TOLERANCE: f32 = 1e-3;

/// How to draw the grid in a frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GridStyle {
    /// Metres between the light lines, and between the stronger ones.
    pub minor: f32,
    pub major: f32,
    /// Straight (not premultiplied) RGBA, as sRGB bytes, of each kind of
    /// line at strength 1: see [`crate::theme::Theme::grid_colors`].
    pub minor_color: [u8; 4],
    pub major_color: [u8; 4],
    /// Multiplies the lines' opacity.
    pub strength: f32,
    /// Where the renderer's local origin is in world coordinates, so lines
    /// fall on whole metres of the file's coordinates.
    pub origin: [f64; 3],
}

/// The plane the grid lies in, through the orbit target, and the two
/// directions its lines are measured along, all unit vectors in world
/// (and local) axes. Lines of one family are where the distance along `u`
/// is a whole number of spacings; the other family, along `v`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GridAxes {
    pub normal: Vec3,
    pub u: Vec3,
    pub v: Vec3,
}

/// Where `camera` draws the grid: `None` in perspective, which draws none.
///
/// A level view gets an upright grid facing it, measuring along the screen's
/// horizontal (world X or Y in the front, back, left and right views) and up
/// Z. Every other view gets the horizontal plane through the target,
/// measuring X and Y: facing the camera from the top or bottom, and in a
/// tilted view lying on the ground like a floor grid, fading where it's seen
/// too edge-on for its lines to be told apart.
pub fn grid_axes(camera: &OrbitCamera) -> Option<GridAxes> {
    if camera.projection() != Projection::Orthographic {
        return None;
    }
    let forward = -camera.backward();
    if forward.z.abs() <= LEVEL_TOLERANCE {
        let normal = Vec3::new(forward.x, forward.y, 0.0).normalize();
        Some(GridAxes {
            normal: snap_to_axis(normal),
            u: snap_to_axis(camera.right()),
            v: Vec3::Z,
        })
    } else {
        Some(GridAxes {
            normal: Vec3::Z,
            u: Vec3::X,
            v: Vec3::Y,
        })
    }
}

/// `direction` (a unit vector), or the world axis it's within rounding of.
/// The front view's screen-right is X give or take 4e-8 in Y, which over a
/// projected Y of 5 400 000 m would shift the lines by a quarter of a metre.
fn snap_to_axis(direction: Vec3) -> Vec3 {
    for axis in [Vec3::X, Vec3::Y, Vec3::Z] {
        let along = direction.dot(axis);
        if along.abs() > 1.0 - 1e-6 {
            return axis * along.signum();
        }
    }
    direction
}

/// How strongly to draw lines `spacing_px` physical pixels apart on screen,
/// from 0 (not at all) to 1: nothing at [`FADE_OUT_PX`] or closer, all of
/// it from [`FADE_IN_PX`], easing in between. Each kind of line fades on its
/// own, so zooming out loses the light lines first and then the stronger
/// ones.
pub fn level_fade(spacing_px: f32) -> f32 {
    let t = ((spacing_px - FADE_OUT_PX) / (FADE_IN_PX - FADE_OUT_PX)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Must match `GridUniforms` in `grid.wgsl`.
///
/// A distance along `u` or `v` is a linear function of the pixel, since the
/// projection is orthographic and the grid flat: `map` holds it as
/// `(at pixel 0,0, per pixel right, per pixel down, 0)`, in metres from the
/// orbit target. A pixel is in physical pixels from the target's top left,
/// as `@builtin(position)` gives it (pixel centres at .5).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub(crate) struct GridUniforms {
    u_map: [f32; 4],
    v_map: [f32; 4],
    /// `(target's distance along u, along v, both modulo the spacing,
    /// spacing, 0)`: adding the first two to a distance from the target
    /// makes whole spacings fall on whole spacings of world coordinates.
    minor: [f32; 4],
    major: [f32; 4],
    /// Pixels between lines along u and v: minor u, minor v, major u,
    /// major v.
    spacing_px: [f32; 4],
    /// Opacity of the same four families, faded and scaled by the
    /// strength.
    alpha: [f32; 4],
    /// Straight RGB, 0 to 1 (sRGB values, stored unconverted like the
    /// background), then 0.
    minor_color: [f32; 4],
    major_color: [f32; 4],
}

/// What `grid.wgsl` needs to draw `style`'s grid in `camera`'s view of
/// `size` physical pixels: `None` if it draws nothing, in perspective, or
/// with every line faded out.
pub(crate) fn uniforms(
    camera: &OrbitCamera,
    size: [u32; 2],
    style: &GridStyle,
) -> Option<GridUniforms> {
    let axes = grid_axes(camera)?;
    if !(style.minor > 0.0 && style.major > 0.0) {
        return None;
    }
    let [width, height] = size.map(|side| side.max(1) as f32);
    let half_height = camera.half_height();
    let half_width = half_height * width / height;
    let forward = -camera.backward();
    let facing = forward.dot(axes.normal);
    if facing.abs() < 1e-4 {
        return None;
    }
    // A pixel's ray runs along `forward` from its place in the plane facing
    // the camera through the target; this is where it meets the grid.
    let onto_grid = |offset: Vec3| offset - forward * (offset.dot(axes.normal) / facing);
    let (right, up) = (camera.right(), camera.up());
    let corner = onto_grid(-half_width * right + half_height * up);
    let per_x = onto_grid(right * (2.0 * half_width / width));
    let per_y = onto_grid(up * (-2.0 * half_height / height));
    let map = |axis: Vec3| [corner.dot(axis), per_x.dot(axis), per_y.dot(axis), 0.0];
    let (u_map, v_map) = (map(axes.u), map(axes.v));

    // The target in world coordinates, in f64: an f32 can't hold a projected
    // coordinate to the millimetre.
    let target: [f64; 3] = std::array::from_fn(|i| style.origin[i] + f64::from(camera.target[i]));
    let along = |axis: Vec3| -> f64 {
        target[0] * f64::from(axis.x)
            + target[1] * f64::from(axis.y)
            + target[2] * f64::from(axis.z)
    };
    let (target_u, target_v) = (along(axes.u), along(axes.v));
    let level = |spacing: f32| {
        let spacing_f64 = f64::from(spacing);
        [
            target_u.rem_euclid(spacing_f64) as f32,
            target_v.rem_euclid(spacing_f64) as f32,
            spacing,
            0.0,
        ]
    };
    // Metres per pixel along each axis, whichever way across the screen it
    // runs.
    let metres_per_px = |map: [f32; 4]| Vec2::new(map[1], map[2]).length();
    let (u_step, v_step) = (metres_per_px(u_map), metres_per_px(v_map));
    let spacing_px = [
        style.minor / u_step,
        style.minor / v_step,
        style.major / u_step,
        style.major / v_step,
    ];
    let opacity = |color: [u8; 4], px: f32| {
        (f32::from(color[3]) / 255.0 * style.strength * level_fade(px)).clamp(0.0, 1.0)
    };
    let alpha = [
        opacity(style.minor_color, spacing_px[0]),
        opacity(style.minor_color, spacing_px[1]),
        opacity(style.major_color, spacing_px[2]),
        opacity(style.major_color, spacing_px[3]),
    ];
    if alpha.iter().all(|&a| a <= 0.0) {
        return None;
    }
    let rgb = |[r, g, b, _]: [u8; 4]| [r, g, b, 0].map(|c| f32::from(c) / 255.0);
    Some(GridUniforms {
        u_map,
        v_map,
        minor: level(style.minor),
        major: level(style.major),
        spacing_px,
        alpha,
        minor_color: rgb(style.minor_color),
        major_color: rgb(style.major_color),
    })
}

#[cfg(test)]
mod tests {
    use std::f32::consts::FRAC_PI_2;

    use super::*;
    use crate::camera::ViewPreset;

    fn assert_close(actual: Vec3, expected: Vec3) {
        assert!(actual.abs_diff_eq(expected, 1e-6), "{actual} != {expected}");
    }

    fn style(origin: [f64; 3]) -> GridStyle {
        GridStyle {
            minor: DEFAULT_MINOR,
            major: DEFAULT_MAJOR,
            minor_color: [255, 255, 255, 20],
            major_color: [255, 255, 255, 40],
            strength: 1.0,
            origin,
        }
    }

    /// A camera looking from `preset`, orthographic, `half_height` metres
    /// each way from the target.
    fn camera(preset: ViewPreset, half_height: f32) -> OrbitCamera {
        let mut camera = OrbitCamera::default();
        camera.set_view(preset);
        camera.set_projection(Projection::Orthographic);
        camera.set_half_height(half_height);
        camera
    }

    /// `(distance along u, along v)` from the target at a pixel.
    fn at(uniforms: &GridUniforms, x: f32, y: f32) -> (f32, f32) {
        let eval = |m: [f32; 4]| m[0] + m[1] * x + m[2] * y;
        (eval(uniforms.u_map), eval(uniforms.v_map))
    }

    #[test]
    fn level_fade_should_hide_lines_a_few_pixels_apart_and_show_them_wider() {
        assert_eq!(level_fade(1.0), 0.0);
        assert_eq!(level_fade(FADE_OUT_PX), 0.0);
        assert_eq!(level_fade(FADE_IN_PX), 1.0);
        assert_eq!(level_fade(100.0), 1.0);
        assert!((level_fade(8.0) - 0.5).abs() < 1e-6);
        let samples: Vec<f32> = (0..40).map(|i| level_fade(i as f32 * 0.5)).collect();
        assert!(samples.is_sorted(), "{samples:?}");
    }

    #[test]
    fn perspective_should_draw_no_grid() {
        let mut camera = OrbitCamera::default();
        camera.set_projection(Projection::Perspective);
        assert_eq!(grid_axes(&camera), None);
        assert_eq!(uniforms(&camera, [800, 600], &style([0.0; 3])), None);
    }

    #[test]
    fn axis_views_should_measure_the_two_world_axes_across_the_screen() {
        let cases = [
            (ViewPreset::Top, Vec3::Z, Vec3::X, Vec3::Y),
            (ViewPreset::Bottom, Vec3::Z, Vec3::X, Vec3::Y),
            (ViewPreset::Front, Vec3::Y, Vec3::X, Vec3::Z),
            (ViewPreset::Back, Vec3::NEG_Y, Vec3::NEG_X, Vec3::Z),
            (ViewPreset::Right, Vec3::NEG_X, Vec3::Y, Vec3::Z),
            (ViewPreset::Left, Vec3::X, Vec3::NEG_Y, Vec3::Z),
        ];
        for (preset, normal, u, v) in cases {
            let axes = grid_axes(&camera(preset, 10.0)).unwrap();
            // Exactly, so lines land on whole metres far from 0.
            assert_eq!((axes.normal, axes.u, axes.v), (normal, u, v), "{preset:?}");
        }
    }

    #[test]
    fn a_tilted_view_should_put_the_grid_on_the_ground() {
        let mut camera = OrbitCamera::default();
        camera.set_projection(Projection::Orthographic);
        assert!(camera.pitch > 0.1);
        let axes = grid_axes(&camera).unwrap();
        assert_eq!((axes.normal, axes.u, axes.v), (Vec3::Z, Vec3::X, Vec3::Y));
    }

    #[test]
    fn a_level_view_from_any_side_should_stand_the_grid_up_facing_it() {
        let mut camera = camera(ViewPreset::Front, 10.0);
        camera.yaw = 0.3;
        let axes = grid_axes(&camera).unwrap();
        assert_close(axes.normal, -camera.backward());
        assert_close(axes.u, camera.right());
        assert_eq!(axes.v, Vec3::Z);
    }

    #[test]
    fn top_view_lines_should_fall_on_whole_metres_of_the_files_coordinates() {
        let origin = [500_050.0, 5_400_030.0, 112.5];
        let mut camera = camera(ViewPreset::Top, 10.0);
        camera.target = Vec3::new(3.25, -7.5, 0.0);
        let size = [800, 600];
        let uniforms = uniforms(&camera, size, &style(origin)).unwrap();
        // 20 m over 600 px.
        let metres_per_px = 20.0 / 600.0;
        assert!((uniforms.u_map[1] - metres_per_px).abs() < 1e-6);
        assert!(uniforms.u_map[2].abs() < 1e-6);
        assert!(
            (uniforms.v_map[2] + metres_per_px).abs() < 1e-6,
            "north is up"
        );
        assert!((uniforms.spacing_px[0] - 30.0).abs() < 1e-3);
        assert!((uniforms.spacing_px[3] - 300.0).abs() < 1e-2);
        // The target is at 500 053.25 E, 5 400 022.5 N.
        assert_eq!(uniforms.minor[..3], [0.25, 0.5, 1.0]);
        assert_eq!(uniforms.major[..3], [3.25, 2.5, 10.0]);
        // At any pixel, distance from the target plus the level's offset
        // is the world coordinate modulo the spacing.
        for (x, y) in [(0.5, 0.5), (123.5, 456.5), (799.5, 599.5)] {
            let (u, v) = at(&uniforms, x, y);
            let east = 500_053.25 + f64::from(u);
            let north = 5_400_022.5 + f64::from(v);
            for (distance, offset, spacing, world) in [
                (u, uniforms.minor[0], 1.0, east),
                (v, uniforms.minor[1], 1.0, north),
                (u, uniforms.major[0], 10.0, east),
                (v, uniforms.major[1], 10.0, north),
            ] {
                let ours = f64::from(distance + offset).rem_euclid(spacing);
                let wanted = world.rem_euclid(spacing);
                let off = (ours - wanted).abs();
                assert!(off < 1e-3 || (spacing - off) < 1e-3, "{ours} vs {wanted}");
            }
        }
        // The middle of the screen is the target.
        let (u, v) = at(&uniforms, 400.0, 300.0);
        assert!(u.abs() < 1e-4 && v.abs() < 1e-4, "{u}, {v}");
    }

    #[test]
    fn a_side_view_should_measure_along_the_screen_and_up() {
        let mut camera = camera(ViewPreset::Front, 5.0);
        camera.target = Vec3::new(0.0, 0.0, 2.0);
        let uniforms = uniforms(&camera, [400, 200], &style([1000.0, 2000.0, 100.0])).unwrap();
        // East to the right, up the screen is up Z.
        assert!(uniforms.u_map[1] > 0.0 && uniforms.u_map[2].abs() < 1e-6);
        assert!(uniforms.v_map[2] < 0.0 && uniforms.v_map[1].abs() < 1e-6);
        // Z 102 at the target: the minor lines are at whole metres of it.
        assert_eq!(uniforms.minor[1], 0.0);
        assert_eq!(uniforms.major[1], 2.0);
        // 10 m tall over 200 px: 20 px a metre.
        assert!((uniforms.spacing_px[1] - 20.0).abs() < 1e-3);
    }

    #[test]
    fn zooming_out_should_fade_the_light_lines_before_the_strong_ones() {
        let all = |half_height: f32| {
            uniforms(
                &camera(ViewPreset::Top, half_height),
                [600, 600],
                &style([0.0; 3]),
            )
        };
        // 30 px a metre: everything.
        let close = all(10.0).unwrap();
        assert!(close.alpha.iter().all(|&a| a > 0.0), "{:?}", close.alpha);
        assert!(close.alpha[2] > close.alpha[0], "major lines are stronger");
        // 3 px a metre, 30 px every 10 m: only the stronger lines.
        let far = all(100.0).unwrap();
        assert_eq!(far.alpha[..2], [0.0, 0.0]);
        assert_eq!(far.alpha[2..], close.alpha[2..]);
        // 0.3 px a metre: nothing at all.
        assert_eq!(all(1000.0), None);
    }

    #[test]
    fn a_tilted_view_should_fade_the_lines_it_sees_edge_on() {
        let mut camera = camera(ViewPreset::Front, 10.0);
        // Just above level: the ground is seen almost edge-on, so lines
        // across the view run together while those going away stay apart.
        camera.pitch = 0.005;
        let axes = grid_axes(&camera).unwrap();
        assert_eq!(axes.normal, Vec3::Z);
        let uniforms = uniforms(&camera, [600, 600], &style([0.0; 3])).unwrap();
        assert!(uniforms.alpha[0] > 0.0, "lines of constant X stay apart");
        assert_eq!(uniforms.alpha[1], 0.0);
        assert_eq!(uniforms.alpha[3], 0.0);
        // Straight down, both are drawn.
        camera.pitch = FRAC_PI_2;
        let top = super::uniforms(&camera, [600, 600], &style([0.0; 3])).unwrap();
        assert!(top.alpha.iter().all(|&a| a > 0.0));
    }

    #[test]
    fn strength_should_scale_the_opacity_up_to_opaque() {
        let camera = camera(ViewPreset::Top, 10.0);
        let mut strong = style([0.0; 3]);
        strong.strength = 2.0;
        let normal = uniforms(&camera, [600, 600], &style([0.0; 3])).unwrap();
        let doubled = uniforms(&camera, [600, 600], &strong).unwrap();
        assert!((doubled.alpha[0] - 2.0 * normal.alpha[0]).abs() < 1e-6);
        strong.strength = 100.0;
        let capped = uniforms(&camera, [600, 600], &strong).unwrap();
        assert_eq!(capped.alpha, [1.0; 4]);
    }
}
