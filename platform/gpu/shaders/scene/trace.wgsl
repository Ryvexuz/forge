// Rays from the probes through triangles that stand for the scene, and the light where they end. What finds those
// triangles is `nearest` in walk.wgsl, or in units.wgsl where the card has units for that.

struct Triangle {
    a: vec3<f32>,
    color: u32,     // square roots
    b: vec3<f32>,
    glow: u32,      // shared exponent
    c: vec3<f32>,
    both: u32,      // BOTH and LAMP, and above them what comes through of the light on the other side, as `color`
};

const BOTH: u32 = 1u;   // it has two outsides
const LAMP: u32 = 2u;   // a lamp gives its light, so to probes it is dark

// All of a thing, or a branch of its tree.
struct Thing {
    rows: array<vec4<f32>, 3>,  // start the world to the thing
    tint: vec3<f32>,
    root: u32,                  // what is in it, see walk.wgsl and units.wgsl
    glow: vec3<f32>,
    lamps: u32,                 // what glows but has lamps for that, as in `Triangle`
};

struct Hunt {
    things: u32,
    lamps: u32,
    pad: vec2<u32>,
};

@group(1) @binding(0) var<uniform> hunt: Hunt;
@group(1) @binding(2) var<storage, read> triangles: array<Triangle>;
@group(1) @binding(4) var<storage, read> things: array<Thing>;
@group(1) @binding(5) var<storage, read> lamps: array<Light>;
@group(1) @binding(6) var<storage, read> turns: array<Turn>;
@group(1) @binding(7) var<storage, read_write> found: array<vec4<f32>>;
@group(1) @binding(8) var sky_parts: texture_2d<f32>;   // see sky_cells.wgsl; a single texel without a photographed sky

const NEVER: f32 = 1e30;
// As few rays as these would miss what is small and bright in a sharp sky, or find too much of it.
const SOFT: f32 = 0.35;

struct Hit {
    away: f32,
    thing: u32,
    triangle: u32,
};

var<private> dice: u32;
var<private> lane: u32;     // which ray of its group it is

fn chance() -> f32 {
    dice = stirred(dice);
    return share_of(dice);
}

fn is_open(start: vec3<f32>, dir: vec3<f32>, limit: f32) -> bool {
    return nearest(start, dir, limit, true).triangle == 0xffffffffu;
}

fn unpack_glow(bits: u32) -> vec3<f32> {
    let parts = vec3<f32>(vec3<u32>(bits, bits >> 9u, bits >> 18u) & vec3<u32>(511u));
    return parts * exp2(f32(bits >> 27u) - 24.0);
}

// Light that leaves the place where a ray ends, and how far that is. Less than nothing for the
// inside of a thing. With `clear` it is what a smooth surface shows: the sky is sharp, and what has
// lamps glows as well.
fn light_along(start: vec3<f32>, dir: vec3<f32>, clear: bool) -> vec4<f32> {
    let hit = nearest(start, dir, FAR, false);
    if (hit.triangle == 0xffffffffu) {
        // The sun itself is not in these, as it is looked for at every hit.
        return vec4<f32>(reflected(dir, select(SOFT, 0.0, clear), 1.0), FAR);
    }
    let t = triangles[hit.triangle];
    let rows = things[hit.thing].rows;
    let across = cross(t.b - t.a, t.c - t.a);
    let into = vec3<f32>(dot(rows[0].xyz, dir), dot(rows[1].xyz, dir), dot(rows[2].xyz, dir));
    let behind = dot(across, into) > 0.0;
    if (behind && (t.both & BOTH) == 0u) {
        return vec4<f32>(0.0, 0.0, 0.0, -hit.away);
    }
    var normal = normalize(rows[0].xyz * across.x + rows[1].xyz * across.y + rows[2].xyz * across.z);
    normal = normal * select(1.0, -1.0, behind);
    let pos = start + dir * hit.away + normal * 0.01;
    let root = unpack4x8unorm(t.color).rgb;
    let base = min(root * root * things[hit.thing].tint, vec3<f32>(0.95));
    let thin = unpack4x8unorm(t.both).yzw;
    let leaf = min(thin * thin * things[hit.thing].tint, vec3<f32>(0.95));
    let is_leaf = (t.both >> 8u) != 0u;

    // Where probes know nothing yet it counts as dark. Light that is not there would go from wall to
    // wall for seconds, and light that is there comes by itself.
    let near = probed(pos, normal, normal, normal);
    var light = (near.light.rgb * near.light.w + hemisphere(normal, 1.0) * (1.0 - near.inside)) * base;
    // Where the other side of a leaf is.
    let beyond = pos - normal * 0.02;
    if (is_leaf) {
        let there = probed(beyond, -normal, -normal, -normal);
        light = light + (there.light.rgb * there.light.w + hemisphere(-normal, 1.0) * (1.0 - there.inside)) * leaf;
    }
    let sunny = dot(normal, g.sun_dir.xyz);
    if ((sunny > 0.0 || is_leaf) && max(g.sun_color.r, max(g.sun_color.g, g.sun_color.b)) > 0.0
        && is_open(select(beyond, pos, sunny > 0.0), g.sun_dir.xyz, FAR)) {
        light = light + select(leaf, base, sunny > 0.0) * g.sun_color.rgb * (abs(sunny) * under_clouds(pos) / PI);
    }
    // One lamp stands for all, chosen in proportion to what it gives when nothing is in its way.
    var total = 0.0;
    var share = 0.0;
    var chosen = 0u;
    for (var i = 0u; i < hunt.lamps; i = i + 1u) {
        let ray = local_light(lamps[i], pos, normal, 1.0);
        let color = lamps[i].color.rgb;
        let facing = dot(normal, ray.matte);
        let power = ray.power * max(facing, select(0.0, -facing, is_leaf)) * max(color.r, max(color.g, color.b));
        if (power > 0.0) {
            total = total + power;
            if (chance() * total < power) {
                chosen = i;
                share = power;
            }
        }
    }
    if (share > 0.0) {
        let lamp = lamps[chosen];
        let ray = local_light(lamp, pos, normal, 1.0);
        let facing = dot(normal, ray.matte);
        let begin = select(beyond, pos, facing > 0.0);
        let gap = lamp.position.xyz - begin;
        let away = length(gap);
        // As in its shadow maps, what is this close to it casts no shadow.
        let limit = away - max(lamp.size.x, lamp.position.w * 0.01) - 0.01;
        if (lamp.size.y < 0.0 || limit <= 0.0 || is_open(begin, gap / away, limit)) {
            light = light + select(leaf, base, facing > 0.0) * lamp.color.rgb
                * (ray.power * abs(facing) / PI * total / share);
        }
    }
    var glow = things[hit.thing].glow;
    if (clear || (t.both & LAMP) == 0u) {
        glow = glow + unpack_glow(t.glow);
    }
    if (clear) {
        glow = glow + unpack_glow(things[hit.thing].lamps);
    }
    return vec4<f32>(light * g.bounced.x + glow, hit.away);
}

// How many rays of a probe look for what is bright in the sky.
fn seekers() -> u32 {
    if (textureDimensions(sky_parts).x < 2u) {
        return 0u;
    }
    return u32(textureLoad(sky_parts, sky_way(SKY_WAYS), 0).r);
}

// The direction of one of those rays.
fn bright_way(i: u32, count: u32) -> vec3<f32> {
    let at = min(u32((f32(i) + chance()) / f32(count) * f32(SKY_WAYS)), SKY_WAYS - 1u);
    let cell = i32(textureLoad(sky_parts, sky_way(at), 0).r);
    let across = cell % SKY_WIDTH;
    let place = vec2<f32>(vec2<i32>(across % SKY_SIDE, cell / SKY_WIDTH)) + vec2<f32>(chance(), chance());
    let way = cube_way(across / SKY_SIDE, place / f32(SKY_SIDE));
    // Back from the space of the panorama, see `turned`.
    return vec3<f32>(g.surround.x * way.x + g.surround.y * way.z, way.y, g.surround.x * way.z - g.surround.y * way.x);
}

@compute @workgroup_size(64)
fn cs_trace(@builtin(workgroup_id) group: vec3<u32>, @builtin(local_invocation_index) i: u32) {
    let turn = turns[group.x];
    if (turn.weight <= 0.0) {
        return;
    }
    lane = i;
    dice = turn.seed ^ (i * 2654435769u);
    let start = (vec3<f32>(turn.cell) + 0.5) * g.probes[turn.grid].w;
    // What is small and bright in the sky, as the lamps of a studio or the sun behind thin clouds, hardly any ray would
    // meet by chance. Some look for it, and all count less the more likely they were to go where they did (Veach and
    // Guibas 1995).
    let seeking = seekers();
    var way: vec3<f32>;
    if (i < seeking) {
        way = bright_way(i, seeking);
    } else {
        way = ray_way(i - seeking, RAYS - seeking, turn.seed);
    }
    var worth = 1.0;
    var sky = min(reflected(way, SOFT, 1.0), vec3<f32>(5000.0));
    if (seeking > 0u) {
        let cell = textureLoad(sky_parts, sky_cell(turned(way)), 0);
        worth = f32(RAYS) / (f32(RAYS - seeking) + f32(seeking) * cell.a);
        sky = cell.rgb * g.surround.z * g.ground.w;
    }
    var light = light_along(start, way, false);
    light = vec4<f32>(min(light.rgb, vec3<f32>(5000.0)), light.w);
    if (turn.weight < 1.0 && light.w < FAR) {
        // Something small and bright that hardly any ray meets would light up one probe and not the
        // next. A single ray may at most double what the probe has, in its strongest colour as blue counts
        // for little in how bright something is.
        let known = textureLoad(probe_lean, vec2<i32>(probe_square(turn.cell)), turn.grid, 0).w;
        let most = (f32(RAYS) * known + 1e-3) / worth;
        let strongest = max(light.r, max(light.g, light.b));
        light = vec4<f32>(light.rgb * min(most / max(strongest, 1e-9), 1.0), light.w);
    }
    let first = group.x * FOUND;
    found[first + i] = light;
    found[first + RAYS + i] = vec4<f32>(sky, 0.0);
    found[first + WAYS + i] = vec4<f32>(way, worth);
    if (i < u32(LIGHT_SIDE * LIGHT_SIDE)) {
        let texel = vec2<f32>(vec2<u32>(i % u32(LIGHT_SIDE), i / u32(LIGHT_SIDE)));
        found[first + 2u * RAYS + i] = vec4<f32>(hemisphere(folded((texel + 0.5) / f32(LIGHT_SIDE)), 1.0), 0.0);
    }
}
