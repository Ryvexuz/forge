// Depth of model parts, where they are solid or where their texture has holes.
struct Caster {
    light: mat4x4<f32>,
    air: vec4<f32>,         // seconds and wind, as `swayed` wants them
};

@group(0) @binding(0) var<uniform> g: Globals;
@group(0) @binding(0) var<uniform> caster: Caster;
@group(1) @binding(0) var<uniform> finish: Finish;
@group(1) @binding(1) var base: texture_2d<f32>;
@group(1) @binding(2) var base_way: sampler;

struct CutIn {
    @location(0) pos: vec3<f32>,
    @location(2) uv: vec4<f32>,
    @location(3) color: vec4<f32>,
    @location(4) row_x: vec4<f32>,
    @location(5) row_y: vec4<f32>,
    @location(6) row_z: vec4<f32>,
    @location(8) plant: vec4<f32>,
};

struct CutOut {
    @invariant @builtin(position) clip: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) alpha: f32,
    @location(2) card: vec4<f32>,   // where in the world; w: whether this is a plant that sways
};

fn place(pos: vec3<f32>, x: vec4<f32>, y: vec4<f32>, z: vec4<f32>, plant: vec4<f32>,
    air: vec3<f32>) -> vec3<f32> {
    let p = vec4<f32>(pos, 1.0);
    let world = vec3<f32>(dot(x, p), dot(y, p), dot(z, p));
    return swayed(world, vec3<f32>(x.w, y.w, z.w), plant, air);
}

fn weather() -> vec3<f32> {
    return vec3<f32>(g.eye.w, g.air.yz);
}

fn cast_to(world: vec3<f32>) -> vec4<f32> {
    let at = caster.light * vec4<f32>(world, 1.0);
    // As in shadow.wgsl.
    return vec4<f32>(at.x * 2.0 - at.w, at.w - at.y * 2.0, max(at.z, 0.0), at.w);
}

@vertex
fn vs_depth(
    @location(0) pos: vec3<f32>,
    @location(4) row_x: vec4<f32>,
    @location(5) row_y: vec4<f32>,
    @location(6) row_z: vec4<f32>,
    @location(8) plant: vec4<f32>,
) -> @invariant @builtin(position) vec4<f32> {
    return g.view_proj * vec4<f32>(place(pos, row_x, row_y, row_z, plant, weather()), 1.0);
}

@vertex
fn vs_shadow(
    @location(0) pos: vec3<f32>,
    @location(4) row_x: vec4<f32>,
    @location(5) row_y: vec4<f32>,
    @location(6) row_z: vec4<f32>,
    @location(8) plant: vec4<f32>,
) -> @builtin(position) vec4<f32> {
    return cast_to(place(pos, row_x, row_y, row_z, plant, caster.air.xyz));
}

@vertex
fn vs_cut_depth(in: CutIn) -> CutOut {
    let world = place(in.pos, in.row_x, in.row_y, in.row_z, in.plant, weather());
    let clip = g.view_proj * vec4<f32>(world, 1.0);
    return CutOut(clip, map_at(finish.maps[0], in.uv), in.color.a, vec4<f32>(world, in.plant.w));
}

@vertex
fn vs_cut_shadow(in: CutIn) -> CutOut {
    let world = place(in.pos, in.row_x, in.row_y, in.row_z, in.plant, caster.air.xyz);
    return CutOut(cast_to(world), map_at(finish.maps[0], in.uv), in.color.a, vec4<f32>(world, in.plant.w));
}

// Leaves are painted on flat cards. Seen from the side a card is a streak, so it fades before that. The others
// around it fill the place.
fn card_shows(card: vec4<f32>) -> f32 {
    let face = cross(dpdx(card.xyz), dpdy(card.xyz));
    let along = abs(dot(face, toward_eye(card.xyz))) / max(length(face), 1e-12);
    return select(1.0, smoothstep(0.15, 0.28, along), finish.leaf.w > 0.0 && card.w > 0.0);
}

// Covers as many of the samples as the edge of the hole leaves of the pixel. The scene pass
// then draws only where the depth is equal.
@fragment
fn fs_cut_depth(in: CutOut) -> @builtin(sample_mask) u32 {
    let alpha = textureSampleBias(base, base_way, in.uv, g.shift.w).a * finish.base.a * in.alpha;
    let whole = (alpha - finish.emissive.w) / max(fwidth(alpha), 1e-4) + 0.5;
    let share = clamp(whole, 0.0, 1.0) * card_shows(in.card);
    if (SAMPLES == 1) {
        if (share < 0.5) {
            discard;
        }
        return 1u;
    }
    var masks = array<u32, 5>(0u, 1u, 9u, 11u, 15u);
    let mask = masks[u32(clamp(share, 0.0, 1.0) * 4.0 + 0.5)];
    if (mask == 0u) {
        discard;
    }
    return mask;
}

@fragment
fn fs_cut_shadow(in: CutOut) {
    if (textureSample(base, base_way, in.uv).a * finish.base.a * in.alpha < finish.emissive.w) {
        discard;
    }
}

// The shape of a model for its outline: first all of it, then what is seen.
@fragment
fn fs_mark_all() -> @location(0) vec4<f32> {
    return vec4<f32>(1.0, 0.0, 0.0, 0.0);
}

@fragment
fn fs_mark_seen(@builtin(position) clip: vec4<f32>) -> @location(0) vec4<f32> {
    return vec4<f32>(0.0, seen_here(clip), 0.0, 0.0);
}

@fragment
fn fs_mark_holed_all(in: CutOut) -> @location(0) vec4<f32> {
    if (textureSample(base, base_way, in.uv).a * finish.base.a * in.alpha < finish.emissive.w) {
        discard;
    }
    return vec4<f32>(1.0, 0.0, 0.0, 0.0);
}

@fragment
fn fs_mark_holed_seen(in: CutOut) -> @location(0) vec4<f32> {
    if (textureSample(base, base_way, in.uv).a * finish.base.a * in.alpha < finish.emissive.w) {
        discard;
    }
    return vec4<f32>(0.0, seen_here(in.clip), 0.0, 0.0);
}
