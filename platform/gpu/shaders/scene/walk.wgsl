// Follows rays through trees of boxes, for cards that cannot do it by themselves. Goes after trace.wgsl.

// Up to four boxes, the sides of which are counted in steps from one corner, see bounce/tree.rs.
struct Quad {
    corner: vec3<f32>,
    kinds: u32,         // six bits for the step along each axis, three for each box
    low: vec3<u32>,     // a byte for each box
    boxes: u32,         // the first of the boxes in them
    high: vec3<u32>,
    held: u32,          // the first of what last ones hold
};

@group(1) @binding(1) var<storage, read> quads: array<Quad>;
@group(1) @binding(3) var<storage, read> top: array<Quad>;

const EDGE: f32 = 1e-5;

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
// Few rays ever have more than 24, and with room for all 61 fewer groups are at work at once: probes took half as
// long again.
var<workgroup> waiting: array<u32, 1536>;
var<private> rest: array<u32, 37>;
const SHORT: u32 = 24u;
const BACK: u32 = 0xffffffffu;             // from the boxes of a thing to those around things
const MORE: u32 = 5u;                      // the kind of a box with boxes in it

fn put_off(height: u32, what: u32) {
    if (height < SHORT) {
        waiting[height * 64u + lane] = what;
    } else {
        rest[height - SHORT] = what;
    }
}

fn put_off_at(height: u32) -> u32 {
    if (height < SHORT) {
        return waiting[height * 64u + lane];
    }
    return rest[height - SHORT];
}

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
                    put_off(height, insides[order[i] & 3u]);
                    height = height + 1u;
                }
                next = insides[order.x & 3u];
            }
        } else if (which == BACK) {
            // A last box around things holds a single one.
            put_off(height, BACK);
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
                // Rounding must not let a ray through between two triangles.
                if (u >= -EDGE && v >= -EDGE && u + v <= 1.0 + EDGE && away > 0.0 && away < best.away) {
                    let there = t.color >> 24u;
                    if (is_there(i, there, u, v)) {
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
            next = put_off_at(height);
            if (next == BACK) {
                if (height == 0u) {
                    return best;
                }
                which = BACK;
                o = start;
                d = dir;
                over = over_all;
                height = height - 1u;
                next = put_off_at(height);
            }
        }
        at = next;
    }
    return best;
}
