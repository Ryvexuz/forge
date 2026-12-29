// Light that reaches a surface, and what a surface does with it. Shared by everything in the scene
// pass.
@group(0) @binding(0) var<uniform> g: Globals;
@group(0) @binding(1) var clamped: sampler;
@group(0) @binding(2) var tiled: sampler;
@group(0) @binding(3) var shadow_cmp: sampler_comparison;
@group(0) @binding(4) var shadows: texture_depth_2d_array;
@group(0) @binding(5) var noise: texture_2d<f32>;
@group(0) @binding(6) var split_sum: texture_2d<f32>;
@group(0) @binding(7) var occlusion: texture_2d<f32>;
@group(0) @binding(8) var mirror_cube: texture_cube<f32>;   // rougher in each level
@group(0) @binding(9) var matte_cube: texture_cube<f32>;
@group(0) @binding(10) var behind: texture_2d<f32>;         // the scene without what lets light through
@group(0) @binding(11) var panorama: texture_2d<f32>;

@group(0) @binding(21) var near_light: texture_2d<f32>;     // these three from nearby.wgsl
@group(0) @binding(22) var near_lean: texture_2d<f32>;
@group(0) @binding(32) var near_part: texture_2d<f32>;
@group(0) @binding(33) var near_open: texture_2d<f32>;      // and these two
@group(0) @binding(34) var near_lamps: texture_2d<f32>;
@group(0) @binding(25) var mist_sum: texture_3d<f32>;       // from mist.wgsl
@group(0) @binding(27) var cloud_maps: texture_2d_array<f32>;   // both from clouds.wgsl
@group(0) @binding(28) var cloud_shade: texture_2d_array<f32>;
@group(0) @binding(37) var cloud_look: texture_2d<f32>;
@group(0) @binding(29) var grass_cover: texture_2d<f32>;       // from cover.rs
@group(0) @binding(12) var<storage, read> lights: array<Light>;
@group(0) @binding(13) var<storage, read> cells: array<u32>;
@group(0) @binding(14) var<storage, read> tiles: array<LampTile>;

@group(1) @binding(3) var volume: texture_3d<f32>;

const PI: f32 = 3.14159265;

// What a picture does without. A pipeline that knows takes about a sixth less time than one that
// finds out in each pixel, and draws the same.
override without: u32 = 0u;
const SPECIAL_LAMPS: u32 = 1u;  // panels, and lamps with shadow maps
const SOFT_EDGES: u32 = 2u;     // shadows whose edge widens with distance
const DECALS: u32 = 4u;
const BOUNCE: u32 = 8u;
const LAMPS: u32 = 64u;         // any that shine on surfaces by themselves
const MIRRORS: u32 = 32u;       // what stands around in smooth surfaces
const UNSEEN: u32 = 16u;        // surfaces that are not in the depth pass, or not alone at their pixel

const GLOWS: u32 = 128u;        // small things that glow and light each pixel for itself
const GLANCES: u32 = 256u;      // rays of their own for what smooth surfaces mirror

// Whether pictures add up and each looks for shadows in other places, so that together they see what one misses. With
// numbers of looks that are only known in each pixel, loops would take longer than the looks they save.
override adds_up: bool = false;

fn lacks(what: u32) -> bool {
    return (without & what) != 0u;
}

// This is in lamps.rs as well.
// One shadow map of a lamp.
struct LampTile {
    matrix: mat4x4<f32>,    // from the world
    place: vec4<f32>,       // corner and side in the texture, layer
};

// ---- Air ----------------------------------------------------------------------------------------

// A world direction in the space of the panorama.
fn turned(dir: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(g.surround.x * dir.x - g.surround.y * dir.z, dir.y,
        g.surround.y * dir.x + g.surround.x * dir.z);
}

// The surroundings as a mirror of the given roughness shows them, and in alpha how much of that
// is the ground below the horizon, whose light is not in it.
fn mirrored(dir: vec3<f32>, roughness: f32) -> vec4<f32> {
    let level = clamp(roughness, 0.0, 1.0) * f32(textureNumLevels(mirror_cube) - 1u);
    let light = textureSampleLevel(mirror_cube, clamped, turned(dir), level);
    return vec4<f32>(light.rgb * g.surround.z, light.a);
}

// Colour of the air between the eye and a place, and how much of it there is.
fn haze_at(pos: vec3<f32>) -> vec4<f32> {
    // A parallel view has no distance.
    if (is_parallel() || is_flat()) {
        return vec4<f32>(0.0);
    }
    let ray = pos - g.eye.xyz;
    let dist = length(ray);
    let x = max(dist - g.fog.x, 0.0) * g.fog.y;
    let thick = 1.0 - exp(-1.15 * x - 0.55 * x * x);
    let amount = g.fog.z * thick / (1.0 + g.fog.w * max(pos.y - g.air.x, 0.0));
    if (amount < 0.002) {
        return vec4<f32>(0.0);
    }
    let dir = ray / max(dist, 0.001);
    if (g.surround.w > 0.5) {
        return vec4<f32>(mirrored(dir, 0.6).rgb, amount);
    }
    return vec4<f32>(to_linear(air(dir).rgb), amount);
}

// Light that hangs in the air is known this many metres far, in slices that get thicker with distance.
const MIST_FAR: f32 = 128.0;

fn mist_metres(part: f32) -> f32 {
    return 2.0 * (exp(log(1.0 + 0.5 * MIST_FAR) * part) - 1.0);
}

fn mist_part(metres: f32) -> f32 {
    return log(1.0 + 0.5 * max(metres, 0.0)) / log(1.0 + 0.5 * MIST_FAR);
}

// Light that the air between the eye and a place sends to the eye, and the share it lets through.
fn mist_at(pos: vec3<f32>) -> vec4<f32> {
    if (g.mist.x <= 0.0) {
        return vec4<f32>(0.0, 0.0, 0.0, 1.0);
    }
    let ray = pos - g.eye.xyz;
    let z = dot(ray, g.forward.xyz);
    let across = vec2<f32>(dot(ray, g.right.xyz) / dot(g.right.xyz, g.right.xyz),
        -dot(ray, g.up.xyz) / dot(g.up.xyz, g.up.xyz)) / max(z, 1e-3);
    // Each texel knows what adds up to the far side of its cell.
    let deep = mist_part(z) - 0.5 / f32(textureDimensions(mist_sum).z);
    return textureSampleLevel(mist_sum, clamped, vec3<f32>(across * 0.5 + 0.5, deep), 0.0);
}

// What clear air does on the way: it takes light of each colour by its own share, and gives as much of the light
// of the sky at the horizon as a way without end would.
fn aired(color: vec3<f32>, pos: vec3<f32>) -> vec3<f32> {
    if (!is_computed() || is_parallel() || is_flat()) {
        return color;
    }
    let ray = pos - g.eye.xyz;
    let clear = exp(-g.haze.rgb * length(ray));
    return color * clear + computed_at(0.0, ray.xz + vec2<f32>(1e-5, 0.0)) * (1.0 - clear);
}

// Fades a lit colour into the sky behind it, so far ground meets the horizon without an edge.
fn hazed(color: vec3<f32>, pos: vec3<f32>) -> vec3<f32> {
    let haze = haze_at(pos);
    let mist = mist_at(pos);
    return mix(aired(color, pos), haze.rgb, haze.a) * mist.a + mist.rgb;
}

// ---- Shadows ------------------------------------------------------------------------------------

// A tent over five by five texels in nine bilinear fetches. It moves smoothly under the receiver,
// so edges stay soft without noise.
fn shadow_tent(at: vec2<f32>, depth: f32, layer: i32) -> f32 {
    let size = 1.0 / g.texels.w;
    let uv = at * size;
    let base = floor(uv + 0.5);
    let f = uv + 0.5 - base;
    let origin = (base - 0.5) * g.texels.w;
    let w0 = 4.0 - 3.0 * f;
    let w2 = 1.0 + 3.0 * f;
    let o0 = ((3.0 - 2.0 * f) / w0 - 2.0) * g.texels.w;
    let o1 = ((3.0 + f) / 7.0) * g.texels.w;
    let o2 = (f / w2 + 2.0) * g.texels.w;
    var wx = array<f32, 3>(w0.x, 7.0, w2.x);
    var wy = array<f32, 3>(w0.y, 7.0, w2.y);
    var ox = array<f32, 3>(o0.x, o1.x, o2.x);
    var oy = array<f32, 3>(o0.y, o1.y, o2.y);
    var lit = 0.0;
    for (var j = 0; j < 3; j = j + 1) {
        for (var i = 0; i < 3; i = i + 1) {
            let tap = origin + vec2<f32>(ox[i], oy[j]);
            lit = lit + wx[i] * wy[j]
                * textureSampleCompareLevel(shadows, shadow_cmp, tap, layer, depth);
        }
    }
    return lit / 144.0;
}

// Part of a shadow map, and how depth changes across it on the plane of the surface that reads it.
struct Field {
    at: vec3<f32>,
    layer: i32,
    low: vec2<f32>,
    high: vec2<f32>,
    slope: vec2<f32>,
};

// Twelve points spread evenly over a disc: a golden angle apart, at the root of their share.
const DISC = array<vec2<f32>, 12>(
    vec2<f32>(0.204124, 0.000000), vec2<f32>(-0.260699, 0.238822), vec2<f32>(0.039904, -0.454688),
    vec2<f32>(0.328595, 0.428593), vec2<f32>(-0.603011, -0.106664), vec2<f32>(0.571225, -0.363367),
    vec2<f32>(-0.191063, 0.710747), vec2<f32>(-0.364379, -0.701589), vec2<f32>(0.790557, 0.288710),
    vec2<f32>(-0.822442, 0.339493), vec2<f32>(0.396471, -0.847237), vec2<f32>(0.292983, 0.934074),
);

// Mean depth of what lies before a surface within `reach` texels, and its share of the samples.
fn casters_near(f: Field, reach: f32, turn: f32) -> vec2<f32> {
    let side = 1.0 / g.texels.w;
    let wide = reach * g.texels.w;
    let c = cos(turn * 2.0 * PI) * wide;
    let s = sin(turn * 2.0 * PI) * wide;
    var disc = DISC;
    var sum = vec2<f32>(0.0);
    let step = select(1, 2, adds_up);
    for (var i = 0; i < 12; i = i + step) {
        let p = disc[i];
        let off = vec2<f32>(p.x * c - p.y * s, p.x * s + p.y * c);
        let tap = clamp(f.at.xy + off, f.low, f.high);
        let depth = textureLoad(shadows, vec2<i32>(tap * side), f.layer, 0);
        if (depth < f.at.z + dot(f.slope, tap - f.at.xy)) {
            sum = sum + vec2<f32>(depth, 1.0);
        }
    }
    return vec2<f32>(sum.x / max(sum.y, 1.0), sum.y * f32(step) / 12.0);
}

// Whether the samples lie so close together that a place they call open or shut as one is so. A spot
// of light between leaves can be smaller than the gaps between them, so what `shadow_tent` reads has to agree.
fn agreed(f: Field, share: f32, reach: f32) -> bool {
    if (reach >= 6.0 || (share > 0.0 && share < 1.0)) {
        return false;
    }
    let side = 1.25 * g.texels.w;
    var lit = 0.0;
    for (var i = 0; i < 4; i = i + 1) {
        let off = vec2<f32>(f32(i & 1), f32(i >> 1u)) * 2.0 - 1.0;
        lit = lit + textureSampleCompareLevel(shadows, shadow_cmp, f.at.xy + off * side, f.layer, f.at.z);
    }
    return lit == 4.0 - 4.0 * share;
}

// A tent `width` texels wide in five by five bilinear fetches, or in three by three that move with each picture.
fn shadow_wide(f: Field, width: f32, turn: f32) -> f32 {
    if (adds_up) {
        let cell = 0.4 * width * g.texels.w;
        let moved = vec2<f32>(turn, fract(turn * 97.0)) - 0.5;
        var sum = vec2<f32>(0.0);
        for (var i = 0; i < 9; i = i + 1) {
            let p = vec2<f32>(f32(i % 3 - 1), f32(i / 3 - 1)) + moved;
            let tap = clamp(f.at.xy + p * cell, f.low, f.high);
            let open = textureSampleCompareLevel(shadows, shadow_cmp, tap, f.layer,
                f.at.z + dot(f.slope, tap - f.at.xy));
            sum = sum + (1.5 - abs(p.x)) * (1.5 - abs(p.y)) * vec2<f32>(open, 1.0);
        }
        return sum.x / sum.y;
    }
    let step = width * g.texels.w / 5.0;
    var lit = 0.0;
    for (var j = -2; j <= 2; j = j + 1) {
        for (var i = -2; i <= 2; i = i + 1) {
            let tap = clamp(f.at.xy + vec2<f32>(f32(i), f32(j)) * step, f.low, f.high);
            lit = lit + f32((3 - abs(i)) * (3 - abs(j))) * textureSampleCompareLevel(shadows,
                shadow_cmp, tap, f.layer, f.at.z + dot(f.slope, tap - f.at.xy));
        }
    }
    return lit / 81.0;
}

// How much depth grows along each side of a map, for a surface with a normal in the terms of that
// map: along its sides, and towards the light. No steeper than about 80 degrees.
fn slope_of(normal: vec3<f32>, metres: vec2<f32>, depth_per_metre: f32) -> vec2<f32> {
    return clamp(normal.xy / max(normal.z, 0.01), vec2<f32>(-6.0), vec2<f32>(6.0)) * metres
        * depth_per_metre;
}

// A different angle for each pixel, as a share of a full turn.
fn turn_at(clip: vec2<f32>) -> f32 {
    return fract(52.9829189 * fract(dot(floor(clip) + g.shift.z, vec2<f32>(0.06711056, 0.00583715))));
}

// A place in map `i`, from 0 to 1 across it.
fn in_cascade(pos: vec3<f32>, i: i32) -> vec3<f32> {
    return (g.shadow[i] * vec4<f32>(pos, 1.0)).xyz;
}

// Reads cascade `i` around a point of a surface.
fn cascade_field(pos: vec3<f32>, normal: vec3<f32>, lift: f32, i: i32) -> Field {
    let m = g.shadow[i];
    let right = vec3<f32>(m[0].x, m[1].x, m[2].x);
    let down = vec3<f32>(m[0].y, m[1].y, m[2].y);
    let metres = 1.0 / vec2<f32>(length(right), length(down));
    let seen = vec3<f32>(dot(normal, right) * metres.x, dot(normal, down) * metres.y,
        dot(normal, g.sun_dir.xyz));
    let edge = 2.0 * g.texels.w;
    var f: Field;
    let at = in_cascade(pos + normal * (g.texels[i] * lift), i);
    f.at = vec3<f32>(at.xy * g.air.w, at.z);
    f.layer = i;
    f.low = vec2<f32>(edge);
    f.high = vec2<f32>(g.air.w - edge);
    f.slope = slope_of(seen, metres / g.air.w, length(vec3<f32>(m[0].z, m[1].z, m[2].z)));
    return f;
}

// Metres along the light within which something that lies in front of a surface could be that surface: its depth in map
// `i` is only known for each texel, and the flat sides of something round may face the light less than it looks, by three
// degrees with 64 of them around.
fn unsure(normal: vec3<f32>, lift: f32, i: i32) -> f32 {
    return g.texels[i] * lift / clamp(dot(normal, g.sun_dir.xyz) - 0.05, 0.05, 1.0);
}

fn depth_per_metre(i: i32) -> f32 {
    let m = g.shadow[i];
    return length(vec3<f32>(m[0].z, m[1].z, m[2].z));
}

// The same around the surface itself and not in front of it, where the edge of a shadow is somewhere else: under a low
// sun by five times as much as that is. What is closer to it than is sure casts no shadow here, see `touched`.
fn cascade_field_on(pos: vec3<f32>, normal: vec3<f32>, lift: f32, i: i32) -> Field {
    var f = cascade_field(pos, normal, 0.0, i);
    f.at.z = f.at.z - unsure(normal, lift, i) * depth_per_metre(i);
    return f;
}

// Metres to what casts a shadow within which it may touch the surface.
const TOUCHING: f32 = 0.3;

// What is left of the sun by things within `near` metres of a surface. They are looked for from a place in front of it,
// from where it cannot be taken for one of them. Their shadows have hardly had room to get soft or to move.
fn touched(pos: vec3<f32>, normal: vec3<f32>, lift: f32, i: i32, near: f32) -> f32 {
    let at = in_cascade(pos + normal * (g.texels[i] * lift), i);
    let place = at.xy * g.air.w;
    let lit = shadow_tent(place, at.z, i);
    if (lit >= 1.0) {
        return 1.0;
    }
    return 1.0 + lit - shadow_tent(place, at.z - near * depth_per_metre(i), i);
}

// Shadows whose edge widens with the distance from what casts them.
fn sun_soft(pos: vec3<f32>, normal: vec3<f32>, lift: f32, i: i32, turn: f32) -> f32 {
    // Wide edges come from the next map, whose texels are larger. The last one lacks what moves.
    let next = in_cascade(pos + normal * (g.texels[1] * lift), 1);
    let wider = i == 0 && all(next.xy > vec2<f32>(0.03)) && all(next.xy < vec2<f32>(0.97));
    // Wide enough for what is twelve metres away.
    let search = g.tint.z * 12.0;
    var f = cascade_field_on(pos, normal, lift, select(i, 1, wider && search > 24.0 * g.texels[i]));
    let reach = clamp(search / g.texels[f.layer], 3.0, 24.0);
    let found = casters_near(f, reach, turn);
    var lit = 1.0 - found.y;
    if (!agreed(f, found.y, reach)) {
        let width = 2.0 * g.tint.z * (f.at.z - found.x) / depth_per_metre(f.layer);
        let narrow = found.y <= 0.0 || width < 5.0 * g.texels[i];
        let layer = select(i, 1, !narrow && wider && width > 12.0 * g.texels[i]);
        if (layer != f.layer) {
            f = cascade_field_on(pos, normal, lift, layer);
        }
        if (narrow) {
            lit = shadow_tent(f.at.xy, f.at.z, i);
        } else {
            lit = shadow_wide(f, clamp(width / g.texels[layer], 4.0, 40.0), turn);
        }
    }
    if (lit <= 0.0) {
        return 0.0;
    }
    return min(lit, touched(pos, normal, lift, i, max(unsure(normal, lift, f.layer), TOUCHING)));
}

// Share of the sun that reaches a point. The finest cascade that holds the point decides, and
// neighbouring cascades blend over a narrow border. `turn` comes from `turn_at`, or is negative
// for edges of the same width everywhere.
fn sunlight(pos: vec3<f32>, normal: vec3<f32>, turn: f32) -> f32 {
    let cosine = clamp(dot(normal, g.sun_dir.xyz), 0.0, 1.0);
    let lift = 1.2 + 2.6 * sqrt(1.0 - cosine * cosine);
    var lit = 0.0;
    var open = 1.0;
    for (var i = 0; i < 3; i = i + 1) {
        let at = in_cascade(pos + normal * (g.texels[i] * lift), i);
        let border = min(min(at.x, 1.0 - at.x), min(at.y, 1.0 - at.y));
        if (border > 0.005 && at.z < 1.0) {
            let weight = open * smoothstep(0.005, 0.045, border);
            if (!lacks(SOFT_EDGES) && g.tint.z > 0.0 && turn >= 0.0) {
                lit = lit + weight * sun_soft(pos, normal, lift, i, turn);
            } else {
                lit = lit + weight * shadow_tent(at.xy * g.air.w, at.z, i);
            }
            open = open - weight;
            if (open < 0.01) {
                break;
            }
        }
    }
    return (lit + open) * under_clouds(pos);
}

// Which of six tiles something lies in, seen from the lamp: +X, -X, +Y, -Y, +Z, -Z.
fn way_out(ray: vec3<f32>) -> i32 {
    let a = abs(ray);
    if (a.x >= a.y && a.x >= a.z) {
        return select(0, 1, ray.x < 0.0);
    }
    if (a.y >= a.z) {
        return select(2, 3, ray.y < 0.0);
    }
    return select(4, 5, ray.z < 0.0);
}

// Share of a local light that reaches a point. `small` is what a lamp without shadow maps has left.
fn lamplight(light: Light, pos: vec3<f32>, normal: vec3<f32>, turn: f32, small: f32) -> f32 {
    if (lacks(SPECIAL_LAMPS) || light.size.y < 0.0) {
        return small;
    }
    let ray = pos - light.position.xyz;
    let tile = i32(light.size.y) + select(0, way_out(ray), light.size.z > 0.5);
    let m = tiles[tile].matrix;
    let place = tiles[tile].place;
    let away = length(ray);
    let texel = away * light.size.w;
    let cosine = clamp(-dot(normal, ray) / max(away, 1e-4), 0.0, 1.0);
    let at = m * vec4<f32>(pos + normal * (texel * (1.5 + 3.0 * sqrt(1.0 - cosine * cosine))), 1.0);
    if (at.w <= 0.0 || at.z >= at.w) {
        return 1.0;
    }
    let depth = at.w;
    let edge = 3.0 * g.texels.w;
    var f: Field;
    f.low = place.xy + edge;
    f.high = place.xy + place.z - edge;
    f.at = vec3<f32>(clamp(place.xy + at.xy / at.w * place.z, f.low, f.high), at.z / at.w);
    f.layer = 3 + i32(place.w);
    if (lacks(SOFT_EDGES) || turn < 0.0 || g.tint.z <= 0.0) {
        return shadow_tent(f.at.xy, f.at.z, f.layer);
    }
    // Depth is a - b / distance.
    let far = light.position.w;
    let near = abs(light.along.w);
    let b = far * near / (far - near);
    let a = far / (far - near);
    let right = normalize(vec3<f32>(m[0].x, m[1].x, m[2].x)
        - vec3<f32>(m[0].w, m[1].w, m[2].w) * 0.5);
    let down = normalize(vec3<f32>(m[0].y, m[1].y, m[2].y)
        - vec3<f32>(m[0].w, m[1].w, m[2].w) * 0.5);
    let forward = vec3<f32>(m[0].w, m[1].w, m[2].w);
    let flat_texel = depth * light.size.w;
    f.slope = slope_of(vec3<f32>(dot(normal, right), dot(normal, down), -dot(normal, forward)),
        vec2<f32>(flat_texel / g.texels.w), b / (depth * depth));
    let reach = clamp(light.size.x / flat_texel, 3.0, 24.0);
    let found = casters_near(f, reach, turn);
    if (agreed(f, found.y, reach)) {
        return 1.0 - found.y;
    }
    let caster = b / max(a - found.x, 1e-5);
    let width = 2.0 * light.size.x * (depth - caster) / max(caster, near) / flat_texel;
    if (found.y <= 0.0 || width < 5.0) {
        return shadow_tent(f.at.xy, f.at.z, f.layer);
    }
    return shadow_wide(f, min(width, 40.0), turn);
}

// The same from a single fetch, for things too small to show a soft edge.
fn sunlight_at(pos: vec3<f32>) -> f32 {
    for (var i = 0; i < 3; i = i + 1) {
        let at = (g.shadow[i] * vec4<f32>(pos + g.sun_dir.xyz * (g.texels[i] * 1.5), 1.0)).xyz;
        if (min(min(at.x, 1.0 - at.x), min(at.y, 1.0 - at.y)) > 0.01 && at.z < 1.0) {
            return textureSampleCompareLevel(shadows, shadow_cmp, at.xy * g.air.w, i,
                at.z) * under_clouds(pos);
        }
    }
    return under_clouds(pos);
}

// The same for a local light, one texel of its map. A lamp without one shines through everything.
fn lamplight_at(light: Light, pos: vec3<f32>) -> f32 {
    if (light.size.y < 0.0) {
        return 1.0;
    }
    let ray = pos - light.position.xyz;
    let tile = i32(light.size.y) + select(0, way_out(ray), light.size.z > 0.5);
    let place = tiles[tile].place;
    let at = tiles[tile].matrix * vec4<f32>(pos - ray * (1.5 * light.size.w), 1.0);
    if (at.w <= 0.0 || at.z >= at.w) {
        return 1.0;
    }
    let edge = g.texels.w;
    let uv = clamp(place.xy + at.xy / at.w * place.z, place.xy + edge, place.xy + place.z - edge);
    return textureSampleCompareLevel(shadows, shadow_cmp, uv, 3 + i32(place.w), at.z / at.w);
}

// ---- Ambient ------------------------------------------------------------------------------------

struct Indirect {
    bounce: vec3<f32>,
    open: f32,
};

fn baked(pos: vec3<f32>, normal: vec3<f32>) -> Indirect {
    var out: Indirect;
    out.bounce = vec3<f32>(0.0);
    out.open = 1.0;
    if (g.volume_size.w > 0.5) {
        // Half a cell off the surface keeps samples inside walls out of the blend.
        let cell = (pos - g.volume_origin.xyz) * g.volume_origin.w + normal * 0.5 + 0.5;
        let grid = textureSampleLevel(volume, clamped, cell / g.volume_size.xyz, 0.0);
        out.bounce = grid.rgb;
        out.open = grid.a;
    }
    return out;
}

// Light from the whole hemisphere around a direction, as reflected by a white surface.
fn hemisphere(dir: vec3<f32>, open: f32) -> vec3<f32> {
    let light = textureSampleLevel(matte_cube, clamped, turned(dir), 0.0);
    return (light.rgb * (g.surround.z * open) + g.ground.rgb * light.a) * g.ground.w;
}

// What a white surface sends back of the light from all around `dir`, without the sun and the lamps.
// What probes know takes the place of what the sky alone would give.
fn surrounding(pos: vec3<f32>, face: vec3<f32>, dir: vec3<f32>, view: vec3<f32>, known: Indirect)
    -> vec3<f32> {
    let far = hemisphere(dir, known.open) + known.bounce;
    if (!is_bounced()) {
        return far;
    }
    let near = probed(pos, face, dir, view);
    return mix(far, mended(near, dir, hemisphere(dir, 1.0)), near.light.w);
}

// The same from what `nearby` has found.
fn surrounding_near(near: Nearby, dir: vec3<f32>, known: Indirect) -> vec3<f32> {
    let far = hemisphere(dir, known.open) + known.bounce;
    if (!is_bounced()) {
        return far;
    }
    let light = near.light.rgb * max(1.0 + dot(near.lean, dir), 0.05);
    // How the sky changes with the way that a surface faces is known, and not only where most of it comes from.
    return mix(far, light * (1.0 - near.sky) + far * near.part, near.light.w);
}

// Where most of what a rough surface reflects comes from. The rougher, the closer to the normal,
// as light at a low angle is weaker and hidden by more facets. The Fresnel effect favours that
// light, so its share in the reflection takes from the lean. Fitted to integrals over the GGX lobe
// under three photographed surroundings, where what is found there is about 30 % closer to them than
// what the mirror direction finds.
fn leaning(mirror_dir: vec3<f32>, s: Lit, roughness: f32, table: vec2<f32>) -> vec3<f32> {
    let grazing = s.f90 * table.y;
    let steady_part = dot(s.f0, vec3<f32>(1.0 / 3.0)) * table.x;
    let share = grazing / max(grazing + steady_part, 1e-6);
    let lean = pow(roughness, 1.2 + 2.0 * s.n_dot_v) * (1.0 - share);
    return normalize(mix(mirror_dir, s.normal, lean));
}

// Relief, and smooth normals at an outline, can turn a reflection to below the surface that carries
// it. Light cannot come from there, so take it from the horizon.
fn above(dir: vec3<f32>, face: vec3<f32>) -> vec3<f32> {
    return normalize(dir - face * min(dot(dir, face), 0.0));
}

// The share of the light around a normal that comes past the surface that carries it. What relief turns to the side has
// a part of that surface before it, which sends back some of the light that it gets itself.
fn beside(normal: vec3<f32>, face: vec3<f32>, albedo: vec3<f32>) -> vec3<f32> {
    return mix(albedo, vec3<f32>(1.0), 0.5 + 0.5 * clamp(dot(normal, face), 0.0, 1.0));
}

// What relief mirrors, where the direction for that is below the surface that carries it: that surface, which mirrors
// `mirrors` of the same light, `light`, and scatters `matte` of the light around it.
fn over(light: vec3<f32>, mirrors: vec3<f32>, matte: vec3<f32>, s: Lit, face: vec3<f32>, roughness: f32) -> vec3<f32> {
    let high = dot(reflect(-s.view, s.normal), face);
    // What is flat never mirrors itself, from however low it is seen.
    let wide = 0.04 + roughness * roughness;
    return mix(light * mirrors + matte, light, smoothstep(-wide, 0.0, high));
}

// The surroundings as a mirror of the given roughness would show them.
fn reflected(dir: vec3<f32>, roughness: f32, open: f32) -> vec3<f32> {
    let light = mirrored(dir, roughness);
    return (light.rgb * open + g.ground.rgb * light.a) * g.ground.w;
}

// How much of what a surface mirrors comes from what probes see in that direction, and not from the light all
// around it. Only for metal and the like, as it takes time.
fn by_sight(roughness: f32, once: f32) -> f32 {
    return (1.0 - smoothstep(0.15, 0.65, roughness)) * smoothstep(0.1, 0.2, once);
}

// How far below the edge of a surface the middle of light so wide can be until none of it is seen, as a sine.
fn low_part(wide: f32) -> f32 {
    return 0.4 * wide + 1e-3;
}

// Share of the light nearby that `nearby_shine` reflects as if it came from one place, which is so as far
// as most of it comes from one side: from something that glows, or a sunlit wall. Mirrors show those on
// smooth surfaces. Where its middle is level with the surface, which faces `normal`, half of it can be seen.
fn one_sided(near: Nearby, alpha: f32, normal: vec3<f32>) -> f32 {
    if (!is_bounced()) {
        return 0.0;
    }
    let long = length(near.lean);
    let half = low_part(near.wide);
    let above = smoothstep(-half, half, dot(near.lean, normal) / max(long, 1e-6));
    let share = smoothstep(0.35, 0.85, long) * near.light.w * (1.0 - near.sky) * above;
    if (!lacks(MIRRORS) && g.mirrors.x > 0.0) {
        return share * mix(1.0, smoothstep(0.08, 0.16, alpha), g.mirrors.x);
    }
    return share;
}

// What a surface mirrors of what is in the picture, and of what probes see.
struct Shown {
    scene: Mirrored,
    sight: Sighted,
    share: f32,         // of `sight` in the rest
};

// `once` is how much of what comes along `dir` goes to the eye. This needs the most registers of all that a
// surface does, so it comes before what only the end needs, see README.md.
fn shown_in(pos: vec3<f32>, face: vec3<f32>, dir: vec3<f32>, view: vec3<f32>, roughness: f32,
    once: vec3<f32>) -> Shown {
    let most = max(once.r, max(once.g, once.b));
    var out = Shown(mirrored_scene(pos, face, dir, roughness, most), Sighted(vec4<f32>(0.0), 0.0), 0.0);
    if (is_bounced() && out.scene.share * out.scene.firm < 1.0) {
        out.share = by_sight(roughness, most);
        let clear = by_outlook(roughness, most);
        var seen = vec4<f32>(0.0);
        if (clear > 0.0) {
            seen = outlooked(pos, face, dir, roughness);
            seen.w = seen.w * clear;
        }
        if (out.share * (1.0 - seen.w) > 0.01) {
            out.sight = sighted(pos, face, dir, view);
        }
        if (seen.w > 0.0) {
            // Probes have the rest.
            let rest = out.share * (1.0 - seen.w) * smoothstep(0.0, 0.5, out.sight.light.w);
            let soft = out.sight.light.rgb / max(out.sight.light.w, 1e-4);
            out.share = seen.w + rest;
            out.sight = Sighted(vec4<f32>((seen.rgb * seen.w + soft * rest) / out.share, 1.0),
                out.sight.far * rest / out.share);
        }
    }
    return out;
}

// How much of its light a matte surface keeps where corners and gaps leave `open` of the surroundings. What is around
// a bright one is bright as well, and sends some of it back (Jimenez et al. 2016, "Practical Realtime Strategies for
// Accurate Indirect Occlusion").
fn kept_in(open: f32, albedo: vec3<f32>) -> vec3<f32> {
    let a = 2.0404 * albedo - 0.3324;
    let b = 0.6417 - 4.7951 * albedo;
    let c = 2.7552 * albedo + 0.6903;
    return max(vec3<f32>(open), ((a * open + b) * open + c) * open);
}

// What a surface mirrors. A rough one shows the light around, and a smooth one the sky as far as it is
// open, and what stands around where that is in the picture. `shut` is what corners and gaps keep away
// from it.
fn reflected_near(shown: Shown, near: Nearby, normal: vec3<f32>, dir: vec3<f32>, roughness: f32, known: Indirect,
    shut: f32) -> vec3<f32> {
    if (shown.scene.share * shown.scene.firm >= 1.0) {
        return shown.scene.light;
    }
    let exact = reflected(dir, roughness, known.open);
    var other = exact;
    if (is_bounced()) {
        let around = surrounding_near(near, dir, known);
        let even = max(hemisphere(dir, known.open), vec3<f32>(1e-4));
        // As much of it as comes from the sky. Where it is darker than that something is in front, and where it
        // is brighter it comes from something else.
        let ratio = brightness(around) / brightness(even);
        let open = min(ratio, 1.0 / max(ratio, 1e-6));
        let detail = open * (1.0 - smoothstep(0.3, 0.9, roughness));
        other = around * mix(vec3<f32>(1.0), exact / even, detail);
        // The rest is in `nearby_shine`.
        other = other * (1.0 - one_sided(near, roughness * roughness, normal));
        other = mix(other, exact, near.sky);
        if (shown.share > 0.0) {
            // The sky has more detail than probes see.
            let sky = reflected(dir, max(roughness, 0.35), known.open);
            let clear = exact / max(sky, vec3<f32>(1e-4));
            let seen = shown.sight.light;
            let light = seen.rgb * mix(vec3<f32>(1.0), clear, min(shown.sight.far, 1.0)) / max(seen.w, 1e-4);
            // What probes see of the sky is softer than they say. Where it is nothing but the sky, that is known.
            var bare = 0.0;
            if (shown.sight.far > 0.0) {
                let whole = max(reflected(dir, max(roughness, 0.5), known.open), vec3<f32>(1e-6)) * max(seen.w, 1e-4);
                let same = min(seen.rgb / whole, whole / max(seen.rgb, vec3<f32>(1e-6)));
                bare = smoothstep(0.5, 0.8, min(same.r, min(same.g, same.b))) * min(shown.sight.far, 1.0);
            }
            other = mix(other, mix(light, exact, bare),
                shown.share * smoothstep(0.0, 0.5, seen.w));
        }
    }
    return with_scene(other * shut, shown.scene);
}

// For something small, such as a blade of grass: what is known at the pixel that shows its place, if that
// is not hidden.
fn surrounding_seen(pos: vec3<f32>, dir: vec3<f32>, known: Indirect) -> vec3<f32> {
    if (is_bounced()) {
        let clip = g.view_proj * vec4<f32>(pos, 1.0);
        let at = clip.xy / max(clip.w, 1e-6) * vec2<f32>(0.5, -0.5) + 0.5;
        if (clip.w > 0.0 && all(at >= vec2<f32>(0.0)) && all(at < vec2<f32>(1.0))) {
            let texel = vec2<i32>(at * vec2<f32>(textureDimensions(near_lean)));
            let lean = textureLoad(near_lean, texel, 0);
            if (abs(lean.w - clip.w) < 0.1 * clip.w) {
                let way = lean.xyz / max(length(lean.xyz), 1.0);
                let near = Nearby(textureLoad(near_light, texel, 0), way, 1.0, 0.0, vec3<f32>(0.0));
                return surrounding_near(near, dir, known);
            }
        }
    }
    return surrounding(pos, dir, dir, dir, known);
}

fn brightness(color: vec3<f32>) -> f32 {
    return dot(color, vec3<f32>(0.2126, 0.7152, 0.0722));
}

// What passes have found for one pixel in four: how much corners and gaps leave.
struct Gaps {
    open: f32,          // share of the surroundings
    sun: f32,           // share of the sun that small things leave
    lamps: f32,         // the same for all lamps together that have no shadow maps
    own: bool,          // whether what passes have found belongs to this place
    at: vec2<f32>,      // where that is
};

// And the light nearby.
struct Nearby {
    light: vec4<f32>,   // see nearby.wgsl
    lean: vec3<f32>,
    wide: f32,          // how much of the view what it leans to takes up, 1 for a quarter of all there is
    sky: f32,           // whether it is that of the open sky, of which more is known than where it leans to
    part: vec3<f32>,    // times how much it is of what the sky would give without anything in front of it
};

// Blends the four texels around where all of them are on the surface that is here. At edges it blends the two next to
// each other that are closest to it, so that hardly anything bleeds across them and one look at each picture is still
// enough. One over the distance changes evenly across a flat surface, so it says how far away that is at each texel.
// To compare the distances alone would not do: a bar ten centimetres in front of a wall is about as far away as that.
// Texels that say of themselves that they are of little use, see nearby.wgsl, count where there is no other.
fn gaps_near(clip: vec4<f32>, pos: vec3<f32>) -> Gaps {
    var out = Gaps(1.0, 1.0, 1.0, true, vec2<f32>(0.0));
    let view_z = dot(pos - g.eye.xyz, g.forward.xyz);
    let even = select(1.0 / view_z, view_z, is_parallel());
    let slope = vec2<f32>(dpdx(even), dpdy(even));
    let shut = g.finish.y > 0.0;
    if (!shut && !is_bounced()) {
        return out;
    }
    let size = vec2<f32>(textureDimensions(occlusion));
    let at = clip.xy * 0.5 - 0.5;
    let first = floor(at);
    let part = at - first;
    out.at = (at + 0.5) / size;
    let corner = (first + 1.0) / size;
    var found: vec4<f32>;
    if (is_bounced()) {
        found = textureGather(3, near_lean, clamped, corner);
    } else {
        found = textureGather(1, occlusion, clamped, corner);
    }
    let there = abs(found);
    // In the order of `textureGather`: below left, below right, above right and above left.
    // Each has the distance at the second of its two pixels, see distance.wgsl.
    let across = 2.0 * (vec4<f32>(0.0, 1.0, 1.0, 0.0) - part.x) + 0.5;
    let down = 2.0 * (vec4<f32>(1.0, 1.0, 0.0, 0.0) - part.y) + 0.5;
    let flat = even + slope.x * across + slope.y * down;
    let expected = select(1.0 / max(flat, vec4<f32>(1e-6)), flat, is_parallel());
    let far = looks_away(view_z);
    let off = (there - expected) / (0.005 * far + 0.01);
    // From the one to the other step by step, as what is a little off may be so by rounding alone.
    let worst = max(max(abs(off.x), abs(off.y)), max(abs(off.z), abs(off.w)));
    let torn = select(clamp(worst - 1.0, 0.0, 1.0), 1.0, any(found < vec4<f32>(0.0)));
    if (torn > 0.0) {
        let other = 1.0 - part;
        let near = vec4<f32>(other.x, part.x, part.x, other.x) * vec4<f32>(part.y, part.y, other.y, other.y);
        let use_of = select(vec4<f32>(0.02), vec4<f32>(1.0), found > vec4<f32>(0.0));
        let gap = 1.0 + min(off * off, vec4<f32>(1e4));
        let share = (near + 0.01) * use_of / (gap * gap * gap);
        // Left, right, bottom and top.
        let pairs = share.xyxw + share.wzyz;
        // Two of them are as good at every corner that is missing. Rounding would choose one, so it is the first here.
        let good = 0.99 * max(max(pairs.x, pairs.y), max(pairs.z, pairs.w));
        var to = vec2<f32>(0.0);
        if (pairs.x >= good) {
            to = vec2<f32>(0.0, share.x / pairs.x);
        } else if (pairs.y >= good) {
            to = vec2<f32>(1.0, share.y / pairs.y);
        } else if (pairs.z >= good) {
            to = vec2<f32>(share.y / pairs.z, 1.0);
        } else {
            to = vec2<f32>(share.z / pairs.w, 0.0);
        }
        out.at = (first + 0.5 + mix(part, to, torn)) / size;
    }
    let gaps = abs(there - view_z) / (0.04 * far + 0.02);
    let least = min(min(gaps.x, gaps.y), min(gaps.z, gaps.w));
    // Leaves often have only pixels next to them that are a little nearer or further. Those will do.
    out.own = lacks(UNSEEN) || least < 6.0;
    if (shut) {
        let shade = textureSampleLevel(occlusion, clamped, out.at, 0.0);
        out.open = mix(1.0, shade.r, g.finish.y);
        out.sun = shade.b;
        out.lamps = shade.a;
    }
    return out;
}

// The light nearby on a surface that faces `face`. Where what a pass has found does not belong to this place it
// asks the probes, as nearby.wgsl does.
fn nearby(gaps: Gaps, pos: vec3<f32>, face: vec3<f32>, view: vec3<f32>) -> Nearby {
    var out = Nearby(vec4<f32>(0.0), vec3<f32>(0.0), 1.0, 0.0, vec3<f32>(0.0));
    if (!is_bounced()) {
        return out;
    }
    if (!lacks(UNSEEN) && !gaps.own) {
        let found = probed(pos, face, face, view);
        out.lean = found.lean / max(length(found.lean), 1.0);
        out.light = vec4<f32>(found.light.rgb / max(1.0 + dot(out.lean, face), 0.1), found.light.w);
        return out;
    }
    out.light = textureSampleLevel(near_light, clamped, gaps.at, 0.0);
    // What is longer than one says how narrow the source is.
    let lean = textureSampleLevel(near_lean, clamped, gaps.at, 0.0).xyz;
    let long = max(length(lean), 1.0);
    out.lean = lean / long;
    out.wide = clamp(2.0 - long, 0.0, 1.0);
    let part = textureSampleLevel(near_part, clamped, gaps.at, 0.0);
    out.part = part.rgb;
    out.sky = part.w;
    return out;
}

// ---- Reflection ---------------------------------------------------------------------------------
// The same terms as domains/render/render/shaders/pbr.wgsl, and on top of them the light that
// bounces between the facets of a rough surface (Fdez-Agüera 2019, Turquin 2019).

// The cross product keeps the precision that mirrors need and one minus the cosine loses.
fn ggx_d(n: vec3<f32>, h: vec3<f32>, alpha: f32) -> f32 {
    let across = cross(n, h);
    let along = max(dot(n, h), 0.0) * alpha;
    let k = alpha / max(dot(across, across) + along * along, 1e-14);
    return k * k / PI;
}

fn smith_v(n_dot_l: f32, n_dot_v: f32, alpha: f32) -> f32 {
    let a2 = alpha * alpha;
    let lv = sqrt(n_dot_v * n_dot_v * (1.0 - a2) + a2);
    let ll = sqrt(n_dot_l * n_dot_l * (1.0 - a2) + a2);
    return 0.5 / max(n_dot_l * lv + n_dot_v * ll, 1e-7);
}

// Reflection at an angle, from that head on and that at grazing incidence.
fn schlick_to(f0: vec3<f32>, f90: f32, cosine: f32) -> vec3<f32> {
    let x = clamp(1.0 - cosine, 0.0, 1.0);
    let x2 = x * x;
    return f0 + (f90 - f0) * (x2 * x2 * x);
}

fn schlick(f0: vec3<f32>, cosine: f32) -> vec3<f32> {
    return schlick_to(f0, 1.0, cosine);
}

// Scale and bias on F0 for light from everywhere, and the share that fibres reflect.
fn split_at(roughness: f32, n_dot_v: f32) -> vec3<f32> {
    return textureSampleLevel(split_sum, clamped,
        vec2<f32>(roughness, n_dot_v) * (31.0 / 32.0) + 0.5 / 32.0, 0.0).rgb;
}

// How much brighter a highlight is than one bounce off the facets makes it, for each unit of F0.
fn regained(table: vec2<f32>) -> f32 {
    return 1.0 / max(table.x + table.y, 0.05) - 1.0;
}

// Share of what relief turns this way that the eye sees, against a surface without relief. What it turns away
// from the eye lies behind what it turns towards it, and has no highlight to show.
fn relief_seen(normal: vec3<f32>, face: vec3<f32>, view: vec3<f32>) -> f32 {
    return clamp((dot(normal, view) + 0.02) / (max(dot(face, view), 0.0) + 0.02), 0.0, 1.0);
}

// Shares of the sun and of the light from all around that grass leaves for the ground below it. Its blades
// stand upright and face all ways.
fn grass_over(pos: vec3<f32>) -> vec2<f32> {
    // Square metres of leaf over one of ground.
    // The picture of them repeats 72 metres from the eye, so further away there is nothing to know.
    let away = abs(pos.xz - g.eye.xz);
    let known = 1.0 - smoothstep(58.0, 70.0, max(away.x, away.y));
    let leaf = textureSampleLevel(grass_cover, tiled, pos.xz / 144.0, 0.0).r * 4.0 * known;
    let up = clamp(g.sun_dir.y, 0.1, 1.0);
    return exp(-leaf * vec2<f32>(sqrt(1.0 - up * up) / up * 2.0 / PI, 0.9));
}

// Share of even light that leaves after more than one bounce.
fn scattered_again(f0: vec3<f32>, table: vec2<f32>) -> vec3<f32> {
    let lost = 1.0 - table.x - table.y;
    let mean = f0 + (1.0 - f0) / 21.0;
    return (f0 * table.x + table.y) * mean * lost / (1.0 - mean * lost);
}

// Crevices shut out reflections sooner than the wide light on matte surfaces (Lagarde and de
// Rousiers 2014).
fn narrowed(n_dot_v: f32, open: f32, roughness: f32) -> f32 {
    return clamp(pow(n_dot_v + open, exp2(-16.0 * roughness - 1.0)) - 1.0 + open, 0.0, 1.0);
}

struct Lit {
    normal: vec3<f32>,
    view: vec3<f32>,
    n_dot_v: f32,
    albedo: vec3<f32>,
    f0: vec3<f32>,
    f90: f32,
    alpha: f32,
    more: f32,              // how much brighter highlights are, see `regained`
    gloss: f32,             // and the share of them that is left
};

// Light from one source at a surface.
struct Ray {
    matte: vec3<f32>,       // towards the source as a whole
    power: f32,             // irradiance on a surface that faces it, for a source of colour one
    shine: vec3<f32>,       // towards the part of the source that the surface mirrors
    focus: f32,             // how much the size of the source thins out the highlight
};

// As `next_lamp`, for surfaces.
fn next_lamp_on(walk: ptr<function, Walk>) -> i32 {
    if (lacks(LAMPS)) {
        return -1;
    }
    // Those that stand for something that glows come after them, see `glow_lamps`.
    let i = next_light(walk);
    return select(i, -1, i >= i32(g.mist.w));
}

// What highlights are multiplied with.
fn gain(s: Lit) -> vec3<f32> {
    return (1.0 + s.f0 * s.more) * s.gloss;
}

// Radiance towards the eye per unit of irradiance.
fn reflect_light(s: Lit, ray: Ray) -> vec3<f32> {
    let matte = max(dot(s.normal, ray.matte), 0.0);
    let n_dot_l = dot(s.normal, ray.shine);
    let h = normalize(ray.shine + s.view);
    let f = schlick_to(s.f0, s.f90, abs(dot(s.view, h)));
    var out = (1.0 - f) * s.albedo * (matte / PI);
    if (n_dot_l > 0.0) {
        let shine = ggx_d(s.normal, h, s.alpha)
            * smith_v(n_dot_l, s.n_dot_v, s.alpha);
        out = out + f * gain(s) * (shine * n_dot_l * ray.focus);
    }
    return out;
}

// Highlight of the light nearby.
fn nearby_shine(near: Nearby, s: Lit, once: vec3<f32>, boost: vec3<f32>) -> vec3<f32> {
    var share = one_sided(near, s.alpha, s.normal);
    if (share > 0.0) {
        // Probes see all but small things that glow.
        let most = max(s.f0.r, max(s.f0.g, s.f0.b));
        let rough = sqrt(s.alpha);
        share = share * (1.0 - by_sight(rough, most) * near.wide) * (1.0 - by_outlook(rough, most));
    }
    if (share <= 0.0) {
        return vec3<f32>(0.0);
    }
    // The middle of the part that is above the surface.
    var way = near.lean / max(length(near.lean), 1e-6);
    let half = low_part(near.wide);
    way = normalize(way + s.normal * (0.5 * max(half - dot(s.normal, way), 0.0)));
    let n_dot_l = max(dot(s.normal, way), 1e-3);
    // The wider it is, the wider the highlight: their variances add up.
    let alpha = min(sqrt(s.alpha * s.alpha + 0.8 * near.wide), 1.0);
    let h = normalize(way + s.view);
    let f = schlick_to(s.f0, s.f90, abs(dot(s.view, h)));
    let shine = ggx_d(s.normal, h, alpha) * smith_v(n_dot_l, s.n_dot_v, alpha);
    // Seen edge on, a surface would send all of it on if it came from one point. What is wide looks no brighter
    // in it than it is, times what the surface reflects of light from everywhere.
    let bright = 1.0 / max(near.wide * max(n_dot_l, 0.4 * sqrt(near.wide)), 1e-4);
    // The light that arrives here has the cosine in it.
    return near.light.rgb * min(f * (PI * shine), once * bright) * boost * ((1.0 + dot(near.lean, s.normal)) * share);
}

// Angle between two directions over its sine, times their cross product (Heitz et al. 2016).
fn edge_of(a: vec3<f32>, b: vec3<f32>) -> vec3<f32> {
    let x = dot(a, b);
    let y = abs(x);
    let p = 0.8543985 + (0.4965155 + 0.0145206 * y) * y;
    let q = 3.4175940 + (4.1616724 + y) * y;
    let v = p / q;
    let share = select(0.5 * inverseSqrt(max(1.0 - x * x, 1e-7)) - v, v, x > 0.0);
    return cross(a, b) * share;
}

// The share of the highlight of a lamp that no mirror shows: smooth surfaces show what glows there itself, see
// `one_sided`. `mark` is `along.w` of the lamp.
fn unseen(mark: f32, alpha: f32) -> f32 {
    if (mark >= 0.0 || lacks(MIRRORS)) {
        return 1.0;
    }
    return mix(1.0, smoothstep(0.08, 0.16, alpha), g.mirrors.x);
}

// Light from a lamp or a panel. `mirror` is where the view ends up after the surface, whose
// roughness squared is `alpha`.
//
// It has a single way out. With more of them compilers hold all of what it returns from one lamp to the next, eight
// registers in the place that needs the most of them. The corners of a panel come one after the other for the same reason.
fn local_light(light: Light, pos: vec3<f32>, mirror: vec3<f32>, alpha: f32) -> Ray {
    let d = light.position.xyz - pos;
    let dist2 = dot(d, d);
    let dist = sqrt(max(dist2, 1e-6));
    let x = dist2 / (light.position.w * light.position.w);
    let window = clamp(1.0 - x * x, 0.0, 1.0);
    let radius = light.size.x;
    var matte = d / dist;
    var power = 0.0;
    var aim = d;
    if (window <= 0.0) {
        // Out of its reach.
    } else if (!lacks(SPECIAL_LAMPS) && light.across.w > 0.5) {
        let depth = -dot(d, light.axis.xyz);
        if (depth > 0.0) {
            let right = light.across.xyz;
            let up = light.along.xyz;
            let first = normalize(d - right - up);
            var last = first;
            var next = normalize(d + right - up);
            var sum = edge_of(last, next);
            last = next;
            next = normalize(d + right + up);
            sum = sum + edge_of(last, next);
            last = next;
            next = normalize(d - right + up);
            sum = sum + edge_of(last, next) + edge_of(next, first);
            let size = length(sum);
            // The panel has a radiance of one over its area.
            power = size * 2.0 * PI / (8.0 * length(cross(right, up)));
            matte = sum / max(size, 1e-9) * sign(dot(sum, d));
            // Where the mirrored view meets the plane of the panel, or far along it if it never does.
            let toward = -dot(mirror, light.axis.xyz);
            let hit = mirror * (depth / max(toward, 0.02)) - d;
            aim = d + right * clamp(dot(hit, right) / dot(right, right), -1.0, 1.0)
                + up * clamp(dot(hit, up) / dot(up, up), -1.0, 1.0);
        }
    } else {
        let cone = clamp((dot(-matte, light.axis.xyz) - light.color.w) * light.axis.w, 0.0, 1.0);
        power = cone * cone / max(dist2, radius * radius);
        let off = mirror * dot(d, mirror) - d;
        aim = d + off * min(radius * inverseSqrt(max(dot(off, off), 1e-9)), 1.0);
    }
    let wide = alpha / min(alpha + radius / (2.0 * dist), 1.0);
    return Ray(matte, power * window * window, normalize(aim), wide * wide * unseen(light.along.w, alpha));
}

// What a surface sends to the eye of lamp `i`, which is neither a panel nor has shadow maps. The
// same as `local_light` and `reflect_light` give, in fewer steps.
fn plain_lamp(i: i32, s: Lit, pos: vec3<f32>, mirror: vec3<f32>) -> vec3<f32> {
    let place = lights[i].position;
    let radius = lights[i].size.x;
    let d = place.xyz - pos;
    let dist2 = max(dot(d, d), 1e-6);
    let x = dist2 / (place.w * place.w);
    // Out of reach, or all of the lamp is behind the surface.
    if (x >= 1.0 || dot(d, s.normal) <= -radius) {
        return vec3<f32>(0.0);
    }
    let near = inverseSqrt(dist2);
    let l = d * near;
    let window = 1.0 - x * x;
    let cone = clamp((dot(-l, lights[i].axis.xyz) - lights[i].color.w) * lights[i].axis.w, 0.0, 1.0);
    let power = cone * cone * window * window / max(dist2, radius * radius);
    let off = mirror * dot(d, mirror) - d;
    let shine = normalize(d + off * min(radius * inverseSqrt(max(dot(off, off), 1e-9)), 1.0));
    let h = normalize(shine + s.view);
    let f = schlick_to(s.f0, s.f90, abs(dot(s.view, h)));
    var out = (1.0 - f) * s.albedo * (max(dot(s.normal, l), 0.0) / PI);
    let n_dot_l = dot(s.normal, shine);
    if (n_dot_l > 0.0) {
        let wide = s.alpha / min(s.alpha + radius * 0.5 * near, 1.0);
        out = out + f * gain(s) * (ggx_d(s.normal, h, s.alpha) * smith_v(n_dot_l, s.n_dot_v, s.alpha)
            * n_dot_l * wide * wide * unseen(lights[i].along.w, s.alpha));
    }
    return lights[i].color.rgb * power * out;
}

// The next of the strongest things that glow, or -1.
fn next_glow(walk: ptr<function, Walk>) -> i32 {
    var i = next_light(walk);
    while (i >= 0 && i < i32(g.mist.w)) {
        i = next_light(walk);
    }
    return select(i, -1, i >= i32(g.cells.w));
}

// Which of them leads each channel at a place: the one that gives the most there when nothing is in the way.
struct Leading {
    lamp: vec4<i32>,    // or -1
    worth: vec4<f32>,
    next: vec4<f32>,    // what the second gives
};

fn leading_at(pos: vec3<f32>) -> Leading {
    var out = Leading(vec4<i32>(-1), vec4<f32>(0.0), vec4<f32>(0.0));
    var walk = lamps_at(pos);
    for (var i = next_glow(&walk); i >= 0; i = next_glow(&walk)) {
        let place = lights[i].position;
        let d = place.xyz - pos;
        let dist2 = dot(d, d);
        let x = dist2 / (place.w * place.w);
        let window = max(1.0 - x * x, 0.0);
        let radius = lights[i].size.x;
        let worth = brightness(lights[i].color.rgb) * window * window / max(dist2, radius * radius);
        let k = channel_of(lights[i]);
        if (worth > out.worth[k]) {
            out.next[k] = out.worth[k];
            out.worth[k] = worth;
            out.lamp[k] = i;
        } else {
            out.next[k] = max(out.next[k], worth);
        }
    }
    return out;
}

// How much of its light the one that leads gives each pixel for itself. The rest, and that of the others, is part of
// what nearby.wgsl finds. Where two give the same nothing is left, so nobody sees where one takes over.
fn led(at: Leading) -> vec4<f32> {
    let share = 1.0 - smoothstep(vec4<f32>(0.4), vec4<f32>(0.8), at.next / max(at.worth, vec4<f32>(1e-12)));
    return select(vec4<f32>(0.0), share, at.worth > vec4<f32>(0.0));
}

// The lamps that a place finds the light of for itself, and how much of it, packed as they are held for long. Who
// leads was found with the shadows, for one pixel in four: where another takes over its share is nothing, so that is
// fine enough.
fn leading_here(pos: vec3<f32>, gaps: Gaps) -> vec2<u32> {
    if (!lacks(UNSEEN) && !gaps.own) {
        let at = leading_at(pos);
        return vec2<u32>(pack4x8unorm(vec4<f32>(at.lamp - i32(g.mist.w) + 1) / 255.0), pack4x8unorm(led(at)));
    }
    let texel = vec2<i32>(gaps.at * vec2<f32>(textureDimensions(near_lamps)));
    return vec2<u32>(pack4x8unorm(textureLoad(near_lamps, texel, 0)),
        pack4x8unorm(textureSampleLevel(near_open, clamped, gaps.at, 0.0)));
}

// Adds what a surface sends to the eye of the strongest things that glow. Their shadows come from a pass for one pixel
// in four, as they take the most time and are soft. How the light falls on edges and relief does not.
fn glow_lamps(color: vec3<f32>, s: Lit, pos: vec3<f32>, gaps: Gaps) -> vec3<f32> {
    var sum = color;
    if (lacks(GLOWS)) {
        return sum;
    }
    let at = leading_here(pos, gaps);
    let mirror = reflect(-s.view, s.normal);
    for (var k = 0u; k < 4u; k = k + 1u) {
        let name = extractBits(at.x, 8u * k, 8u);
        let share = extractBits(at.y, 8u * k, 8u);
        if (name > 0u && share > 0u) {
            sum = sum + f32(share) / 255.0 * plain_lamp(i32(g.mist.w) + i32(name) - 1, s, pos, mirror);
        }
    }
    return sum;
}

// The light of the same on a matte white surface that faces `face`.
fn glow_matte(pos: vec3<f32>, face: vec3<f32>, gaps: Gaps) -> vec3<f32> {
    var sum = vec3<f32>(0.0);
    if (lacks(GLOWS)) {
        return sum;
    }
    let at = leading_here(pos, gaps);
    for (var k = 0u; k < 4u; k = k + 1u) {
        let name = extractBits(at.x, 8u * k, 8u);
        let share = extractBits(at.y, 8u * k, 8u);
        if (name > 0u && share > 0u) {
            let i = i32(g.mist.w) + i32(name) - 1;
            let ray = local_light(lights[i], pos, face, 1.0);
            sum = sum + lights[i].color.rgb * (f32(share) / 255.0 * ray.power * max(dot(face, ray.matte), 0.0) / PI);
        }
    }
    return sum;
}

// Whether light along a ray gets to the front of a surface at all. Most of the time goes into
// shadows, which make no difference to the rest.
fn faces(normal: vec3<f32>, ray: Ray) -> bool {
    return max(dot(normal, ray.matte), dot(normal, ray.shine)) > 0.0;
}

fn sun_ray() -> Ray {
    return Ray(g.sun_dir.xyz, 1.0, g.sun_dir.xyz, 1.0);
}
