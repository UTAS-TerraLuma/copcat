// Draws raster tiles (see raster_render.rs): an image as a flat textured
// sheet, heights coloured by height either flat or as a surface at them.
//
// Drawn after the points and eye-dome lighting, into the points' colour with
// a depth buffer of the rasters' own, so the points' depth (read here) stays
// what the passes after this one see: a raster fragment behind a point is
// dropped, and a point behind a raster is painted over.

struct Globals {
    view_proj: mat4x4<f32>,
    // xyz: the eye, relative to the frame's origin; w: 1 in perspective.
    eye: vec4<f32>,
    // xyz: the way the camera looks; w: metres a pixel covers at 1 m
    // (perspective) or anywhere (orthographic).
    forward: vec4<f32>,
    // x, y: the heights at the ends of the colour ramp, as the points'.
    ramp: vec4<f32>,
    // A subcloud's outline, as in points.wgsl.
    clip_planes: array<vec4<f32>, 4>,
    clip_circle: vec4<f32>,
}

// One draw: part of one texture's tile.
struct Tile {
    // The ground under the texture's first texel's corner, relative to the
    // frame's origin, and how far one texel steps along a row and down a
    // column.
    corner: vec2<f32>,
    axis_col: vec2<f32>,
    axis_row: vec2<f32>,
    tex_size: vec2<f32>,
    // Quads: the part of the texture drawn, in texels. Surfaces: the first
    // texel of the first cell, and the cells across and down.
    rect_min: vec2<f32>,
    rect_max: vec2<f32>,
    // A flat sheet's height, relative to the frame.
    z: f32,
    opacity: f32,
    // How many pixels' worth to push it away from the camera, so points on
    // it win and later layers are over earlier ones.
    push_px: f32,
    // The frame origin's height, taken from the heights in the texture.
    origin_z: f32,
    // Surfaces: the level's first and last texels, in the texture's texels
    // (outside it where they aren't in it). Vertices there move out from
    // the texel's centre to the raster's edge, so every level reaches it.
    edge_min: vec2<f32>,
    edge_max: vec2<f32>,
}

@group(0) @binding(0) var<uniform> g: Globals;
@group(1) @binding(0) var points_depth: texture_2d<f32>;
@group(2) @binding(0) var<uniform> tile: Tile;
@group(3) @binding(0) var image: texture_2d<f32>;
@group(3) @binding(1) var image_sampler: sampler;
@group(3) @binding(2) var heights: texture_2d<f32>;

struct VertexOutput {
    @builtin(position) position: vec4<f32>,
    // In texels of the tile's texture.
    @location(0) uv: vec2<f32>,
    // Relative to the frame's origin, for clipping to a subcloud.
    @location(1) ground: vec3<f32>,
    @location(2) shade: f32,
}

// The corners of a quad's two triangles.
fn quad_corner(index: u32) -> vec2<u32> {
    var corners = array<vec2<u32>, 6>(
        vec2(0u, 0u), vec2(1u, 0u), vec2(0u, 1u),
        vec2(0u, 1u), vec2(1u, 0u), vec2(1u, 1u),
    );
    return corners[index];
}

// `p` pushed `tile.push_px` pixels' worth away from the camera, projected.
fn project(p: vec3<f32>) -> vec4<f32> {
    var away = g.forward.xyz;
    var distance = 1.0;
    if g.eye.w > 0.5 {
        let from_eye = p - g.eye.xyz;
        distance = max(length(from_eye), 1e-6);
        away = from_eye / distance;
    }
    let pushed = p + away * (tile.push_px * distance * g.forward.w);
    return g.view_proj * vec4(pushed, 1.0);
}

fn ground_at(uv: vec2<f32>) -> vec2<f32> {
    return tile.corner + uv.x * tile.axis_col + uv.y * tile.axis_row;
}

@vertex
fn vs_quad(@builtin(vertex_index) index: u32) -> VertexOutput {
    let uv = mix(tile.rect_min, tile.rect_max, vec2<f32>(quad_corner(index)));
    let p = vec3(ground_at(uv), tile.z);
    var out: VertexOutput;
    out.position = project(p);
    out.uv = uv;
    out.ground = p;
    out.shade = 1.0;
    return out;
}

fn is_nan(x: f32) -> bool {
    // Bit test, as a comparison may be optimised away.
    return (bitcast<u32>(x) & 0x7fffffffu) > 0x7f800000u;
}

fn height_at(texel: vec2<i32>) -> f32 {
    return textureLoad(heights, texel, 0).r;
}

@vertex
fn vs_surface(@builtin(vertex_index) index: u32) -> VertexOutput {
    let across = max(u32(tile.rect_max.x), 1u);
    let cell = index / 6u;
    let first = vec2<i32>(tile.rect_min) + vec2<i32>(i32(cell % across), i32(cell / across));
    let h00 = height_at(first);
    let h10 = height_at(first + vec2(1, 0));
    let h01 = height_at(first + vec2(0, 1));
    let h11 = height_at(first + vec2(1, 1));
    var out: VertexOutput;
    // A cell with any corner missing is a hole: all its vertices at one
    // spot outside clip space.
    if is_nan(h00) || is_nan(h10) || is_nan(h01) || is_nan(h11) {
        out.position = vec4(2.0, 2.0, 2.0, 1.0);
        return out;
    }
    let corner = quad_corner(index % 6u);
    var corner_heights = array<f32, 4>(h00, h10, h01, h11);
    let texel = first + vec2<i32>(corner);
    // Vertices are at texel centres, but for those on the raster's edges.
    let at = vec2<f32>(texel);
    let uv = at + select(vec2(0.5), vec2(0.0), at == tile.edge_min)
        + select(vec2(0.0), vec2(0.5), at == tile.edge_max);
    let p = vec3(ground_at(uv), corner_heights[corner.x + 2u * corner.y] - tile.origin_z);
    // Shaded by the cell's slope, lit from the north-west.
    let along = tile.axis_col * 0.5;
    let down = tile.axis_row * 0.5;
    let dx = vec3(along * 2.0, (h10 + h11 - h00 - h01) * 0.5);
    let dy = vec3(down * 2.0, (h01 + h11 - h00 - h10) * 0.5);
    var normal = normalize(cross(dx, dy));
    if normal.z < 0.0 {
        normal = -normal;
    }
    let light = normalize(vec3(-1.0, 1.0, 1.5));
    out.position = project(p);
    out.uv = uv;
    out.ground = p;
    out.shade = 0.45 + 0.55 * max(dot(normal, light), 0.0);
    return out;
}

// Whether `p` is outside the subcloud shown.
fn is_clipped(p: vec3<f32>) -> bool {
    for (var i = 0; i < 4; i++) {
        if dot(g.clip_planes[i], vec4(p, 1.0)) < 0.0 {
            return true;
        }
    }
    let circle = g.clip_circle;
    return circle.w > 0.0 && distance(p.xy, circle.xy) > circle.z;
}

// Whether a point is drawn in front of this fragment.
fn behind_points(position: vec4<f32>) -> bool {
    let points = textureLoad(points_depth, vec2<i32>(position.xy), 0).r;
    return points < position.z;
}

fn ramp(height: f32) -> vec3<f32> {
    let t = clamp((height - g.ramp.x) / max(g.ramp.y - g.ramp.x, 1e-6), 0.0, 1.0);
    return viridis(t);
}

@fragment
fn fs_image(in: VertexOutput) -> @location(0) vec4<f32> {
    // Sampled before any discard, where derivatives are still defined.
    let color = textureSample(image, image_sampler, in.uv / tile.tex_size);
    let alpha = color.a * tile.opacity;
    if alpha < 0.5 / 255.0 || is_clipped(in.ground) || behind_points(in.position) {
        discard;
    }
    return vec4(color.rgb, alpha);
}

@fragment
fn fs_flat(in: VertexOutput) -> @location(0) vec4<f32> {
    let last = vec2<i32>(tile.tex_size) - 1;
    let texel = clamp(vec2<i32>(floor(in.uv)), vec2(0), last);
    let height = height_at(texel);
    if is_nan(height) || is_clipped(in.ground) || behind_points(in.position) {
        discard;
    }
    return vec4(ramp(height - tile.origin_z), tile.opacity);
}

@fragment
fn fs_surface(in: VertexOutput) -> @location(0) vec4<f32> {
    if is_clipped(in.ground) || behind_points(in.position) {
        discard;
    }
    return vec4(ramp(in.ground.z) * in.shade, tile.opacity);
}

// The same polynomial fit of viridis as points.wgsl.
fn viridis(t: f32) -> vec3<f32> {
    let c0 = vec3(0.2777273272234177, 0.005407344544966578, 0.3340998053353061);
    let c1 = vec3(0.1050930431085774, 1.404613529898575, 1.384590162594685);
    let c2 = vec3(-0.3308618287255563, 0.214847559468213, 0.09509516302823659);
    let c3 = vec3(-4.634230498983486, -5.799100973351585, -19.33244095627987);
    let c4 = vec3(6.228269936347081, 14.17993336680509, 56.69055260068105);
    let c5 = vec3(4.776384997670288, -13.74514537774601, -65.35303263337234);
    let c6 = vec3(-5.435455855934631, 4.645852612178535, 26.3124352495832);
    return c0 + t * (c1 + t * (c2 + t * (c3 + t * (c4 + t * (c5 + t * c6)))));
}
