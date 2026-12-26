@group(0) @binding(0) var<uniform> g: Globals;
@group(0) @binding(1) var veil: texture_2d<f32>;
// What the layer was drawn against.
@group(0) @binding(2) var guide: texture_depth_2d;
@group(0) @binding(3) var depths: Depths;

// 1 when the layer has half the size of the picture.
override features: u32 = 0u;

// How far apart two distances are, against what belongs to one surface.
fn apart(a: f32, b: f32) -> f32 {
    return abs(a - b) / (0.02 * looks_away(min(a, b)) + 0.02);
}

fn sample_at(pixel: vec2<i32>, i: i32) -> f32 {
    return distance_of(textureLoad(depths, pixel, i));
}

fn guide_at(texel: vec2<i32>) -> f32 {
    return distance_of(textureLoad(guide, texel, 0));
}

// Whether the samples of a pixel show more than one surface.
fn at_edge(pixel: vec2<i32>) -> bool {
    if (SAMPLES == 1) {
        return false;
    }
    let a = vec4<f32>(sample_at(pixel, 0), sample_at(pixel, 1), sample_at(pixel, 2), sample_at(pixel, 3));
    return apart(min(min(a.x, a.y), min(a.z, a.w)), max(max(a.x, a.y), max(a.z, a.w))) > 1.0;
}

// What a layer of half the size has around a pixel, and how much each of that counts by its place
// alone.
struct Around {
    veil: array<vec4<f32>, 4>,
    near: vec4<f32>,
};

fn texel_of(pixel: vec2<i32>, i: i32) -> vec2<i32> {
    let limit = vec2<i32>(textureDimensions(veil)) - 1;
    let base = vec2<i32>(floor((vec2<f32>(pixel) + 0.5) * 0.5 - 0.5));
    return clamp(base + vec2<i32>(i & 1, i >> 1u), vec2<i32>(0), limit);
}

fn around(pixel: vec2<i32>) -> Around {
    var out: Around;
    let f = fract((vec2<f32>(pixel) + 0.5) * 0.5 - 0.5);
    out.near = vec4<f32>((1.0 - f.x) * (1.0 - f.y), f.x * (1.0 - f.y), (1.0 - f.x) * f.y, f.x * f.y)
        + 0.001;
    for (var i = 0; i < 4; i = i + 1) {
        out.veil[i] = textureLoad(veil, texel_of(pixel, i), 0);
    }
    return out;
}

fn is_empty(a: Around) -> bool {
    return all(max(max(a.veil[0], a.veil[1]), max(a.veil[2], a.veil[3])) <= vec4<f32>(0.0));
}

// What the layer was drawn against there.
fn walls(pixel: vec2<i32>) -> vec4<f32> {
    return vec4<f32>(guide_at(texel_of(pixel, 0)), guide_at(texel_of(pixel, 1)),
        guide_at(texel_of(pixel, 2)), guide_at(texel_of(pixel, 3)));
}

// The part of it that lies in front of something this far away.
fn before(a: Around, walls: vec4<f32>, away: f32) -> vec4<f32> {
    let gap = min(abs(walls - away) / (0.02 * vec4<f32>(looks_away(min(walls.x, away)),
        looks_away(min(walls.y, away)), looks_away(min(walls.z, away)),
        looks_away(min(walls.w, away))) + 0.02), vec4<f32>(1e4));
    let weight = a.near / (1.0 + gap * gap * gap);
    return (a.veil[0] * weight.x + a.veil[1] * weight.y + a.veil[2] * weight.z
        + a.veil[3] * weight.w) / dot(weight, vec4<f32>(1.0));
}

// What a layer of full size has nearest to a pixel in front of something this far away.
fn nearby(pixel: vec2<i32>, away: f32) -> vec4<f32> {
    let limit = vec2<i32>(textureDimensions(veil)) - 1;
    var best = pixel;
    var least = apart(guide_at(pixel), away);
    for (var i = 0; i < 4; i = i + 1) {
        let step = select(vec2<i32>(0, i * 2 - 5), vec2<i32>(i * 2 - 1, 0), i < 2);
        let other = clamp(pixel + step, vec2<i32>(0), limit);
        let gap = apart(guide_at(other), away);
        if (gap < least) {
            best = other;
            least = gap;
        }
    }
    return textureLoad(veil, best, 0);
}

// The same for a layer of either size.
fn found(pixel: vec2<i32>, away: f32) -> vec4<f32> {
    if (features == 1u) {
        return before(around(pixel), walls(pixel), away);
    }
    return nearby(pixel, away);
}

// The same for a pixel that shows one surface.
fn inside(pixel: vec2<i32>) -> vec4<f32> {
    if (features == 1u) {
        return found(pixel, sample_at(pixel, 0));
    }
    return textureLoad(veil, pixel, 0);
}

fn laid(color: vec4<f32>, clip: vec4<f32>) -> vec4<f32> {
    if (color.a <= 0.0 && max(color.r, max(color.g, color.b)) <= 0.0) {
        discard;
    }
    return vec4<f32>(stored(color.rgb, clip.xy), color.a);
}

// Lays the layer over the scene where all samples of a pixel show the same surface.
@fragment
fn fs_veil(in: Quad) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(in.clip.xy);
    if (at_edge(pixel)) {
        discard;
    }
    return laid(inside(pixel), in.clip);
}

// The rest: each sample takes what lies in front of its own surface.
@fragment
fn fs_veil_edges(in: Quad, @builtin(sample_index) index: u32) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(in.clip.xy);
    if (!at_edge(pixel)) {
        discard;
    }
    return laid(found(pixel, sample_at(pixel, i32(index))), in.clip);
}
