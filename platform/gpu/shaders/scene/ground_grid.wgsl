// Ground whose points are all in one texture, as large as its grid.
@group(2) @binding(0) var<uniform> land: Land;
@group(2) @binding(1) var heights: texture_2d<f32>;
@group(2) @binding(2) var slopes: texture_2d<f32>;      // metres of height per metre along x and z
@group(2) @binding(3) var mix_a: texture_2d<f32>;       // share of the first four layers, then the rest
@group(2) @binding(4) var mix_b: texture_2d<f32>;

// What there is at one place of the ground.
struct Found {
    slope: vec2<f32>,
    first: vec4<f32>,
    second: vec4<f32>,
    missing: bool,
};

fn corner_of(node: vec3<u32>, index: u32) -> vec3<f32> {
    return land_corner(land, heights, node, index);
}

fn found_at(place: vec2<f32>, grain: f32) -> Found {
    let along = (place - land.center.xz) / land.size.xy + 0.5;
    let grid = vec2<f32>(textureDimensions(mix_a));
    let mixed = (along * (grid - 1.0) + 0.5) / grid;
    var out: Found;
    out.slope = textureSample(slopes, clamped,
        (along * land.size.zw + 0.5) / (land.size.zw + 1.0)).rg;
    out.first = textureSample(mix_a, clamped, mixed);
    out.second = textureSample(mix_b, clamped, mixed);
    out.missing = false;
    return out;
}
