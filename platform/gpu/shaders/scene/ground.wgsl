// Height fields made of up to eight layers.
@group(2) @binding(0) var<uniform> land: Land;
@group(2) @binding(1) var heights: texture_2d<f32>;
@group(2) @binding(2) var slopes: texture_2d<f32>;      // metres of height per metre along x and z
@group(2) @binding(3) var mix_a: texture_2d<f32>;       // share of the first four layers, then the rest
@group(2) @binding(4) var mix_b: texture_2d<f32>;
@group(2) @binding(5) var color_0: texture_2d<f32>;
@group(2) @binding(6) var color_1: texture_2d<f32>;
@group(2) @binding(7) var color_2: texture_2d<f32>;
@group(2) @binding(8) var color_3: texture_2d<f32>;
@group(2) @binding(9) var color_4: texture_2d<f32>;
@group(2) @binding(10) var color_5: texture_2d<f32>;
@group(2) @binding(11) var color_6: texture_2d<f32>;
@group(2) @binding(12) var color_7: texture_2d<f32>;
@group(2) @binding(13) var bump_0: texture_2d<f32>;
@group(2) @binding(14) var bump_1: texture_2d<f32>;
@group(2) @binding(15) var bump_2: texture_2d<f32>;
@group(2) @binding(16) var bump_3: texture_2d<f32>;
@group(2) @binding(17) var bump_4: texture_2d<f32>;
@group(2) @binding(18) var bump_5: texture_2d<f32>;
@group(2) @binding(19) var bump_6: texture_2d<f32>;
@group(2) @binding(20) var bump_7: texture_2d<f32>;

struct GroundOut {
    // The depth pass has to land on exactly the same values.
    @invariant @builtin(position) clip: vec4<f32>,
    @location(0) world: vec3<f32>,
};

@vertex
fn vs_ground(@builtin(vertex_index) index: u32, @location(0) node: vec3<u32>) -> GroundOut {
    let world = land_corner(land, heights, node, index);
    return GroundOut(g.view_proj * vec4<f32>(world, 1.0), world);
}

fn layer_color(i: i32, uv: vec2<f32>, dx: vec2<f32>, dy: vec2<f32>) -> vec3<f32> {
    switch i {
        case 0: { return textureSampleGrad(color_0, tiled, uv, dx, dy).rgb; }
        case 1: { return textureSampleGrad(color_1, tiled, uv, dx, dy).rgb; }
        case 2: { return textureSampleGrad(color_2, tiled, uv, dx, dy).rgb; }
        case 3: { return textureSampleGrad(color_3, tiled, uv, dx, dy).rgb; }
        case 4: { return textureSampleGrad(color_4, tiled, uv, dx, dy).rgb; }
        case 5: { return textureSampleGrad(color_5, tiled, uv, dx, dy).rgb; }
        case 6: { return textureSampleGrad(color_6, tiled, uv, dx, dy).rgb; }
        default: { return textureSampleGrad(color_7, tiled, uv, dx, dy).rgb; }
    }
}

fn layer_bump(i: i32, uv: vec2<f32>, dx: vec2<f32>, dy: vec2<f32>) -> vec3<f32> {
    switch i {
        case 0: { return textureSampleGrad(bump_0, tiled, uv, dx, dy).rgb; }
        case 1: { return textureSampleGrad(bump_1, tiled, uv, dx, dy).rgb; }
        case 2: { return textureSampleGrad(bump_2, tiled, uv, dx, dy).rgb; }
        case 3: { return textureSampleGrad(bump_3, tiled, uv, dx, dy).rgb; }
        case 4: { return textureSampleGrad(bump_4, tiled, uv, dx, dy).rgb; }
        case 5: { return textureSampleGrad(bump_5, tiled, uv, dx, dy).rgb; }
        case 6: { return textureSampleGrad(bump_6, tiled, uv, dx, dy).rgb; }
        default: { return textureSampleGrad(bump_7, tiled, uv, dx, dy).rgb; }
    }
}

struct Cover {
    color: vec3<f32>,
    roughness: f32,
    bend: vec3<f32>,        // what the relief adds to the normal
    soft: f32,
};

// Adds one layer as seen along one axis. `level` counts how often the picture has been enlarged.
fn add_layer(sum: ptr<function, Cover>, i: i32, uv: vec2<f32>, dx: vec2<f32>, dy: vec2<f32>,
    right: vec3<f32>, up: vec3<f32>, level: f32, share: f32) {
    let layer = land.layers[i];
    let scale = layer.tint.w * exp2(-ENLARGED * level);
    let at = uv * scale + level * vec2<f32>(0.37, 0.61);
    if (layer.traits.z > 0.5) {
        (*sum).color = (*sum).color
            + layer.tint.rgb * layer_color(i, at, dx * scale, dy * scale) * share;
    } else {
        (*sum).color = (*sum).color + layer.tint.rgb * share;
    }
    if (layer.traits.w > 0.5) {
        let n = layer_bump(i, at, dx * scale, dy * scale) * 2.0 - 1.0039216;
        (*sum).bend = (*sum).bend
            + (right * n.x + up * n.y) * (share * layer.traits.y / max(n.z, 0.25));
        // Where the picture is seen small its normals average out to less than one (Toksvig 2005).
        let len = max(length(n), 0.2);
        (*sum).soft = (*sum).soft + share * 2.0 * max(0.985 - len, 0.0) / len;
    }
}

// A picture that would repeat within this many pixels gives way to one 4.3 times as large, and so
// on, so that it never shows as a pattern in the distance.
const SMALLEST: f32 = 160.0;
const ENLARGED: f32 = 2.1;

@fragment
fn fs_ground(in: GroundOut, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    let pos = in.world;
    let dx = dpdx(pos);
    let dy = dpdy(pos);
    let along = (pos.xz - land.center.xz) / land.size.xy + 0.5;
    let slope = textureSample(slopes, clamped,
        (along * land.size.zw + 0.5) / (land.size.zw + 1.0)).rg;
    let grid = vec2<f32>(textureDimensions(mix_a));
    let place = (along * (grid - 1.0) + 0.5) / grid;
    let first = textureSample(mix_a, clamped, place);
    let second = textureSample(mix_b, clamped, place);
    let broad = 0.65 * textureSample(noise, tiled, pos.xz / 61.0).r
        + 0.35 * textureSample(noise, tiled, pos.zx / 17.0 + pos.y * 0.03).r;

    let upright = normalize(vec3<f32>(-slope.x, 1.0, -slope.y));
    // Pictures come from above, and from the side where it is steep. Squared twice, so that most
    // of the ground needs a single one.
    var sides = upright * upright;
    sides = sides * sides;
    sides = max(sides / (sides.x + sides.y + sides.z) - 0.08, vec3<f32>(0.0));
    sides = sides / (sides.x + sides.y + sides.z);
    let grain = max(length(dx), length(dy));

    var shares = array<f32, 8>(1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
    if (land.reach.y > 0.5) {
        shares = array<f32, 8>(first.x, first.y, first.z, first.w,
            second.x, second.y, second.z, second.w);
    }
    var sum: Cover;
    sum.color = vec3<f32>(0.0);
    sum.roughness = 0.0;
    sum.bend = vec3<f32>(0.0);
    sum.soft = 0.0;
    var total = 0.0;
    let x_axis = vec3<f32>(1.0, 0.0, 0.0);
    let y_axis = vec3<f32>(0.0, 1.0, 0.0);
    let z_axis = vec3<f32>(0.0, 0.0, 1.0);
    for (var i = 0; i < i32(land.center.w); i = i + 1) {
        let share = shares[i];
        if (share < 0.002) {
            continue;
        }
        total = total + share;
        let layer = land.layers[i];
        sum.roughness = sum.roughness + layer.traits.x * share;
        if (layer.traits.z + layer.traits.w < 0.5) {
            sum.color = sum.color + layer.tint.rgb * share;
            continue;
        }
        let small = max(log2(max(grain * layer.tint.w, 1e-6) * SMALLEST) / ENLARGED, 0.0);
        let level = min(floor(small), 4.0);
        let next = smoothstep(0.5, 1.0, small - level) * step(level, 3.5);
        // Broad differences in brightness break up what is left of the pattern.
        let shade = share * mix(0.86, 1.14, broad);
        for (var k = 0; k < 2; k = k + 1) {
            let part = select(1.0 - next, next, k == 1);
            if (part <= 0.0) {
                continue;
            }
            let l = level + f32(k);
            let w = sides * (part * shade);
            if (w.y > 0.0) {
                add_layer(&sum, i, pos.xz, dx.xz, dy.xz, x_axis, -z_axis, l, w.y);
            }
            if (w.x > 0.0) {
                add_layer(&sum, i, vec2<f32>(pos.z, -pos.y), vec2<f32>(dx.z, -dx.y),
                    vec2<f32>(dy.z, -dy.y), z_axis, y_axis, l, w.x);
            }
            if (w.z > 0.0) {
                add_layer(&sum, i, vec2<f32>(pos.x, -pos.y), vec2<f32>(dx.x, -dx.y),
                    vec2<f32>(dy.x, -dy.y), x_axis, y_axis, l, w.z);
            }
        }
    }
    let whole = 1.0 / max(total, 0.002);

    var b: Bare;
    b.base = sum.color * whole;
    b.metalness = 0.0;
    b.roughness = sum.roughness * whole;
    b.soft = min(sum.soft * whole, 0.4);
    b.open = 1.0;
    b.thin = 0.0;
    let side = select(-1.0, 1.0, front);
    b.face = upright * side;
    b.normal = normalize(upright + sum.bend * whole) * side;
    let color = shaded(b, pos, in.clip);
    return vec4<f32>(stored(hazed(color, pos), in.clip.xy), 1.0);
}
