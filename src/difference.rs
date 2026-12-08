//! Colouring two clouds by where they differ, as drawn on screen.
//!
//! Each cloud is drawn on its own, and the two depth images are compared
//! pixel by pixel: where a pixel shows a point, its nearer cloud's point is
//! matched if the other cloud draws a point within a few pixels of it (and,
//! optionally, at about the same distance from the eye). Matched pixels are
//! coloured "both", the rest by the cloud only they show.
//!
//! This compares the views, not the clouds in 3D: what matches depends on
//! the camera, the point size and how much detail has loaded. It's a quick
//! look at what's been added or removed, not a distance between the clouds.
//!
//! `difference.wgsl` does this on the GPU; [`classify`] is the same rule on
//! the CPU, for testing it. The two must match.

#[cfg(test)]
use crate::cloud::PerCloud;

/// Where a pixel's points come from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Difference {
    /// Both clouds draw a point here (within the tolerances).
    Both,
    /// Only the primary cloud, A, does.
    AOnly,
    /// Only the compared cloud, B, does.
    BOnly,
}

/// The colour of each kind of pixel, as sRGB bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DifferenceColors {
    pub both: [u8; 3],
    pub a_only: [u8; 3],
    pub b_only: [u8; 3],
}

impl DifferenceColors {
    /// The colour for pixels of `kind`.
    pub fn of(&self, kind: Difference) -> [u8; 3] {
        match kind {
            Difference::Both => self.both,
            Difference::AOnly => self.a_only,
            Difference::BOnly => self.b_only,
        }
    }
}

/// How to compare the two clouds' images.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DifferenceStyle {
    /// How far away the other cloud's point may be, in physical pixels. 0
    /// means the same pixel.
    pub tolerance_px: f32,
    /// How much nearer or further the other cloud's point may be, in metres
    /// along the view direction. `None` matches any point within
    /// `tolerance_px`, however far behind or in front.
    pub depth_tolerance: Option<f32>,
    pub colors: DifferenceColors,
}

/// Turns depth-buffer values (wgpu's 0 to 1) back into distances from the
/// eye along the view direction, as `edl.wgsl` and `difference.wgsl` do.
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DepthRange {
    pub near: f32,
    pub far: f32,
    pub orthographic: bool,
}

#[cfg(test)]
impl DepthRange {
    /// The distance from the eye of a point at depth-buffer value `depth`.
    pub fn linear(self, depth: f32) -> f32 {
        if self.orthographic {
            self.near + (self.far - self.near) * depth
        } else {
            self.near * self.far / (self.far - depth * (self.far - self.near))
        }
    }
}

/// One cloud's depth buffer: `width` × `height` values, rows top to bottom,
/// 1 (or more) where nothing was drawn.
#[cfg(test)]
#[derive(Clone, Copy, Debug)]
pub struct DepthImage<'a> {
    pub width: usize,
    pub height: usize,
    pub depth: &'a [f32],
}

#[cfg(test)]
impl DepthImage<'_> {
    fn at(&self, x: usize, y: usize) -> f32 {
        self.depth[y * self.width + x]
    }
}

/// Whether a depth-buffer value is a drawn point rather than the clear value.
#[cfg(test)]
fn is_drawn(depth: f32) -> bool {
    depth < 1.0
}

/// What the pixel at `(x, y)` shows, or `None` if neither cloud draws a
/// point there. Both images must be the same size.
///
/// The nearer cloud's point is the one seen. It's matched if the other
/// cloud draws a point within `tolerance_px` pixels (a disc: the pixel
/// itself at 0), and, with `depth_tolerance`, within that many metres of
/// it along the view direction.
///
/// Must match `fs_main` in `difference.wgsl`.
#[cfg(test)]
pub fn classify(
    depth: PerCloud<DepthImage<'_>>,
    [x, y]: [usize; 2],
    range: DepthRange,
    tolerance_px: f32,
    depth_tolerance: Option<f32>,
) -> Option<Difference> {
    let (a, b) = (depth.a.at(x, y), depth.b.at(x, y));
    let (a_drawn, b_drawn) = (is_drawn(a), is_drawn(b));
    if !a_drawn && !b_drawn {
        return None;
    }
    // Ties go to A, as `<=` does in the shader.
    let front_is_a = a_drawn && (!b_drawn || a <= b);
    let (front, other) = if front_is_a {
        (a, depth.b)
    } else {
        (b, depth.a)
    };
    let front = range.linear(front);
    let radius = tolerance_px.max(0.0);
    let reach = radius.floor() as i64;
    let mut matched = false;
    'search: for dy in -reach..=reach {
        for dx in -reach..=reach {
            if (dx * dx + dy * dy) as f32 > radius * radius {
                continue;
            }
            let (sx, sy) = (x as i64 + dx, y as i64 + dy);
            if sx < 0 || sy < 0 || sx >= other.width as i64 || sy >= other.height as i64 {
                continue;
            }
            let sample = other.at(sx as usize, sy as usize);
            if !is_drawn(sample) {
                continue;
            }
            if depth_tolerance
                .is_none_or(|tolerance| (range.linear(sample) - front).abs() <= tolerance)
            {
                matched = true;
                break 'search;
            }
        }
    }
    Some(match (matched, front_is_a) {
        (true, _) => Difference::Both,
        (false, true) => Difference::AOnly,
        (false, false) => Difference::BOnly,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const EMPTY: f32 = 1.0;
    const RANGE: DepthRange = DepthRange {
        near: 1.0,
        far: 101.0,
        orthographic: true,
    };

    /// A depth value `metres` from the eye in [`RANGE`].
    fn at(metres: f32) -> f32 {
        (metres - RANGE.near) / (RANGE.far - RANGE.near)
    }

    /// A 5 × 5 image, empty but for `points`: `(x, y, metres from the eye)`.
    fn image(points: &[(usize, usize, f32)]) -> Vec<f32> {
        let mut depth = vec![EMPTY; 25];
        for &(x, y, metres) in points {
            depth[y * 5 + x] = at(metres);
        }
        depth
    }

    fn classify_centre(
        a: &[f32],
        b: &[f32],
        tolerance_px: f32,
        depth_tolerance: Option<f32>,
    ) -> Option<Difference> {
        let image = |depth| DepthImage {
            width: 5,
            height: 5,
            depth,
        };
        classify(
            PerCloud {
                a: image(a),
                b: image(b),
            },
            [2, 2],
            RANGE,
            tolerance_px,
            depth_tolerance,
        )
    }

    #[test]
    fn classify_should_skip_pixels_neither_cloud_draws() {
        let empty = image(&[]);
        assert_eq!(classify_centre(&empty, &empty, 2.0, None), None);
    }

    #[test]
    fn classify_should_match_points_on_the_same_pixel() {
        let a = image(&[(2, 2, 10.0)]);
        assert_eq!(
            classify_centre(&a, &a, 0.0, Some(0.5)),
            Some(Difference::Both)
        );
    }

    #[test]
    fn classify_should_name_the_only_cloud_drawn_nearby() {
        let point = image(&[(2, 2, 10.0)]);
        let empty = image(&[]);
        assert_eq!(
            classify_centre(&point, &empty, 2.0, None),
            Some(Difference::AOnly)
        );
        assert_eq!(
            classify_centre(&empty, &point, 2.0, None),
            Some(Difference::BOnly)
        );
    }

    #[test]
    fn classify_should_match_within_the_pixel_tolerance_only() {
        let a = image(&[(2, 2, 10.0)]);
        // Two pixels to the right, and one right and two down (√5 away).
        let b = image(&[(4, 2, 10.0)]);
        let diagonal = image(&[(3, 4, 10.0)]);
        assert_eq!(classify_centre(&a, &b, 1.0, None), Some(Difference::AOnly));
        assert_eq!(classify_centre(&a, &b, 2.0, None), Some(Difference::Both));
        assert_eq!(
            classify_centre(&a, &diagonal, 2.0, None),
            Some(Difference::AOnly)
        );
        assert_eq!(
            classify_centre(&a, &diagonal, 2.3, None),
            Some(Difference::Both)
        );
    }

    #[test]
    fn classify_should_judge_the_nearer_clouds_point() {
        // B's roof is in front of A's ground: what's seen is B's.
        let a = image(&[(2, 2, 30.0)]);
        let b = image(&[(2, 2, 20.0)]);
        assert_eq!(
            classify_centre(&a, &b, 0.0, Some(0.5)),
            Some(Difference::BOnly)
        );
        assert_eq!(
            classify_centre(&b, &a, 0.0, Some(0.5)),
            Some(Difference::AOnly)
        );
    }

    #[test]
    fn classify_should_match_any_depth_without_a_depth_tolerance() {
        let a = image(&[(2, 2, 30.0)]);
        let b = image(&[(2, 2, 20.0)]);
        assert_eq!(classify_centre(&a, &b, 0.0, None), Some(Difference::Both));
    }

    #[test]
    fn classify_should_match_a_neighbour_within_the_depth_tolerance() {
        let a = image(&[(2, 2, 10.0)]);
        let near = image(&[(2, 2, 25.0), (3, 2, 10.4)]);
        let far = image(&[(3, 2, 10.6)]);
        assert_eq!(
            classify_centre(&a, &near, 1.0, Some(0.5)),
            Some(Difference::Both)
        );
        assert_eq!(
            classify_centre(&a, &far, 1.0, Some(0.5)),
            Some(Difference::AOnly)
        );
    }

    #[test]
    fn classify_should_not_look_outside_the_image() {
        let a = image(&[(0, 0, 10.0)]);
        let b = image(&[(4, 4, 10.0)]);
        let images = PerCloud {
            a: DepthImage {
                width: 5,
                height: 5,
                depth: &a,
            },
            b: DepthImage {
                width: 5,
                height: 5,
                depth: &b,
            },
        };
        assert_eq!(
            classify(images, [0, 0], RANGE, 3.0, None),
            Some(Difference::AOnly)
        );
    }

    #[test]
    fn linear_should_undo_a_perspective_depth() {
        let range = DepthRange {
            near: 0.5,
            far: 200.0,
            orthographic: false,
        };
        // wgpu's perspective depth for a point 10 m away.
        let depth = range.far * (10.0 - range.near) / (10.0 * (range.far - range.near));
        assert!((range.linear(depth) - 10.0).abs() < 1e-3);
        assert_eq!(range.linear(0.0), range.near);
        assert!((range.linear(1.0) - range.far).abs() < 1e-3);
    }
}
