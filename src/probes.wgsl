// Reads the points' depth under survey point markers, to tell which the
// cloud hides: one point primitive per marker, drawn into its own texel of
// an R32Float target (64 to a row), which is then copied back to the CPU.
// Depth textures can only be copied whole, so this reads just the pixels
// wanted.

// The depth the points left, read as unfilterable float as in edl.wgsl.
@group(0) @binding(0) var depth: texture_2d<f32>;

// As in markers.wgsl, which hides markers the same way.
const GAP_PX: i32 = 2;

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
    @location(0) @interpolate(flat) pixel: vec2<u32>,
};

@vertex
fn vs_main(
    // The centre of this probe's texel in the target, in NDC.
    @location(0) texel: vec2<f32>,
    // The pixel to read round, in the depth texture.
    @location(1) pixel: vec2<u32>,
) -> VertexOutput {
    var out: VertexOutput;
    out.clip_position = vec4(texel, 0.0, 1.0);
    out.pixel = pixel;
    return out;
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    return vec4(nearest_depth(vec2<i32>(in.pixel)), 0.0, 0.0, 0.0);
}
