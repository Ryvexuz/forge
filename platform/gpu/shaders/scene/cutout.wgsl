// Depth of model parts, where they are solid or where their texture has holes.
struct Caster {
    light: mat4x4<f32>,
    air: vec4<f32>,         // seconds and wind, as `swayed` wants them
    eye: vec4<f32>,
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
    @location(3) @interpolate(flat) lot: f32,   // a number of its own for each triangle, from 0 to 1
};

fn place(pos: vec3<f32>, x: vec4<f32>, y: vec4<f32>, z: vec4<f32>, plant: vec4<f32>,
    air: vec3<f32>) -> vec3<f32> {
    let p = vec4<f32>(pos, 1.0);
    let world = vec3<f32>(dot(x, p), dot(y, p), dot(z, p));
    return swayed(world, vec3<f32>(x.w, y.w, z.w), plant, air);
}

fn lot_of(pos: vec3<f32>) -> f32 {
    return fract(dot(pos, vec3<f32>(12.9898, 78.233, 37.719)) * 43.7585);
}

fn weather() -> vec3<f32> {
    return vec3<f32>(g.eye.w, g.air.yz);
}

fn cast_to(world: vec3<f32>) -> vec4<f32> {
    return on_map(caster.light, world);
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
    return CutOut(clip, map_at(finish.maps[0], in.uv), in.color.a, vec4<f32>(world, in.plant.w), lot_of(in.pos));
}

@vertex
fn vs_cut_shadow(in: CutIn) -> CutOut {
    let world = place(in.pos, in.row_x, in.row_y, in.row_z, in.plant, caster.air.xyz);
    return CutOut(cast_to(world), map_at(finish.maps[0], in.uv), in.color.a, vec4<f32>(world, in.plant.w), lot_of(in.pos));
}

// Leaves are painted on flat cards. Seen from the side a card is a streak, so it fades before that. The others
// around it fill the place.
fn card_shows(card: vec4<f32>) -> f32 {
    let face = cross(dpdx(card.xyz), dpdy(card.xyz));
    let along = abs(dot(face, toward_eye(card.xyz))) / max(length(face), 1e-12);
    return select(1.0, smoothstep(0.15, 0.28, along), finish.leaf.w > 0.0 && card.w > 0.0);
}

// A picture of leaves that shows smaller than it is has no edges any more between needles or far leaves. Each texel
// says how much of its place they cover, and a sharp edge there would make them grow together or vanish. Gives how much
// that is so. Other materials may have soft pictures and mean their edge as they say.
fn crowded(uv: vec2<f32>, bias: f32) -> f32 {
    let at = uv * vec2<f32>(textureDimensions(base));
    let wide = max(dot(dpdx(at), dpdx(at)), dot(dpdy(at), dpdy(at)));
    return select(0.0, smoothstep(-1.0, 0.5, 0.5 * log2(max(wide, 1e-9)) + bias), finish.leaf.w > 0.0);
}

// Differs from pixel to pixel and from card to card, as those behind each other must not all leave the same gaps.
fn luck(clip: vec2<f32>, lot: f32) -> f32 {
    return fract(52.9829189 * fract(dot(floor(clip), vec2<f32>(0.06711056, 0.00583715))) + lot);
}

// Covers as many of the samples as the edge of the hole leaves of the pixel. The scene pass
// then draws only where the depth is equal.
@fragment
fn fs_cut_depth(in: CutOut) -> @builtin(sample_mask) u32 {
    let alpha = textureSampleBias(base, base_way, in.uv, g.shift.w).a * finish.base.a * in.alpha;
    let whole = (alpha - finish.emissive.w) / max(fwidth(alpha), 1e-4) + 0.5;
    let crowd = crowded(in.uv, g.shift.w);
    let share = mix(clamp(whole, 0.0, 1.0), clamp(alpha, 0.0, 1.0), crowd) * card_shows(in.card);
    // Each picture that adds up takes the next one along the golden section, as `g.shift.z` counts them in steps of
    // 5.588238. Any few in a row are far apart then, so that no pattern of dots stays.
    let any = mix(0.5, luck(in.clip.xy, in.lot + g.shift.z * 0.1105955), crowd);
    if (SAMPLES == 1) {
        if (share < max(any, 1e-3)) {
            discard;
        }
        return 1u;
    }
    let count = u32(share * 4.0 + any);
    // Which samples those are does not matter for an edge, but it does for cards behind each other.
    let first = select(0u, u32(fract(in.lot * 7.0 + any) * 4.0), crowd > 0.0);
    var masks = array<u32, 5>(0u, 1u << first, select(9u, 6u, first == 1u || first == 2u), 15u - (1u << ((first + 2u) & 3u)), 15u);
    let mask = masks[min(count, 4u)];
    if (mask == 0u) {
        discard;
    }
    return mask;
}

@fragment
fn fs_cut_shadow(in: CutOut) {
    let least = mix(finish.emissive.w, max(luck(in.clip.xy, in.lot), 1e-3), crowded(in.uv, 0.0));
    if (textureSample(base, base_way, in.uv).a * finish.base.a * in.alpha < least) {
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
