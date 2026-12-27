// Mixes what the rays of a probe have found into what it knows.
@group(0) @binding(0) var<uniform> spacings: vec4<f32>;
@group(0) @binding(1) var<storage, read> turns: array<Turn>;
@group(0) @binding(2) var<storage, read> found: array<vec4<f32>>;
@group(0) @binding(3) var<storage, read_write> light_known: array<vec2<u32>>;  // 36 for each probe, half floats
@group(0) @binding(4) var<storage, read_write> reach_known: array<u32>;        // 196 for each
@group(0) @binding(5) var light_shown: texture_storage_2d_array<rgba16float, write>;
@group(0) @binding(6) var reach_shown: texture_storage_2d_array<rgba16float, write>;
@group(0) @binding(7) var lean_shown: texture_storage_2d_array<rgba16float, write>;
@group(0) @binding(8) var<storage, read_write> sight_known: array<vec2<u32>>;  // 196 for each, half floats
@group(0) @binding(9) var sight_shown: texture_storage_2d_array<rgba16float, write>;

const CELLS = vec3<i32>(16, 8, 16);
const LIGHT_SIDE: i32 = 6;
const REACH_SIDE: i32 = 14;
// Further than any place that asks a probe, in cells.
const REACH_MOST: f32 = 2.6;

var<workgroup> ways: array<vec4<f32>, 64>;     // w: its end as `found` has it
var<workgroup> lights: array<vec4<f32>, 36>;
var<workgroup> reaches: array<vec2<f32>, 196>;
var<workgroup> colors: array<vec3<f32>, 64>;   // of what the rays have met
var<workgroup> sights: array<vec4<f32>, 196>;

fn folded(at: vec2<f32>) -> vec3<f32> {
    let e = at * 2.0 - 1.0;
    var v = vec3<f32>(e.x, 1.0 - abs(e.x) - abs(e.y), e.y);
    let t = max(-v.y, 0.0);
    v.x = v.x - select(-t, t, v.x >= 0.0);
    v.z = v.z - select(-t, t, v.z >= 0.0);
    return normalize(v);
}

// How the brightness of what a probe knows grows along each axis, and what it is on average.
fn leaning_of() -> vec4<f32> {
    var sum = vec4<f32>(0.0);
    var total = 0.0;
    for (var i = 0; i < LIGHT_SIDE * LIGHT_SIDE; i = i + 1) {
        let p = vec2<i32>(i % LIGHT_SIDE, i / LIGHT_SIDE);
        let dir = folded((vec2<f32>(p) + 0.5) / f32(LIGHT_SIDE));
        // Texels at the corners of the octahedron cover more directions than those between them.
        let size = abs(dir.x) + abs(dir.y) + abs(dir.z);
        let share = size * size * size;
        let bright = dot(lights[i].rgb, vec3<f32>(0.2126, 0.7152, 0.0722)) * share;
        sum = sum + bright * vec4<f32>(3.0 * dir, 1.0);
        total = total + share;
    }
    return sum / total;
}

// The texel that a texel of the border repeats, so that blending goes on over the fold.
fn inner(at: vec2<i32>, side: i32) -> vec2<i32> {
    var p = at - 1;
    if (p.x < 0 || p.x >= side) {
        p = vec2<i32>(clamp(p.x, 0, side - 1), side - 1 - p.y);
    }
    if (p.y < 0 || p.y >= side) {
        p = vec2<i32>(side - 1 - p.x, clamp(p.y, 0, side - 1));
    }
    return clamp(p, vec2<i32>(0), vec2<i32>(side - 1));
}

@compute @workgroup_size(16, 16)
fn cs_keep(@builtin(workgroup_id) group: vec3<u32>, @builtin(local_invocation_id) id: vec3<u32>,
    @builtin(local_invocation_index) index: u32) {
    let turn = turns[group.x];
    let slot = turn.cell & (CELLS - 1);
    let square = vec2<i32>(slot.y * CELLS.x + slot.x, slot.z);
    let probe = u32((turn.grid * CELLS.z + square.y) * CELLS.x * CELLS.y + square.x);
    if (index < RAYS) {
        let end = found[group.x * RAYS + index];
        ways[index] = vec4<f32>(ray_way(index, turn.seed), end.w);
        colors[index] = end.rgb;
    }
    workgroupBarrier();

    let at = vec2<i32>(id.xy);
    let p = at - 1;
    let forgets = turn.weight <= 0.0;
    let first = turn.weight >= 1.0;
    if (all(p >= vec2<i32>(0)) && all(p < vec2<i32>(LIGHT_SIDE))) {
        let place = p.y * LIGHT_SIDE + p.x;
        let dir = folded((vec2<f32>(p) + 0.5) / f32(LIGHT_SIDE));
        var sum = vec3<f32>(0.0);
        var total = 0.0;
        var inside = 0.0;
        for (var i = 0u; i < RAYS; i = i + 1u) {
            if (ways[i].w < 0.0) {
                inside = inside + 1.0;
                continue;
            }
            let weight = dot(dir, ways[i].xyz);
            if (weight > 0.0) {
                sum = sum + found[group.x * RAYS + i].rgb * weight;
                total = total + weight;
            }
        }
        let known = light_known[probe * 36u + u32(place)];
        var light = vec4<f32>(unpack2x16float(known.x), unpack2x16float(known.y));
        if (forgets) {
            light = vec4<f32>(0.0);
        } else if (inside > 0.25 * f32(RAYS) || total <= 0.0) {
            // It stands in something, and what it sees there is of no use.
            light = vec4<f32>(select(light.rgb, vec3<f32>(0.0), first), 0.0);
        } else if (first || light.a <= 0.0) {
            light = vec4<f32>(sum / total, 1.0);
        } else {
            light = vec4<f32>(mix(light.rgb, sum / total, turn.weight), 1.0);
        }
        lights[place] = light;
        light_known[probe * 36u + u32(place)] = vec2<u32>(pack2x16float(light.xy), pack2x16float(light.zw));
    }
    if (all(p >= vec2<i32>(0)) && all(p < vec2<i32>(REACH_SIDE))) {
        let place = p.y * REACH_SIDE + p.x;
        let dir = folded((vec2<f32>(p) + 0.5) / f32(REACH_SIDE));
        var sum = vec2<f32>(0.0);
        var total = 0.0;
        // Red, green and blue of what is seen there, and how many rays have seen it.
        var seen = vec4<f32>(0.0);
        for (var i = 0u; i < RAYS; i = i + 1u) {
            let cosine = dot(dir, ways[i].xyz);
            if (cosine > 0.7) {
                let end = ways[i].w * select(1.0, -0.2, ways[i].w < 0.0);
                let away = min(end / spacings[turn.grid], REACH_MOST);
                let weight = pow(cosine, 50.0);
                sum = sum + vec2<f32>(away, away * away) * weight;
                total = total + weight;
                if (ways[i].w >= 0.0) {
                    seen = seen + vec4<f32>(colors[i], 1.0) * pow(cosine, 120.0);
                }
            }
        }
        var reach = unpack2x16float(reach_known[probe * 196u + u32(place)]);
        if (forgets) {
            reach = vec2<f32>(0.0);
        } else if (total > 1e-6) {
            reach = select(mix(reach, sum / total, turn.weight), sum / total, first);
        } else if (first) {
            reach = vec2<f32>(REACH_MOST, REACH_MOST * REACH_MOST);
        }
        reaches[place] = reach;
        reach_known[probe * 196u + u32(place)] = pack2x16float(reach);
        // Only every other time a ray goes this way at all, so each counts as much as it is worth.
        let sight = sight_known[probe * 196u + u32(place)];
        let before = vec4<f32>(unpack2x16float(sight.x), unpack2x16float(sight.y));
        let old = select(before.a * (1.0 - turn.weight), 0.0, first || forgets);
        let count = old + seen.a * turn.weight;
        var now = vec4<f32>(0.0);
        if (count > 1e-4 && !forgets) {
            now = vec4<f32>((before.rgb * old + seen.rgb * turn.weight) / count, count);
        }
        sights[place] = now;
        sight_known[probe * 196u + u32(place)] = vec2<u32>(pack2x16float(now.rg), pack2x16float(now.ba));
    }
    workgroupBarrier();

    if (index == 0u) {
        textureStore(lean_shown, square, turn.grid, leaning_of());
    }
    if (all(at < vec2<i32>(LIGHT_SIDE + 2))) {
        let inside = inner(at, LIGHT_SIDE);
        textureStore(light_shown, square * (LIGHT_SIDE + 2) + at, turn.grid,
            lights[inside.y * LIGHT_SIDE + inside.x]);
    }
    let inside = inner(at, REACH_SIDE);
    let texel = square * (REACH_SIDE + 2) + at;
    textureStore(reach_shown, texel, turn.grid, vec4<f32>(reaches[inside.y * REACH_SIDE + inside.x], 0.0, 0.0));
    // How well it knows the light tells how well it knows this.
    let sight = sights[inside.y * REACH_SIDE + inside.x];
    textureStore(sight_shown, texel, turn.grid, vec4<f32>(sight.rgb, 1.0) * smoothstep(0.0, 0.02, sight.a));
}
