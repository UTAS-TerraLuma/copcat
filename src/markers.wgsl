// Draws survey point markers as flat discs a fixed size on screen (6
// vertices, one instance per disc), tested against the points' depth so the
// cloud can hide them. Each marker is two discs, drawn in order: a wider one
// in the outline colour, then the fill over it.

// The first two fields of the shared uniform buffer (see points.wgsl); a
// binding may be larger than the struct read from it.
struct Uniforms {
    view_proj: mat4x4<f32>,
    viewport_size: vec2<f32>,
};

@group(0) @binding(0) var<uniform> u: Uniforms;

// The depth the points left, read as unfilterable float as in edl.wgsl.
@group(1) @binding(0) var depth: texture_2d<f32>;

// How far round a pixel to look for the nearest point, in pixels. Points
// are drawn as separate squares with gaps between them, and a marker under
// the cloud should be hidden by the surface they make, not seen through the
// gaps. probes.wgsl looks as far, so labels agree with what's drawn.
const GAP_PX: i32 = 2;

// The nearest depth of any point within GAP_PX of `pixel`; 1 (the far
// plane, as cleared) if there's none.
fn nearest_depth(pixel: vec2<i32>) -> f32 {
    let last = vec2<i32>(textureDimensions(depth)) - 1;
    var nearest = 1.0;
    for (var y = -GAP_PX; y <= GAP_PX; y++) {
        for (var x = -GAP_PX; x <= GAP_PX; x++) {
            let at = clamp(pixel + vec2(x, y), vec2(0), last);
            nearest = min(nearest, textureLoad(depth, at, 0).r);
        }
    }
    return nearest;
}

struct VertexOutput {
    @builtin(position) clip_position: vec4<f32>,
    // Pixels from the disc's centre.
    @location(0) offset_px: vec2<f32>,
    @location(1) radius_px: f32,
    @location(2) color: vec4<f32>,
};

@vertex
fn vs_main(
    @builtin(vertex_index) vertex_index: u32,
    @location(0) position: vec3<f32>,
    @location(1) diameter_px: f32,
    // Unorm8x4: straight (not premultiplied) RGBA.
    @location(2) color: vec4<f32>,
) -> VertexOutput {
    var corners = array<vec2<f32>, 6>(
        vec2(-1.0, -1.0), vec2(1.0, -1.0), vec2(1.0, 1.0),
        vec2(-1.0, -1.0), vec2(1.0, 1.0), vec2(-1.0, 1.0),
    );
    let corner = corners[vertex_index];
    let radius = diameter_px * 0.5;
    // A pixel more than the disc, for its soft edge.
    let half_px = radius + 1.0;

    let center = u.view_proj * vec4(position, 1.0);
    // As in points.wgsl: an offset in NDC, times w to undo the divide.
    let offset = corner * half_px * 2.0 / u.viewport_size * center.w;

    var out: VertexOutput;
    out.clip_position = vec4(center.xy + offset, center.zw);
    out.offset_px = corner * half_px;
    out.radius_px = radius;
    out.color = color;
    return out;
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    // Coverage of a pixel by the disc's edge, as egui's feathering does.
    let coverage = clamp(in.radius_px - length(in.offset_px) + 0.5, 0.0, 1.0);
    if coverage <= 0.0 {
        discard;
    }
    // Hidden where the points are in front.
    if nearest_depth(vec2<i32>(in.clip_position.xy)) < in.clip_position.z {
        discard;
    }
    return vec4(in.color.rgb, in.color.a * coverage);
}
