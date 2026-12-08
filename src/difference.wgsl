// Difference colouring: compares two clouds' depth images, each drawn on its
// own, and colours every pixel that shows a point by whether both clouds
// draw a point there or only one does. Writes the nearer depth too, so eye-
// dome lighting and debug lines work on the result as on any points.
//
// `classify` in `difference.rs` is the same rule on the CPU, for tests. The
// two must match.

struct DifferenceUniforms {
    near: f32,
    far: f32,
    // 1 for an orthographic projection, 0 for perspective.
    orthographic: u32,
    // How far away the other cloud's point may be, in physical pixels.
    tolerance_px: f32,
    // In metres along the view direction; negative matches any depth.
    depth_tolerance: f32,
    // Straight sRGB bytes / 255, stored as they are (the target isn't sRGB).
    both: vec4<f32>,
    a_only: vec4<f32>,
    b_only: vec4<f32>,
};

@group(0) @binding(0) var<uniform> u: DifferenceUniforms;
// Plain float textures, as in `edl.wgsl`, so the GL backend can read them.
@group(0) @binding(1) var depth_a: texture_2d<f32>;
@group(0) @binding(2) var depth_b: texture_2d<f32>;

struct Output {
    @location(0) color: vec4<f32>,
    @builtin(frag_depth) depth: f32,
};

// One triangle that covers the whole screen: (-1,-1), (3,-1), (-1,3).
@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    let uv = vec2(f32((index << 1u) & 2u), f32(index & 2u));
    return vec4(uv * 2.0 - 1.0, 0.0, 1.0);
}

// The distance from the eye along the view direction of a depth-buffer value.
fn linear_depth(depth: f32) -> f32 {
    if u.orthographic != 0u {
        return mix(u.near, u.far, depth);
    }
    return u.near * u.far / (u.far - depth * (u.far - u.near));
}

fn is_drawn(depth: f32) -> bool {
    return depth < 1.0;
}

// Whether `other` draws a point within the tolerances of one `front` metres
// from the eye at `pixel`.
fn matched(other: texture_2d<f32>, pixel: vec2<i32>, front: f32) -> bool {
    let size = vec2<i32>(textureDimensions(other));
    let radius = max(u.tolerance_px, 0.0);
    let reach = i32(floor(radius));
    for (var dy = -reach; dy <= reach; dy++) {
        for (var dx = -reach; dx <= reach; dx++) {
            if f32(dx * dx + dy * dy) > radius * radius {
                continue;
            }
            let sample_pixel = pixel + vec2(dx, dy);
            if any(sample_pixel < vec2(0)) || any(sample_pixel >= size) {
                continue;
            }
            let sample = textureLoad(other, sample_pixel, 0).r;
            if !is_drawn(sample) {
                continue;
            }
            if u.depth_tolerance < 0.0 || abs(linear_depth(sample) - front) <= u.depth_tolerance {
                return true;
            }
        }
    }
    return false;
}

@fragment
fn fs_main(@builtin(position) frag_coord: vec4<f32>) -> Output {
    let pixel = vec2<i32>(frag_coord.xy);
    let a = textureLoad(depth_a, pixel, 0).r;
    let b = textureLoad(depth_b, pixel, 0).r;
    let a_drawn = is_drawn(a);
    let b_drawn = is_drawn(b);
    if !a_drawn && !b_drawn {
        discard;
    }
    // Ties go to A.
    let front_is_a = a_drawn && (!b_drawn || a <= b);
    var out: Output;
    if front_is_a {
        out.depth = a;
        if matched(depth_b, pixel, linear_depth(a)) {
            out.color = u.both;
        } else {
            out.color = u.a_only;
        }
    } else {
        out.depth = b;
        if matched(depth_a, pixel, linear_depth(b)) {
            out.color = u.both;
        } else {
            out.color = u.b_only;
        }
    }
    return out;
}
