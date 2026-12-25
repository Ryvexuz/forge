@group(0) @binding(0) var<uniform> g: Globals;
@group(0) @binding(1) var veil: texture_2d<f32>;
// What the layer was drawn against.
@group(0) @binding(2) var guide: texture_depth_2d;
@group(0) @binding(3) var depths: texture_depth_multisampled_2d;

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
    let a = vec4<f32>(sample_at(pixel, 0), sample_at(pixel, 1), sample_at(pixel, 2), sample_at(pixel, 3));
    return apart(min(min(a.x, a.y), min(a.z, a.w)), max(max(a.x, a.y), max(a.z, a.w))) > 1.0;
}

// What the layer has around a pixel in front of something this far away.
fn nearby(pixel: vec2<i32>, away: f32) -> vec4<f32> {
    let limit = vec2<i32>(textureDimensions(veil)) - 1;
    if (features == 1u) {
        let at = (vec2<f32>(pixel) + 0.5) * 0.5 - 0.5;
        let base = vec2<i32>(floor(at));
        let f = at - floor(at);
        var sum = vec4<f32>(0.0);
        var total = 0.0;
        for (var i = 0; i < 4; i = i + 1) {
            let step = vec2<i32>(i & 1, i >> 1u);
            let texel = clamp(base + step, vec2<i32>(0), limit);
            let near = select(1.0 - f, f, step == vec2<i32>(1));
            let gap = min(apart(guide_at(texel), away), 1e4);
            let weight = (near.x * near.y + 0.001) / (1.0 + gap * gap * gap);
            sum = sum + textureLoad(veil, texel, 0) * weight;
            total = total + weight;
        }
        return sum / total;
    }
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

// The same for a pixel that shows one surface.
fn inside(pixel: vec2<i32>) -> vec4<f32> {
    if (features == 1u) {
        return nearby(pixel, sample_at(pixel, 0));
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
    return laid(nearby(pixel, sample_at(pixel, i32(index))), in.clip);
}
