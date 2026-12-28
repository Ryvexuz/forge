// Height fields made of up to eight layers. ground_grid.wgsl or ground_wide.wgsl comes before this
// and knows where their points are kept.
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
    let world = corner_of(node, index);
    return GroundOut(g.view_proj * vec4<f32>(world, 1.0), world);
}

fn layer_color(i: i32, uv: vec2<f32>, dx: vec2<f32>, dy: vec2<f32>) -> vec4<f32> {
    switch i {
        case 0: { return textureSampleGrad(color_0, tiled, uv, dx, dy); }
        case 1: { return textureSampleGrad(color_1, tiled, uv, dx, dy); }
        case 2: { return textureSampleGrad(color_2, tiled, uv, dx, dy); }
        case 3: { return textureSampleGrad(color_3, tiled, uv, dx, dy); }
        case 4: { return textureSampleGrad(color_4, tiled, uv, dx, dy); }
        case 5: { return textureSampleGrad(color_5, tiled, uv, dx, dy); }
        case 6: { return textureSampleGrad(color_6, tiled, uv, dx, dy); }
        default: { return textureSampleGrad(color_7, tiled, uv, dx, dy); }
    }
}

fn layer_bump(i: i32, uv: vec2<f32>, dx: vec2<f32>, dy: vec2<f32>) -> vec4<f32> {
    switch i {
        case 0: { return textureSampleGrad(bump_0, tiled, uv, dx, dy); }
        case 1: { return textureSampleGrad(bump_1, tiled, uv, dx, dy); }
        case 2: { return textureSampleGrad(bump_2, tiled, uv, dx, dy); }
        case 3: { return textureSampleGrad(bump_3, tiled, uv, dx, dy); }
        case 4: { return textureSampleGrad(bump_4, tiled, uv, dx, dy); }
        case 5: { return textureSampleGrad(bump_5, tiled, uv, dx, dy); }
        case 6: { return textureSampleGrad(bump_6, tiled, uv, dx, dy); }
        default: { return textureSampleGrad(bump_7, tiled, uv, dx, dy); }
    }
}

fn layer_texels(i: i32) -> vec2<f32> {
    switch i {
        case 0: { return vec2<f32>(textureDimensions(color_0)); }
        case 1: { return vec2<f32>(textureDimensions(color_1)); }
        case 2: { return vec2<f32>(textureDimensions(color_2)); }
        case 3: { return vec2<f32>(textureDimensions(color_3)); }
        case 4: { return vec2<f32>(textureDimensions(color_4)); }
        case 5: { return vec2<f32>(textureDimensions(color_5)); }
        case 6: { return vec2<f32>(textureDimensions(color_6)); }
        default: { return vec2<f32>(textureDimensions(color_7)); }
    }
}

// `graph_walk_layer` asks for this. It comes from walk.wgsl in the crate `materials`.
fn layer_high(i: i32, uv: vec2<f32>, level: f32) -> f32 {
    switch i {
        case 0: { return textureSampleLevel(color_0, tiled, uv, level).a; }
        case 1: { return textureSampleLevel(color_1, tiled, uv, level).a; }
        case 2: { return textureSampleLevel(color_2, tiled, uv, level).a; }
        case 3: { return textureSampleLevel(color_3, tiled, uv, level).a; }
        case 4: { return textureSampleLevel(color_4, tiled, uv, level).a; }
        case 5: { return textureSampleLevel(color_5, tiled, uv, level).a; }
        case 6: { return textureSampleLevel(color_6, tiled, uv, level).a; }
        default: { return textureSampleLevel(color_7, tiled, uv, level).a; }
    }
}

struct Cover {
    color: vec3<f32>,
    roughness: f32,
    bend: vec3<f32>,        // what the relief adds to the normal
    soft: f32,
    open: f32,
    shade: f32,             // of the sun, by what stands higher in the layer
    total: f32,
};

// Of several layers in one place the higher ones come first, as sand fills the gaps of stones.
fn stands_out(height: f32) -> f32 {
    return exp2(7.0 * (height - 0.5));
}

// Adds one layer as seen along one axis. `level` counts how often the picture has been enlarged.
fn add_layer(sum: ptr<function, Cover>, i: i32, uv: vec2<f32>, dx: vec2<f32>, dy: vec2<f32>,
    right: vec3<f32>, up: vec3<f32>, level: f32, share: f32, shade: f32) {
    let layer = land.layers[i];
    let scale = layer.tint.w * exp2(-ENLARGED * level);
    let step = scale * g.past.y;
    let at = uv * scale + level * vec2<f32>(0.37, 0.61);
    (*sum).total = (*sum).total + share;
    (*sum).open = (*sum).open + share;
    (*sum).roughness = (*sum).roughness + layer.traits.x * share;
    let lit = share * shade;
    if (layer.traits.z > 0.5) {
        (*sum).color = (*sum).color
            + layer.tint.rgb * layer_color(i, at, dx * step, dy * step).rgb * lit;
    } else {
        (*sum).color = (*sum).color + layer.tint.rgb * lit;
    }
    if (layer.traits.w > 0.5) {
        let n = layer_bump(i, at, dx * step, dy * step).rgb * 2.0 - 1.0039216;
        (*sum).bend = (*sum).bend
            + (right * n.x + up * n.y) * (lit * layer.traits.y / max(n.z, 0.25));
        // Where the picture is seen small its normals average out to less than one (Toksvig 2005).
        let len = max(length(n), 0.2);
        (*sum).soft = (*sum).soft + share * 2.0 * max(0.985 - len, 0.0) / len;
    }
}

// Dirt lies in the hollows of a layer and in patches, as in the ready-made materials.
fn dirt_on(layer: LandLayer, height: f32, broad: f32) -> f32 {
    return smoothstep(0.16, 0.56, 0.5 * (1.0 - height + broad) * layer.dirt.w);
}

// The same for a surface from pictures, which never repeats. `side` counts the axes.
fn lay_layer(sum: ptr<function, Cover>, i: i32, pos: vec3<f32>, dx: vec3<f32>, dy: vec3<f32>,
    right_of: vec3<f32>, up_of: vec3<f32>, side: f32, share: f32, broad: f32, upright: vec3<f32>) {
    let layer = land.layers[i];
    var right = right_of;
    var up = up_of;
    if (layer.laid.w > 0.5) {
        right = up_of;
        up = -right_of;
    }
    let whole = vec2<f32>(layer.tint.w, layer.more.x);
    let uv = vec2<f32>(dot(pos, right), -dot(pos, up)) * whole;
    let across = vec2<f32>(dot(dx, right), -dot(dx, up)) * whole;
    let down = vec2<f32>(dot(dy, right), -dot(dy, up)) * whole;
    let grain = max(length(across), length(down));
    var spots = graph_spots(uv, grain, layer.laid.xy, i32(layer.laid.z), side);
    var shade = 0.0;
    // Where another layer begins it gets flat, so that what both show stays in its place.
    let deep = graph_deep(dx, dy, upright, toward_eye(pos), g.sun_dir.xyz,
        layer.more.w * g.sun_dir.w * smoothstep(0.3, 0.7, share));
    if (deep.share > 0.0) {
        let walk = graph_walk_layer(i, graph_whole(spots), uv, vec2<f32>(dot(deep.view, right), -dot(deep.view, up)) * whole,
            vec2<f32>(dot(deep.sun, right), -dot(deep.sun, up)) * whole, deep.steps, deep.shaded, layer_texels(i),
            vec2<f32>(grain, abs(across.x * down.y - across.y * down.x)), layer.laid.xy, i32(layer.laid.z), side);
        if (layer.laid.z < 0.5) {
            // On so short a way loose pictures lie as they did.
            spots.first = spots.first + walk.xy;
            spots.second = spots.second + walk.xy;
            spots.third = spots.third + walk.xy;
        } else {
            spots = graph_spots(uv + walk.xy, grain, layer.laid.xy, i32(layer.laid.z), side);
        }
        shade = (1.0 - walk.w) * deep.share;
    }
    let wide = across * g.past.y;
    let long = down * g.past.y;
    var color = layer_color(i, spots.first, wide, long) * spots.shares.x;
    var bump = layer_bump(i, spots.first, wide, long) * spots.shares.x;
    if (spots.shares.y > 0.0) {
        color = color + layer_color(i, spots.second, wide, long) * spots.shares.y;
        bump = bump + layer_bump(i, spots.second, wide, long) * spots.shares.y;
    }
    if (spots.shares.z > 0.0) {
        color = color + layer_color(i, spots.third, wide, long) * spots.shares.z;
        bump = bump + layer_bump(i, spots.third, wide, long) * spots.shares.z;
    }
    let known = layer.more.z > 0.5;
    let part = share * select(1.0, stands_out(color.a), known);
    // Stones differ in brightness. Patches of a loose picture would show if they did.
    let piece = select(0.5, spots.piece, layer.laid.z > 0.5);
    let n = bump.rg * 2.0 - 1.0039216;
    (*sum).total = (*sum).total + part;
    (*sum).shade = (*sum).shade + shade * part;
    (*sum).open = (*sum).open + select(1.0, bump.b, known) * part;
    let dirt = select(0.0, dirt_on(layer, color.a, broad), known);
    (*sum).roughness = (*sum).roughness + mix(select(layer.traits.x, bump.a, known), 0.95, dirt) * part;
    let clean = layer.tint.rgb * color.rgb * (mix(0.86, 1.14, broad) * mix(0.8, 1.2, piece));
    (*sum).color = (*sum).color + mix(clean, layer.dirt.rgb * mix(0.6, 1.3, color.a), dirt) * part;
    (*sum).bend = (*sum).bend + (right * n.x + up * n.y)
        * (part * layer.traits.y * layer.traits.w / sqrt(max(1.0 - dot(n, n), 0.06)));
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
    let found = found_at(pos.xz, max(length(dx.xz), length(dy.xz)));
    let slope = found.slope;
    let first = found.first;
    let second = found.second;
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
    if (found.missing) {
        discard;
    }
    var sum: Cover;
    sum.color = vec3<f32>(0.0);
    sum.roughness = 0.0;
    sum.bend = vec3<f32>(0.0);
    sum.soft = 0.0;
    sum.open = 0.0;
    sum.shade = 0.0;
    sum.total = 0.0;
    let x_axis = vec3<f32>(1.0, 0.0, 0.0);
    let y_axis = vec3<f32>(0.0, 1.0, 0.0);
    let z_axis = vec3<f32>(0.0, 0.0, 1.0);
    for (var i = 0; i < i32(land.center.w); i = i + 1) {
        let layer = land.layers[i];
        // A trace of a layer of stones or leaves is not worth its pictures.
        let share = shares[i] - select(0.0, 0.03, layer.more.y > 0.5);
        if (share < 0.002) {
            continue;
        }
        if (layer.traits.z + layer.traits.w < 0.5) {
            sum.total = sum.total + share;
            sum.open = sum.open + share;
            sum.roughness = sum.roughness + layer.traits.x * share;
            sum.color = sum.color + layer.tint.rgb * share;
            continue;
        }
        if (layer.more.y > 0.5) {
            if (sides.y > 0.0) {
                let up = graph_ahead(upright, i32(layer.laid.z));
                lay_layer(&sum, i, pos, dx, dy, vec3<f32>(-up.z, 0.0, up.x), up, 1.0,
                    share * sides.y, broad, upright);
            }
            if (sides.x > 0.0) {
                lay_layer(&sum, i, pos, dx, dy, z_axis, y_axis, 0.0, share * sides.x, broad, upright);
            }
            if (sides.z > 0.0) {
                lay_layer(&sum, i, pos, dx, dy, x_axis, y_axis, 2.0, share * sides.z, broad, upright);
            }
            continue;
        }
        let small = max(log2(max(grain * layer.tint.w, 1e-6) * SMALLEST) / ENLARGED, 0.0);
        let level = min(floor(small), 4.0);
        let next = smoothstep(0.5, 1.0, small - level) * step(level, 3.5);
        // Broad differences in brightness break up what is left of the pattern.
        let shade = mix(0.86, 1.14, broad);
        for (var k = 0; k < 2; k = k + 1) {
            let part = select(1.0 - next, next, k == 1);
            if (part <= 0.0) {
                continue;
            }
            let l = level + f32(k);
            let w = sides * (part * share);
            if (w.y > 0.0) {
                add_layer(&sum, i, pos.xz, dx.xz, dy.xz, x_axis, -z_axis, l, w.y, shade);
            }
            if (w.x > 0.0) {
                add_layer(&sum, i, vec2<f32>(pos.z, -pos.y), vec2<f32>(dx.z, -dx.y),
                    vec2<f32>(dy.z, -dy.y), z_axis, y_axis, l, w.x, shade);
            }
            if (w.z > 0.0) {
                add_layer(&sum, i, vec2<f32>(pos.x, -pos.y), vec2<f32>(dx.x, -dx.y),
                    vec2<f32>(dy.x, -dy.y), x_axis, y_axis, l, w.z, shade);
            }
        }
    }
    let whole = 1.0 / max(sum.total, 0.002);

    var b: Bare;
    b.base = sum.color * whole;
    b.metalness = 0.0;
    b.roughness = sum.roughness * whole;
    b.soft = min(sum.soft * whole, 0.4);
    let left = grass_over(pos);
    b.open = sum.open * whole;
    b.even = left.y;
    b.sun = left.x * (1.0 - sum.shade * whole);
    b.thin = 0.0;
    let side = select(-1.0, 1.0, front);
    b.face = upright * side;
    b.normal = normalize(upright + sum.bend * whole) * side;
    var m = Marked(b.base, 0.0, b.roughness, b.normal, vec3<f32>(0.0));
    mark(&m, pos, dx, dy, b.face, u32(g.decals.w));
    b.base = m.base;
    b.metalness = m.metalness;
    b.roughness = m.roughness;
    b.normal = m.normal;
    b.glow = m.glow;
    let color = shaded(b, pos, in.clip);
    return vec4<f32>(stored(hazed(color, once_more(pos)), in.clip.xy), 1.0);
}
