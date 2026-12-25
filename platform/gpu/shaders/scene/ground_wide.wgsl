// Ground of which the graphics card has what is near.
@group(2) @binding(0) var<uniform> land: Wide;
@group(2) @binding(1) var heights: texture_2d_array<u32>;
@group(2) @binding(2) var slopes: texture_2d_array<f32>;    // metres of height per metre along x and z
@group(2) @binding(3) var mix_a: texture_2d_array<f32>;     // share of the first four layers, then the rest
@group(2) @binding(4) var mix_b: texture_2d_array<f32>;

struct Found {
    slope: vec2<f32>,
    first: vec4<f32>,
    second: vec4<f32>,
    missing: bool,
};

fn corner_of(node: vec3<u32>, index: u32) -> vec3<f32> {
    return wide_corner(node, index);
}

fn found_in(start: u32, along: vec2<f32>) -> Found {
    let last = u32(land.reach.z);
    var out: Found;
    var level = start;
    loop {
        let point = along / f32(1u << level);
        let kept = kept_at(level, vec2<u32>(point));
        if (kept.there || level >= last) {
            let at = (vec2<f32>(kept.texel) + point - vec2<f32>(kept.first) + 0.5)
                / vec2<f32>(textureDimensions(slopes));
            out.slope = textureSampleLevel(slopes, clamped, at, level, 0.0).rg;
            out.first = textureSampleLevel(mix_a, clamped, at, level, 0.0);
            out.second = textureSampleLevel(mix_b, clamped, at, level, 0.0);
            break;
        }
        level = level + 1u;
    }
    return out;
}

fn found_at(place: vec2<f32>, grain: f32) -> Found {
    let along = along_of(place);
    let cell = land.size.x / land.size.z;
    let small = log2(max(grain / cell, 1.0));
    let level = min(max(small, level_of(place)), land.reach.z);
    let finer = u32(level);
    let part = level - f32(finer);
    var out = found_in(finer, along);
    if (part > 0.0) {
        let next = found_in(finer + 1u, along);
        out.slope = mix(out.slope, next.slope, part);
        out.first = mix(out.first, next.first, part);
        out.second = mix(out.second, next.second, part);
    }
    out.missing = missing_at(place);
    return out;
}
