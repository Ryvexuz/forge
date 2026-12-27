// Rays from the probes through triangles that stand for the scene, and the light where they end.
struct Node {
    low: vec3<f32>,
    first: u32,
    high: vec3<f32>,
    count: u32,
};

struct Triangle {
    a: vec3<f32>,
    color: u32,     // square roots
    b: vec3<f32>,
    glow: u32,      // shared exponent
    c: vec3<f32>,
    both: u32,
};

// All of a thing, or a branch of its tree.
struct Thing {
    rows: array<vec4<f32>, 3>,  // start the world to the thing
    tint: vec3<f32>,
    root: u32,                  // what is in it, see `waiting`
    glow: vec3<f32>,
    pad: u32,
};

struct Hunt {
    things: u32,
    lamps: u32,
    pad: vec2<u32>,
};

@group(1) @binding(0) var<uniform> hunt: Hunt;
@group(1) @binding(1) var<storage, read> nodes: array<Node>;
@group(1) @binding(2) var<storage, read> triangles: array<Triangle>;
@group(1) @binding(3) var<storage, read> top: array<Node>;
@group(1) @binding(4) var<storage, read> things: array<Thing>;
@group(1) @binding(5) var<storage, read> lamps: array<Light>;
@group(1) @binding(6) var<storage, read> turns: array<Turn>;
@group(1) @binding(7) var<storage, read_write> found: array<vec4<f32>>;

const FAR: f32 = 400.0;
const NEVER: f32 = 1e30;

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

// How far a box is along a ray.
fn box_at(node: Node, start: vec3<f32>, over: vec3<f32>, limit: f32) -> f32 {
    let a = (node.low - start) * over;
    let b = (node.high - start) * over;
    let near = min(a, b);
    let far = max(a, b);
    let first = max(max(near.x, near.y), max(near.z, 0.0));
    let last = min(min(far.x, far.y), min(far.z, limit));
    return select(NEVER, first, first <= last);
}

// Boxes that rays still have to look into: where the two in one begin, or what a last one holds, and in the upper
// eight bits how much that is. In registers these would take the room of half of the groups. They are not empty at
// first, see bounce/mod.rs.
var<workgroup> waiting: array<u32, 3904>;  // 61 for each ray of the group
const BACK: u32 = 0xffffffffu;             // from the boxes of a thing to those around things
var<private> lane: u32;

fn inside_of(node: Node) -> u32 {
    return node.first | (node.count << 24u);
}

// The first triangle along a ray, or with `any` one of them. Boxes around things and those around their
// triangles are looked at in the same loop, so that rays of a group seldom wait for each other.
fn nearest(start: vec3<f32>, dir: vec3<f32>, limit: f32, any: bool) -> Hit {
    var best = Hit(limit, 0u, 0xffffffffu);
    if (hunt.things == 0u) {
        return best;
    }
    let over_all = turned_over(dir);
    if (box_at(top[0], start, over_all, limit) >= NEVER) {
        return best;
    }
    var o = start;
    var d = dir;
    var over = over_all;
    // The thing that the ray is in.
    var which = BACK;
    var at = inside_of(top[0]);
    var height = 0u;
    loop {
        let first = at & 0xffffffu;
        let count = at >> 24u;
        var next = BACK;
        if (count == 0u) {
            var a: Node;
            var b: Node;
            if (which == BACK) {
                a = top[first];
                b = top[first + 1u];
            } else {
                a = nodes[first];
                b = nodes[first + 1u];
            }
            let to_a = box_at(a, o, over, best.away);
            let to_b = box_at(b, o, over, best.away);
            if (min(to_a, to_b) < NEVER) {
                let second = to_b < to_a;
                next = select(inside_of(a), inside_of(b), second);
                if (max(to_a, to_b) < NEVER) {
                    waiting[height * 64u + lane] = select(inside_of(b), inside_of(a), second);
                    height = height + 1u;
                }
            }
        } else if (which == BACK) {
            if (count > 1u) {
                waiting[height * 64u + lane] = (first + 1u) | ((count - 1u) << 24u);
                height = height + 1u;
            }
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
// inside of a thing.
fn light_along(start: vec3<f32>, dir: vec3<f32>) -> vec4<f32> {
    let hit = nearest(start, dir, FAR, false);
    if (hit.triangle == 0xffffffffu) {
        // The sun itself is not in these, as it is looked for at every hit.
        return vec4<f32>(reflected(dir, 0.35, 1.0), FAR);
    }
    let t = triangles[hit.triangle];
    let rows = things[hit.thing].rows;
    let across = cross(t.b - t.a, t.c - t.a);
    let into = vec3<f32>(dot(rows[0].xyz, dir), dot(rows[1].xyz, dir), dot(rows[2].xyz, dir));
    let behind = dot(across, into) > 0.0;
    if (behind && t.both == 0u) {
        return vec4<f32>(0.0, 0.0, 0.0, -hit.away);
    }
    var normal = normalize(rows[0].xyz * across.x + rows[1].xyz * across.y + rows[2].xyz * across.z);
    normal = normal * select(1.0, -1.0, behind);
    let pos = start + dir * hit.away + normal * 0.01;
    let root = unpack4x8unorm(t.color).rgb;
    let base = min(root * root * things[hit.thing].tint, vec3<f32>(0.95));

    // Where probes know nothing yet it counts as dark. Light that is not there would go from wall to
    // wall for seconds, and light that is there comes by itself.
    let near = probed(pos, normal, normal, normal);
    var light = near.light.rgb * near.light.w + hemisphere(normal, 1.0) * (1.0 - near.inside);
    let sunny = dot(normal, g.sun_dir.xyz);
    if (sunny > 0.0 && max(g.sun_color.r, max(g.sun_color.g, g.sun_color.b)) > 0.0
        && is_open(pos, g.sun_dir.xyz, FAR)) {
        light = light + g.sun_color.rgb * (sunny * under_clouds(pos) / PI);
    }
    // One lamp stands for all, chosen in proportion to what it gives when nothing is in its way.
    var total = 0.0;
    var share = 0.0;
    var chosen = 0u;
    for (var i = 0u; i < hunt.lamps; i = i + 1u) {
        let ray = local_light(lamps[i], pos, normal, 1.0);
        let color = lamps[i].color.rgb;
        let power = ray.power * max(dot(normal, ray.matte), 0.0) * max(color.r, max(color.g, color.b));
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
        let gap = lamp.position.xyz - pos;
        let away = length(gap);
        // As in its shadow maps, what is this close to it casts no shadow.
        let limit = away - max(lamp.size.x, lamp.position.w * 0.01) - 0.01;
        if (lamp.size.y < 0.0 || limit <= 0.0 || is_open(pos, gap / away, limit)) {
            light = light + lamp.color.rgb
                * (ray.power * max(dot(normal, ray.matte), 0.0) / PI * total / share);
        }
    }
    return vec4<f32>(light * base * g.bounced.x + unpack_glow(t.glow) + things[hit.thing].glow, hit.away);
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
    var light = light_along(start, ray_way(i, turn.seed));
    light = vec4<f32>(min(light.rgb, vec3<f32>(5000.0)), light.w);
    if (turn.weight < 1.0) {
        // Something small and bright that hardly any ray meets would light up one probe and not the
        // next. A single ray may at most double what the probe has.
        let known = textureLoad(probe_lean, vec2<i32>(probe_square(turn.cell)), turn.grid, 0).w;
        let most = f32(RAYS) * known + 1e-3;
        light = vec4<f32>(light.rgb * min(most / max(brightness(light.rgb), 1e-9), 1.0), light.w);
    }
    found[group.x * RAYS + i] = light;
}
