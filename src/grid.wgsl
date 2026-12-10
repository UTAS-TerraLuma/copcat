// The grid behind the points in orthographic views (see `grid.rs`): a
// fullscreen pass after the points that draws anti-aliased lines about one
// pixel wide, only where no point was drawn. It writes no depth, so the
// passes after it (eye-dome lighting, survey markers and their probes) see
// the points alone.

struct GridUniforms {
    // Metres along the grid's two axes from the orbit target, as
    // (at pixel 0,0, per pixel right, per pixel down, 0).
    u_map: vec4<f32>,
    v_map: vec4<f32>,
    // (offset along u, offset along v, spacing, 0) for each kind of line.
    minor: vec4<f32>,
    major: vec4<f32>,
    // Pixels between lines: minor u, minor v, major u, major v.
    spacing_px: vec4<f32>,
    // Opacity of the same four, already faded.
    alpha: vec4<f32>,
    // Straight RGB, stored unconverted like the background.
    minor_color: vec4<f32>,
    major_color: vec4<f32>,
};

@group(0) @binding(0) var<uniform> g: GridUniforms;
// The points' depth, as in `markers.wgsl`.
@group(1) @binding(0) var depth_texture: texture_2d<f32>;

// One triangle that covers the whole screen: (-1,-1), (3,-1), (-1,3).
@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    let uv = vec2(f32((index << 1u) & 2u), f32(index & 2u));
    return vec4(uv * 2.0 - 1.0, 0.0, 1.0);
}

// How much of a line one pixel wide covers this pixel, `t` spacings along
// (the lines are at whole numbers), with lines `spacing_px` pixels apart.
fn line(t: f32, spacing_px: f32) -> f32 {
    let distance_px = abs(fract(t + 0.5) - 0.5) * spacing_px;
    return clamp(1.0 - distance_px, 0.0, 1.0);
}

@fragment
fn fs_main(@builtin(position) frag_coord: vec4<f32>) -> @location(0) vec4<f32> {
    let depth = textureLoad(depth_texture, vec2<i32>(frag_coord.xy), 0).r;
    if depth < 1.0 {
        discard;
    }
    let pixel = vec3(1.0, frag_coord.x, frag_coord.y);
    let along = vec2(dot(g.u_map.xyz, pixel), dot(g.v_map.xyz, pixel));
    let minor_t = (along + g.minor.xy) / g.minor.z;
    let major_t = (along + g.major.xy) / g.major.z;
    let minor = max(
        line(minor_t.x, g.spacing_px.x) * g.alpha.x,
        line(minor_t.y, g.spacing_px.y) * g.alpha.y,
    );
    let major = max(
        line(major_t.x, g.spacing_px.z) * g.alpha.z,
        line(major_t.y, g.spacing_px.w) * g.alpha.w,
    );
    // Where they cross or coincide, the stronger shows, not both added up.
    if major >= minor {
        return vec4(g.major_color.rgb, major);
    }
    return vec4(g.minor_color.rgb, minor);
}
