// Rays from the probes through triangles that stand for the scene, and the light where they end.

// Up to four boxes, the sides of which are counted in steps from one corner, see bounce/tree.rs.
struct Quad {
    corner: vec3<f32>,
    kinds: u32,         // six bits for the step along each axis, three for each box
    low: vec3<u32>,     // a byte for each box
    boxes: u32,         // the first of the boxes in them
    high: vec3<u32>,
    held: u32,          // the first of what last ones hold
};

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
    root: u32,                  // what is in it, see `waiting`
    glow: vec3<f32>,
    lamps: u32,                 // what glows but has lamps for that, as in `Triangle`
};

struct Hunt {
    things: u32,
    lamps: u32,
    pad: vec2<u32>,
};

@group(1) @binding(0) var<uniform> hunt: Hunt;
@group(1) @binding(1) var<storage, read> quads: array<Quad>;
@group(1) @binding(2) var<storage, read> triangles: array<Triangle>;
@group(1) @binding(3) var<storage, read> top: array<Quad>;
@group(1) @binding(4) var<storage, read> things: array<Thing>;
@group(1) @binding(5) var<storage, read> lamps: array<Light>;
@group(1) @binding(6) var<storage, read> turns: array<Turn>;
@group(1) @binding(7) var<storage, read_write> found: array<vec4<f32>>;

const NEVER: f32 = 1e30;
// As few rays as these would miss what is small and bright in a sharp sky, or find too much of it.
const SOFT: f32 = 0.35;

struct Hit {
    away: f32,
    thing: u32,
    triangle: u32,
};

var<private> dice: u32;

fn chance() -> f32 {
    dice = stirred(dice);
    return share_of(dice);
}

fn turned_over(dir: vec3<f32>) -> vec3<f32> {
    return 1.0 / select(dir, vec3<f32>(1e-12), abs(dir) < vec3<f32>(1e-12));
}

fn bytes_of(four: u32) -> vec4<f32> {
    return vec4<f32>((vec4<u32>(four) >> vec4<u32>(0u, 8u, 16u, 24u)) & vec4<u32>(255u));
}

// How far each of four boxes is along a ray.
fn boxes_at(quad: Quad, start: vec3<f32>, over: vec3<f32>, limit: f32) -> vec4<f32> {
    let corner = (quad.corner - start) * over;
    let size = ((vec3<u32>(quad.kinds) >> vec3<u32>(0u, 6u, 12u)) & vec3<u32>(63u)) + 95u;
    let step = bitcast<vec3<f32>>(size << vec3<u32>(23u)) * over;
    let turned = over < vec3<f32>(0.0);
    let near = select(quad.low, quad.high, turned);
    let far = select(quad.high, quad.low, turned);
    let first = max(
        max(corner.x + bytes_of(near.x) * step.x, corner.y + bytes_of(near.y) * step.y),
        max(corner.z + bytes_of(near.z) * step.z, vec4<f32>(0.0)),
    );
    let last = min(
        min(corner.x + bytes_of(far.x) * step.x, corner.y + bytes_of(far.y) * step.y),
        min(corner.z + bytes_of(far.z) * step.z, vec4<f32>(limit)),
    );
    // Rounding must not let a ray through between two boxes.
    return select(vec4<f32>(NEVER), first, first <= last * 1.000001);
}

// What rays still have to look into: a quad, or what a last box holds, and in the upper eight bits how much that is.
// In registers these would take the room of half of the groups. They are not empty at first, see bounce/mod.rs.
var<workgroup> waiting: array<u32, 3904>;  // 61 for each ray of the group
const BACK: u32 = 0xffffffffu;             // from the boxes of a thing to those around things
const MORE: u32 = 5u;                      // the kind of a box with boxes in it
var<private> lane: u32;

// What is in each of four boxes, in the same way.
fn insides_of(quad: Quad, kinds: vec4<u32>) -> vec4<u32> {
    let more = kinds == vec4<u32>(MORE);
    let boxes = select(vec4<u32>(0u), vec4<u32>(1u), more);
    let held = select(kinds, vec4<u32>(0u), more);
    let boxes_before = vec4<u32>(0u, boxes.x, boxes.x + boxes.y, boxes.x + boxes.y + boxes.z);
    let held_before = vec4<u32>(0u, held.x, held.x + held.y, held.x + held.y + held.z);
    return select((quad.held + held_before) | (kinds << vec4<u32>(24u)), quad.boxes + boxes_before, more);
}

// The first triangle along a ray, or with `any` one of them. Boxes around things and those around their
// triangles are looked at in the same loop, so that rays of a group seldom wait for each other.
fn nearest(start: vec3<f32>, dir: vec3<f32>, limit: f32, any: bool) -> Hit {
    var best = Hit(limit, 0u, 0xffffffffu);
    if (hunt.things == 0u) {
        return best;
    }
    let over_all = turned_over(dir);
    var o = start;
    var d = dir;
    var over = over_all;
    // The thing that the ray is in.
    var which = BACK;
    var at = 0u;
    var height = 0u;
    loop {
        let first = at & 0xffffffu;
        let count = at >> 24u;
        var next = BACK;
        if (count == 0u) {
            var quad: Quad;
            if (which == BACK) {
                quad = top[first];
            } else {
                quad = quads[first];
            }
            let kinds = (vec4<u32>(quad.kinds) >> vec4<u32>(18u, 21u, 24u, 27u)) & vec4<u32>(7u);
            let away = select(vec4<f32>(NEVER), boxes_at(quad, o, over, best.away), kinds > vec4<u32>(0u));
            // Which box it is takes the place of the last two bits. The nearest comes first.
            var order = (bitcast<vec4<u32>>(away) & vec4<u32>(0xfffffffcu)) | vec4<u32>(0u, 1u, 2u, 3u);
            order = vec4<u32>(min(order.xy, order.zw), max(order.xy, order.zw));
            order = vec4<u32>(min(order.x, order.y), max(order.x, order.y), min(order.z, order.w), max(order.z, order.w));
            order = vec4<u32>(order.x, min(order.y, order.z), max(order.y, order.z), order.w);
            let hits = dot(select(vec4<u32>(0u), vec4<u32>(1u), away < vec4<f32>(NEVER)), vec4<u32>(1u));
            if (hits > 0u) {
                let insides = insides_of(quad, kinds);
                for (var i = hits - 1u; i > 0u; i = i - 1u) {
                    waiting[height * 64u + lane] = insides[order[i] & 3u];
                    height = height + 1u;
                }
                next = insides[order.x & 3u];
            }
        } else if (which == BACK) {
            // A last box around things holds a single one.
            waiting[height * 64u + lane] = BACK;
            height = height + 1u;
            which = first;
            let rows = things[which].rows;
            let origin = vec4<f32>(start, 1.0);
            o = vec3<f32>(dot(rows[0], origin), dot(rows[1], origin), dot(rows[2], origin));
            d = vec3<f32>(dot(rows[0].xyz, dir), dot(rows[1].xyz, dir), dot(rows[2].xyz, dir));
            over = turned_over(d);
            next = things[which].root;
        } else {
            for (var i = first; i < first + count; i = i + 1u) {
                let t = triangles[i];
                let ab = t.b - t.a;
                let ac = t.c - t.a;
                let p = cross(d, ac);
                let size = dot(ab, p);
                let over_size = 1.0 / select(size, 1e-30, size == 0.0);
                let s = o - t.a;
                let u = dot(s, p) * over_size;
                let q = cross(s, ab);
                let v = dot(d, q) * over_size;
                let away = dot(ac, q) * over_size;
                if (u >= 0.0 && v >= 0.0 && u + v <= 1.0 && away > 0.0 && away < best.away) {
                    let there = t.color >> 24u;
                    if (there == 255u || chance() * 255.0 < f32(there)) {
                        best = Hit(away, which, i);
                    }
                }
            }
            if (any && best.triangle != 0xffffffffu) {
                return best;
            }
        }
        if (next == BACK) {
            if (height == 0u) {
                return best;
            }
            height = height - 1u;
            next = waiting[height * 64u + lane];
            if (next == BACK) {
                if (height == 0u) {
                    return best;
                }
                which = BACK;
                o = start;
                d = dir;
                over = over_all;
                height = height - 1u;
                next = waiting[height * 64u + lane];
            }
        }
        at = next;
    }
    return best;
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

@compute @workgroup_size(64)
fn cs_trace(@builtin(workgroup_id) group: vec3<u32>, @builtin(local_invocation_index) i: u32) {
    let turn = turns[group.x];
    if (turn.weight <= 0.0) {
        return;
    }
    lane = i;
    dice = turn.seed ^ (i * 2654435769u);
    let start = (vec3<f32>(turn.cell) + 0.5) * g.probes[turn.grid].w;
    let way = ray_way(i, turn.seed);
    var light = light_along(start, way, false);
    light = vec4<f32>(min(light.rgb, vec3<f32>(5000.0)), light.w);
    if (turn.weight < 1.0 && light.w < FAR) {
        // Something small and bright that hardly any ray meets would light up one probe and not the
        // next. A single ray may at most double what the probe has, in its strongest colour as blue counts
        // for little in how bright something is.
        let known = textureLoad(probe_lean, vec2<i32>(probe_square(turn.cell)), turn.grid, 0).w;
        let most = f32(RAYS) * known + 1e-3;
        let strongest = max(light.r, max(light.g, light.b));
        light = vec4<f32>(light.rgb * min(most / max(strongest, 1e-9), 1.0), light.w);
    }
    let first = group.x * FOUND;
    found[first + i] = light;
    found[first + RAYS + i] = vec4<f32>(min(reflected(way, SOFT, 1.0), vec3<f32>(5000.0)), 0.0);
    if (i < u32(LIGHT_SIDE * LIGHT_SIDE)) {
        let texel = vec2<f32>(vec2<u32>(i % u32(LIGHT_SIDE), i / u32(LIGHT_SIDE)));
        found[first + 2u * RAYS + i] = vec4<f32>(hemisphere(folded((texel + 0.5) / f32(LIGHT_SIDE)), 1.0), 0.0);
    }
}
