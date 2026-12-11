// Draws each point as a screen-space quad (6 vertices, one instance per point),
// trimmed to a circle in the fragment shader. The vertex entry point picks the
// colour: `vs_height` (viridis ramp on Z, or grey for a node without values
// of the dimension coloured by), `vs_rgb` (the file's colours), `vs_class`
// (a colour per LAS class, dropping hidden classes) or `vs_dimension` (viridis
// ramp on a value per point). The `_lifted` variants draw each point
// at a height from a separate buffer (one read from an extra dimension)
// instead of its Z. The `_filtered` variants of each also take the point's
// values of up to four dimensions filtered by, and drop the points that fail
// the node's filters (`Node::filters`); nodes no filter applies to are drawn
// with the plain ones.

struct Uniforms {
    view_proj: mat4x4<f32>,
    viewport_size: vec2<f32>,
    point_size: f32,
    z_min: f32,
    z_max: f32,
    // Keeps the fields after it where renderer.rs has them.
    _padding: f32,
    // Pixels per metre at 1 m depth (perspective, where clip w is the depth)
    // or at any depth (orthographic, where w is 1).
    pixel_scale: f32,
    // The LOD's target spacing in pixels.
    target_spacing: f32,
    // (fill, min px, max px, on): when on > 0, points are sized by their
    // spacing on screen instead of `point_size`.
    adaptive: vec4<f32>,
    // Points are drawn only inside all four planes: dot(plane, (p, 1)) >= 0.
    // (0, 0, 0, 1) keeps everything.
    clip_planes: array<vec4<f32>, 4>,
    // Points must also be inside this circle on the ground when w > 0:
    // (centre x, centre y, radius, on).
    clip_circle: vec4<f32>,
    // RGB for each LAS class; w is 1 if the class is drawn, 0 if it's
    // hidden (only colouring by class hides any).
    class_colors: array<vec4<f32>, 256>,
};

@group(0) @binding(0) var<uniform> u: Uniforms;

// The node being drawn: where it is, for adaptive sizes, and what differs
// between its cloud and the other.
struct Node {
    // Where the node's octants meet.
    centre: vec3<f32>,
    // Metres between the node's points.
    spacing: f32,
    // For each octant, the spacing of the finest node drawn in it (this one,
    // or one below it): octants 0 to 3, then 4 to 7. An octant is numbered
    // 1 for upper X + 2 for upper Y + 4 for upper Z.
    finest: array<vec4<f32>, 2>,
    // Multiplies RGB after unpacking: 1 for 16-bit colour, 257 for files that
    // store 8-bit values in the 16-bit fields.
    color_scale: f32,
    // Above 0: the node's points have no value of the dimension coloured by
    // (yet), so `vs_height` draws them grey.
    no_value: f32,
    // The values at the ends of the ramp, less the node's offset (which
    // its values had taken off too).
    scalar_range: vec2<f32>,
    // How many of `filters` apply: a point is drawn only if it passes them
    // all. Only the `_filtered` entry points read them.
    filter_count: u32,
    // Which of the frame's drawn nodes this is, counting from 1: what
    // `fs_pick` reports a point of this node as.
    pick_id: u32,
    // Half the side of the node's cube: an octant's side.
    half_side: f32,
    // A uniform's array must start at a multiple of 16 bytes.
    _padding: u32,
    filters: array<Filter, 4>,
    // For each octant, where the nodes below it that `finest` counts have
    // points: bit x + 4 y + 16 z of a 64-bit mask set for the cell x, y, z
    // (each a quarter of the octant's side) from the octant's lowest corner.
    // Each mask is two u32s, low half first, two octants to a vec4.
    finer_cells: array<vec4<u32>, 4>,
};

// One filter, as it applies to the node's points.
struct Filter {
    // Which of the point's filter values it tests: 0 to 3.
    column: u32,
    // 0 >, 1 >=, 2 <, 3 <=, 4 =, 5 != (`Comparison::ALL` in filter.rs).
    comparison: u32,
    // What the value is compared with, less the column's offset in this
    // node (which its values had taken off too).
    value: f32,
    _padding: f32,
};

// What points without a value are drawn in.
const NO_VALUE_GREY = vec3<f32>(0.5, 0.5, 0.5);

@group(1) @binding(0) var<uniform> node: Node;

// Which quad corner, and which point, a vertex is, and the point's class
// bits: its LAS class in the low 8 bits, then `LONE` and `DENSE`
// (`class_bits` in renderer.rs).
struct Ids {
    @builtin(vertex_index) vertex: u32,
    @builtin(instance_index) point: u32,
    @location(4) class_bits: u32,
};

// Set in `Ids::class_bits` for a point with too few others of its node near
// it to be on a surface. `lod::LONE` << 8.
const LONE = 256u;
// Set for a point whose node holds as many points around it as its level
// takes, so the nodes below hold more between them. `lod::DENSE` << 8.
const DENSE = 512u;

struct VertexOutput {
    @builtin(position) clip_position: vec4<f32>,
    @location(0) corner: vec2<f32>,
    @location(1) color: vec3<f32>,
    // (the node's `pick_id`, the point's index in it), for `fs_pick`.
    @location(2) @interpolate(flat) pick: vec2<u32>,
};

@vertex
fn vs_height(
    ids: Ids,
    @location(0) position: vec3<f32>,
) -> VertexOutput {
    return height_vertex(ids, position, position);
}

@vertex
fn vs_rgb(
    ids: Ids,
    @location(0) position: vec3<f32>,
    // Unorm16x4: the GPU divides the stored u16s by 65535.
    @location(1) color: vec4<f32>,
) -> VertexOutput {
    return rgb_vertex(ids, position, position, color);
}

@vertex
fn vs_class(
    ids: Ids,
    @location(0) position: vec3<f32>,
) -> VertexOutput {
    return class_vertex(ids, position, position);
}

@vertex
fn vs_dimension(
    ids: Ids,
    @location(0) position: vec3<f32>,
    @location(1) value: f32,
) -> VertexOutput {
    return dimension_vertex(ids, position, position, value);
}

@vertex
fn vs_height_lifted(
    ids: Ids,
    @location(0) position: vec3<f32>,
    @location(2) height: f32,
) -> VertexOutput {
    return height_vertex(ids, vec3(position.xy, height), position);
}

@vertex
fn vs_rgb_lifted(
    ids: Ids,
    @location(0) position: vec3<f32>,
    @location(1) color: vec4<f32>,
    @location(2) height: f32,
) -> VertexOutput {
    return rgb_vertex(ids, vec3(position.xy, height), position, color);
}

@vertex
fn vs_class_lifted(
    ids: Ids,
    @location(0) position: vec3<f32>,
    @location(2) height: f32,
) -> VertexOutput {
    return class_vertex(ids, vec3(position.xy, height), position);
}

@vertex
fn vs_dimension_lifted(
    ids: Ids,
    @location(0) position: vec3<f32>,
    @location(1) value: f32,
    @location(2) height: f32,
) -> VertexOutput {
    return dimension_vertex(ids, vec3(position.xy, height), position, value);
}

// The same eight, filtered: each first drops the point if it fails a filter.

@vertex
fn vs_height_filtered(
    ids: Ids,
    @location(0) position: vec3<f32>,
    @location(3) filter_values: vec4<f32>,
) -> VertexOutput {
    if fails_filters(filter_values) {
        return dropped();
    }
    return height_vertex(ids, position, position);
}

@vertex
fn vs_rgb_filtered(
    ids: Ids,
    @location(0) position: vec3<f32>,
    @location(1) color: vec4<f32>,
    @location(3) filter_values: vec4<f32>,
) -> VertexOutput {
    if fails_filters(filter_values) {
        return dropped();
    }
    return rgb_vertex(ids, position, position, color);
}

@vertex
fn vs_class_filtered(
    ids: Ids,
    @location(0) position: vec3<f32>,
    @location(3) filter_values: vec4<f32>,
) -> VertexOutput {
    if fails_filters(filter_values) {
        return dropped();
    }
    return class_vertex(ids, position, position);
}

@vertex
fn vs_dimension_filtered(
    ids: Ids,
    @location(0) position: vec3<f32>,
    @location(1) value: f32,
    @location(3) filter_values: vec4<f32>,
) -> VertexOutput {
    if fails_filters(filter_values) {
        return dropped();
    }
    return dimension_vertex(ids, position, position, value);
}

@vertex
fn vs_height_lifted_filtered(
    ids: Ids,
    @location(0) position: vec3<f32>,
    @location(2) height: f32,
    @location(3) filter_values: vec4<f32>,
) -> VertexOutput {
    if fails_filters(filter_values) {
        return dropped();
    }
    return height_vertex(ids, vec3(position.xy, height), position);
}

@vertex
fn vs_rgb_lifted_filtered(
    ids: Ids,
    @location(0) position: vec3<f32>,
    @location(1) color: vec4<f32>,
    @location(2) height: f32,
    @location(3) filter_values: vec4<f32>,
) -> VertexOutput {
    if fails_filters(filter_values) {
        return dropped();
    }
    return rgb_vertex(ids, vec3(position.xy, height), position, color);
}

@vertex
fn vs_class_lifted_filtered(
    ids: Ids,
    @location(0) position: vec3<f32>,
    @location(2) height: f32,
    @location(3) filter_values: vec4<f32>,
) -> VertexOutput {
    if fails_filters(filter_values) {
        return dropped();
    }
    return class_vertex(ids, vec3(position.xy, height), position);
}

@vertex
fn vs_dimension_lifted_filtered(
    ids: Ids,
    @location(0) position: vec3<f32>,
    @location(1) value: f32,
    @location(2) height: f32,
    @location(3) filter_values: vec4<f32>,
) -> VertexOutput {
    if fails_filters(filter_values) {
        return dropped();
    }
    return dimension_vertex(ids, vec3(position.xy, height), position, value);
}

// Whether a point whose filter values are `values` fails any of the node's
// filters. Must match `PointFilter::keeps` in filter.rs.
fn fails_filters(values: vec4<f32>) -> bool {
    for (var i = 0u; i < min(node.filter_count, 4u); i++) {
        let test = node.filters[i];
        if !passes(values[min(test.column, 3u)], test.comparison, test.value) {
            return true;
        }
    }
    return false;
}

// Whether `value` compares with `against` as `comparison` says (see `Filter`).
// A NaN value, one that couldn't be read, never passes.
fn passes(value: f32, comparison: u32, against: f32) -> bool {
    if is_nan(value) {
        return false;
    }
    switch comparison {
        case 0u: { return value > against; }
        case 1u: { return value >= against; }
        case 2u: { return value < against; }
        case 3u: { return value <= against; }
        case 4u: { return value == against; }
        default: { return value != against; }
    }
}

// Tested on the bits: compilers may assume floats are never NaN, and fold
// `value != value` to false.
fn is_nan(value: f32) -> bool {
    let bits = bitcast<u32>(value);
    return (bits & 0x7f800000u) == 0x7f800000u && (bits & 0x007fffffu) != 0u;
}

// `position` is where the point is drawn; `in_octree` is where it is in the
// octree (its file Z), which tells which octant of its node it's in.

fn height_vertex(ids: Ids, position: vec3<f32>, in_octree: vec3<f32>) -> VertexOutput {
    if node.no_value > 0.0 {
        return point_vertex(ids, position, in_octree, NO_VALUE_GREY);
    }
    let t = clamp((position.z - u.z_min) / max(u.z_max - u.z_min, 1e-6), 0.0, 1.0);
    return point_vertex(ids, position, in_octree, viridis(t));
}

fn dimension_vertex(
    ids: Ids,
    position: vec3<f32>,
    in_octree: vec3<f32>,
    value: f32,
) -> VertexOutput {
    let range = node.scalar_range;
    let span = range.y - range.x;
    // A range given backwards runs the ramp backwards.
    let t = clamp((value - range.x) / select(span, 1e-6, abs(span) < 1e-6), 0.0, 1.0);
    return point_vertex(ids, position, in_octree, viridis(t));
}

fn rgb_vertex(
    ids: Ids,
    position: vec3<f32>,
    in_octree: vec3<f32>,
    color: vec4<f32>,
) -> VertexOutput {
    let rgb = min(color.rgb * node.color_scale, vec3(1.0));
    return point_vertex(ids, position, in_octree, rgb);
}

fn class_vertex(
    ids: Ids,
    position: vec3<f32>,
    in_octree: vec3<f32>,
) -> VertexOutput {
    let entry = u.class_colors[ids.class_bits & 255u];
    if entry.w <= 0.0 {
        return dropped();
    }
    return point_vertex(ids, position, in_octree, entry.rgb);
}

// The point's diameter in pixels, when its clip-space w is `w`. Must match
// `AdaptiveSize::diameter_px` in renderer.rs.
fn diameter_px(w: f32, in_octree: vec3<f32>, class_bits: u32) -> f32 {
    let adaptive = u.adaptive;
    if adaptive.w <= 0.0 {
        return u.point_size;
    }
    // The node's spacing on screen at this point's depth.
    let spacing_px = node.spacing * u.pixel_scale / max(w, 1e-6);
    // Finer nodes drawn in this point's octant add points between its
    // node's, so its neighbours are closer: halve the spacing once per
    // level the LOD refined here (until it was within the target), but not
    // below the finest node actually drawn there, where that has points.
    // Only a dense point has finer nodes' points around it; a lone point
    // has no surface around it to leave gaps in, so no floor at all.
    let halvings = max(ceil(log2(spacing_px / max(u.target_spacing, 1e-6))), 0.0);
    let refined = spacing_px * exp2(-halvings);
    var floor_m = node.spacing;
    if (class_bits & LONE) != 0u {
        floor_m = 0.0;
    } else if (class_bits & DENSE) != 0u {
        floor_m = finest_spacing(in_octree);
    }
    let floor_px = floor_m * u.pixel_scale / max(w, 1e-6);
    let spacing = min(spacing_px, max(refined, floor_px));
    return clamp(adaptive.x * spacing, adaptive.y, adaptive.z);
}

// The spacing of the finest node drawn around a point of this node at
// `in_octree`, in metres: the finest below it in its octant if that has
// points in its cell (`node.finer_cells`), else the node's own. Must match
// `FinerBelow::floor_at` in lod.rs.
fn finest_spacing(in_octree: vec3<f32>) -> f32 {
    let d = in_octree - node.centre;
    let upper = d >= vec3(0.0);
    let octant = select(0u, 1u, upper.x) | select(0u, 2u, upper.y) | select(0u, 4u, upper.z);
    // Where the point is in its octant, in quarters of its side.
    let within = d + select(vec3(node.half_side), vec3(0.0), upper);
    let xyz = vec3<u32>(clamp(floor(within / node.half_side * 4.0), vec3(0.0), vec3(3.0)));
    let cell = xyz.x + 4u * xyz.y + 16u * xyz.z;
    let word = node.finer_cells[octant / 2u][(octant % 2u) * 2u + cell / 32u];
    if ((word >> (cell % 32u)) & 1u) == 0u {
        return node.spacing;
    }
    return node.finest[octant / 4u][octant % 4u];
}

fn point_vertex(
    ids: Ids,
    position: vec3<f32>,
    in_octree: vec3<f32>,
    color: vec3<f32>,
) -> VertexOutput {
    var corners = array<vec2<f32>, 6>(
        vec2(-1.0, -1.0), vec2(1.0, -1.0), vec2(1.0, 1.0),
        vec2(-1.0, -1.0), vec2(1.0, 1.0), vec2(-1.0, 1.0),
    );
    let corner = corners[ids.vertex];

    if is_clipped(position) {
        return dropped();
    }

    var out: VertexOutput;

    let center = u.view_proj * vec4(position, 1.0);
    // Offset in NDC so the quad is the diameter in pixels whatever the depth.
    // Multiplying by w undoes the perspective divide the GPU applies afterwards.
    let offset = corner * diameter_px(center.w, in_octree, ids.class_bits) / u.viewport_size
        * center.w;

    out.clip_position = vec4(center.xy + offset, center.zw);
    out.corner = corner;
    out.color = color;
    out.pick = vec2(node.pick_id, ids.point);
    return out;
}

// A vertex of a point that isn't drawn: all 6 at one spot outside clip
// space, so the quad has no area and the GPU drops it.
fn dropped() -> VertexOutput {
    var out: VertexOutput;
    out.clip_position = vec4(2.0, 2.0, 2.0, 1.0);
    return out;
}

// Whether a point is outside the subcloud being shown.
fn is_clipped(position: vec3<f32>) -> bool {
    for (var i = 0; i < 4; i++) {
        if dot(u.clip_planes[i], vec4(position, 1.0)) < 0.0 {
            return true;
        }
    }
    let circle = u.clip_circle;
    return circle.w > 0.0 && distance(position.xy, circle.xy) > circle.z;
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    if dot(in.corner, in.corner) > 1.0 {
        discard;
    }
    return vec4(in.color, 1.0);
}

// Instead of a colour, which point this is and how deep, for reading back
// the point under one pixel: (the node's pick id, the point's index, the
// depth's bits, 1). The pick pass draws into a target of just that pixel.
@fragment
fn fs_pick(in: VertexOutput) -> @location(0) vec4<u32> {
    if dot(in.corner, in.corner) > 1.0 {
        discard;
    }
    return vec4(in.pick.x, in.pick.y, bitcast<u32>(in.clip_position.z), 1u);
}

// Polynomial fit of the viridis colour map (https://www.shadertoy.com/view/WlfXRN).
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
