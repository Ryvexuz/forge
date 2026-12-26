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

struct Thing {
    rows: array<vec4<f32>, 3>,  // start the world to the thing
    tint: vec3<f32>,
    nodes: u32,
    glow: vec3<f32>,
    triangles: u32,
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

// Goes on in the triangles of one thing. `any` stops at the first of them.
fn into_thing(which: u32, start: vec3<f32>, dir: vec3<f32>, any: bool, best: ptr<function, Hit>) {
    let base = things[which].nodes;
    let own = things[which].triangles;
    let origin = vec4<f32>(start, 1.0);
    let o = vec3<f32>(dot(things[which].rows[0], origin), dot(things[which].rows[1], origin),
        dot(things[which].rows[2], origin));
    let d = vec3<f32>(dot(things[which].rows[0].xyz, dir), dot(things[which].rows[1].xyz, dir),
        dot(things[which].rows[2].xyz, dir));
    let over = turned_over(d);
    var stack: array<u32, 31>;
    var height = 0u;
    var at = 0u;
    loop {
        let node = nodes[base + at];
        if (node.count > 0u) {
            for (var i = node.first; i < node.first + node.count; i = i + 1u) {
                let t = triangles[own + i];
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
                if (u >= 0.0 && v >= 0.0 && u + v <= 1.0 && away > 0.0 && away < (*best).away) {
                    let there = t.color >> 24u;
                    if (there == 255u || chance() * 255.0 < f32(there)) {
                        *best = Hit(away, which, own + i);
                        if (any) {
                            return;
                        }
                    }
                }
            }
        } else {
            let a = box_at(nodes[base + node.first], o, over, (*best).away);
            let b = box_at(nodes[base + node.first + 1u], o, over, (*best).away);
            if (min(a, b) < NEVER) {
                let second = b < a;
                at = node.first + select(0u, 1u, second);
                if (max(a, b) < NEVER && height < 31u) {
                    stack[height] = node.first + select(1u, 0u, second);
                    height = height + 1u;
                }
                continue;
            }
        }
        if (height == 0u) {
            return;
        }
        height = height - 1u;
        at = stack[height];
    }
}

fn nearest(start: vec3<f32>, dir: vec3<f32>, limit: f32, any: bool) -> Hit {
    var best = Hit(limit, 0u, 0xffffffffu);
    if (hunt.things == 0u) {
        return best;
    }
    let over = turned_over(dir);
    var stack: array<u32, 31>;
    var height = 0u;
    var at = 0u;
    if (box_at(top[0], start, over, limit) >= NEVER) {
        return best;
    }
    loop {
        let node = top[at];
        if (node.count > 0u) {
            for (var i = node.first; i < node.first + node.count; i = i + 1u) {
                into_thing(i, start, dir, any, &best);
                if (any && best.triangle != 0xffffffffu) {
                    return best;
                }
            }
        } else {
            let a = box_at(top[node.first], start, over, best.away);
            let b = box_at(top[node.first + 1u], start, over, best.away);
            if (min(a, b) < NEVER) {
                let second = b < a;
                at = node.first + select(0u, 1u, second);
                if (max(a, b) < NEVER && height < 31u) {
                    stack[height] = node.first + select(1u, 0u, second);
                    height = height + 1u;
                }
                continue;
            }
        }
        if (height == 0u) {
            return best;
        }
        height = height - 1u;
        at = stack[height];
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
