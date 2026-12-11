//! Sampling heights between pixel centres, and where to sample along a
//! line. Pure, no I/O: the pixels come from a lookup function.

/// The four pixels around continuous pixel coordinates `(col, row)` and
/// their bilinear weights, as `(col, row, weight)`. Pixel `(i, j)`'s
/// centre is at `(i + 0.5, j + 0.5)`; indices can be outside the raster.
pub fn bilinear_neighbours(col: f64, row: f64) -> [(i64, i64, f64); 4] {
    let fx = col - 0.5;
    let fy = row - 0.5;
    let i = fx.floor();
    let j = fy.floor();
    let tx = fx - i;
    let ty = fy - j;
    let (i, j) = (i as i64, j as i64);
    [
        (i, j, (1.0 - tx) * (1.0 - ty)),
        (i + 1, j, tx * (1.0 - ty)),
        (i, j + 1, (1.0 - tx) * ty),
        (i + 1, j + 1, tx * ty),
    ]
}

/// Bilinear interpolation at continuous pixel coordinates `(col, row)`,
/// skipping pixels `value` has no height for (nodata, NaN or outside the
/// raster) by sharing their weight among the others. `None` if no pixel
/// with any weight has a height.
pub fn bilinear(col: f64, row: f64, value: impl Fn(i64, i64) -> Option<f32>) -> Option<f32> {
    let mut sum = 0.0;
    let mut weights = 0.0;
    for (i, j, weight) in bilinear_neighbours(col, row) {
        if weight <= 0.0 {
            continue;
        }
        if let Some(v) = value(i, j).filter(|v| v.is_finite()) {
            sum += f64::from(v) * weight;
            weights += weight;
        }
    }
    // Below this the answer would be one far pixel's value standing in for
    // a point that's essentially on a nodata pixel's centre.
    (weights > 1e-6).then(|| (sum / weights) as f32)
}

/// Where to sample a polyline: every `step` along it from its start, plus
/// each vertex and the end, as `(distance along, [x, y])` in order.
/// Repeated vertices are skipped. Empty if `line` is empty or `step` isn't
/// positive.
pub fn profile_positions(line: &[[f64; 2]], step: f64) -> Vec<(f64, [f64; 2])> {
    if line.is_empty() || step.is_nan() || step <= 0.0 || step.is_infinite() {
        return Vec::new();
    }
    let mut out = vec![(0.0, line[0])];
    let mut start = 0.0;
    // The next multiple of `step` to sample at.
    let mut next = 1;
    for pair in line.windows(2) {
        let ([x0, y0], [x1, y1]) = (pair[0], pair[1]);
        let length = (x1 - x0).hypot(y1 - y0);
        if length == 0.0 {
            continue;
        }
        let end = start + length;
        loop {
            let distance = next as f64 * step;
            // Close enough to the vertex is the vertex, pushed below.
            if distance >= end - 1e-9 * step {
                break;
            }
            let t = (distance - start) / length;
            out.push((distance, [x0 + t * (x1 - x0), y0 + t * (y1 - y0)]));
            next += 1;
        }
        out.push((end, [x1, y1]));
        if (next as f64 * step - end).abs() <= 1e-9 * step {
            next += 1;
        }
        start = end;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 4 x 3 raster whose value is 10 col + row, with pixel (1, 1) missing.
    fn grid(i: i64, j: i64) -> Option<f32> {
        ((0..4).contains(&i) && (0..3).contains(&j) && (i, j) != (1, 1))
            .then_some(10.0 * i as f32 + j as f32)
    }

    #[test]
    fn bilinear_should_return_pixel_values_at_their_centres() {
        assert_eq!(bilinear(0.5, 0.5, grid), Some(0.0));
        assert_eq!(bilinear(3.5, 2.5, grid), Some(32.0));
    }

    #[test]
    fn bilinear_should_interpolate_between_centres() {
        // Halfway between (2, 0) and (3, 0), a quarter down to row 1.
        let v = bilinear(3.0, 0.75, grid).unwrap();
        assert!((v - 25.25).abs() < 1e-5, "{v}");
    }

    #[test]
    fn bilinear_should_share_a_missing_pixels_weight_among_the_rest() {
        // Midway between (0, 0), (1, 0), (0, 1) and the missing (1, 1).
        let v = bilinear(1.0, 1.0, grid).unwrap();
        assert!((v - (0.0 + 10.0 + 1.0) / 3.0).abs() < 1e-5, "{v}");
        // On the missing pixel's centre there's nothing to go on.
        assert_eq!(bilinear(1.5, 1.5, grid), None);
    }

    #[test]
    fn bilinear_should_hold_the_edge_value_within_half_a_pixel_of_the_edge() {
        assert_eq!(bilinear(0.1, 0.5, grid), Some(0.0));
        assert_eq!(bilinear(3.9, 0.5, grid), Some(30.0));
    }

    #[test]
    fn bilinear_should_skip_nan() {
        let nan_at_origin = |i, j| {
            if (i, j) == (0, 0) {
                Some(f32::NAN)
            } else {
                grid(i, j)
            }
        };
        assert_eq!(bilinear(1.0, 0.5, nan_at_origin), Some(10.0));
    }

    #[test]
    fn profile_positions_should_step_along_each_segment_and_keep_the_corners() {
        let line = [[0.0, 0.0], [3.0, 0.0], [3.0, 2.5]];
        let samples = profile_positions(&line, 1.0);
        let expected = [
            (0.0, [0.0, 0.0]),
            (1.0, [1.0, 0.0]),
            (2.0, [2.0, 0.0]),
            (3.0, [3.0, 0.0]),
            (4.0, [3.0, 1.0]),
            (5.0, [3.0, 2.0]),
            (5.5, [3.0, 2.5]),
        ];
        assert_eq!(samples.len(), expected.len(), "{samples:?}");
        for ((d, [x, y]), (ed, [ex, ey])) in samples.iter().zip(expected) {
            assert!((d - ed).abs() < 1e-9 && (x - ex).abs() < 1e-9 && (y - ey).abs() < 1e-9);
        }
    }

    #[test]
    fn profile_positions_should_skip_repeated_vertices_and_refuse_bad_steps() {
        let line = [[0.0, 0.0], [0.0, 0.0], [0.0, 2.0]];
        let distances: Vec<f64> = profile_positions(&line, 1.5)
            .iter()
            .map(|(d, _)| *d)
            .collect();
        assert_eq!(distances, [0.0, 1.5, 2.0]);
        assert!(profile_positions(&line, 0.0).is_empty());
        assert!(profile_positions(&line, f64::NAN).is_empty());
        assert!(profile_positions(&[], 1.0).is_empty());
        assert_eq!(profile_positions(&[[5.0, 6.0]], 1.0), [(0.0, [5.0, 6.0])]);
    }
}
