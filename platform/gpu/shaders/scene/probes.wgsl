// Bounced light: probes on three grids around the eye, each three times as wide as the one before.
// Needs the globals as `g` and the sampler `clamped`. bounce/mod.rs has the same sizes.
@group(0) @binding(18) var probe_light: texture_2d_array<f32>;  // as a white surface reflects it; w: 1 for a probe
                                                                // that knows its surroundings
@group(0) @binding(19) var probe_reach: texture_2d_array<f32>;  // how far things are, and its square, in cells

const PROBE_CELLS = vec3<i32>(16, 8, 16);
const PROBE_GRIDS: i32 = 3;

fn is_bounced() -> bool {
    return g.bounced.x > 0.0;
}

// A direction on a square, from 0 to 1.
fn unfolded(dir: vec3<f32>) -> vec2<f32> {
    let e = dir / max(abs(dir.x) + abs(dir.y) + abs(dir.z), 1e-9);
    let turned = (1.0 - abs(e.zx)) * select(vec2<f32>(-1.0), vec2<f32>(1.0), e.xz >= vec2<f32>(0.0));
    return select(e.xz, turned, e.y < 0.0) * 0.5 + 0.5;
}

// The square of a probe among the others of its grid.
fn probe_square(cell: vec3<i32>) -> vec2<f32> {
    let slot = cell & (PROBE_CELLS - 1);
    return vec2<f32>(f32(slot.y * PROBE_CELLS.x + slot.x), f32(slot.z));
}

// Light from around `dir` that reaches a place on grid `i`, and in w how well the grid knows it.
// `at` is in cells from its lowest probe, and `lift` leads off the surface.
fn probe_grid(i: i32, at: vec3<f32>, face: vec3<f32>, dir: vec3<f32>, lift: vec3<f32>) -> vec4<f32> {
    let lowest = vec3<i32>(floor(g.probes[i].xyz));
    let lifted = at + lift;
    let base = clamp(floor(lifted), vec3<f32>(0.0), vec3<f32>(PROBE_CELLS - 2));
    let part = clamp(lifted - base, vec3<f32>(0.0), vec3<f32>(1.0));
    let way = unfolded(dir) * 6.0 + 1.0;
    let squares = vec2<f32>(vec2<i32>(PROBE_CELLS.x * PROBE_CELLS.y, PROBE_CELLS.z));
    var sum = vec3<f32>(0.0);
    var total = 0.0;
    var known = 0.0;
    for (var k = 0; k < 8; k = k + 1) {
        let step = vec3<i32>(k & 1, (k >> 1u) & 1, k >> 2u);
        let near = select(1.0 - part, part, step == vec3<i32>(1));
        let share = near.x * near.y * near.z;
        let probe = base + vec3<f32>(step);
        let square = probe_square(lowest + vec3<i32>(probe));
        let light = textureSampleLevel(probe_light, clamped, (square * 8.0 + way) / (squares * 8.0),
            i, 0.0);
        if (light.a <= 0.0) {
            continue;
        }
        // Probes behind the surface count less.
        let toward = dot(normalize(probe - at + face * 1e-3), face) * 0.5 + 0.5;
        var weight = toward * toward + 0.2;
        // And those that something hides hardly at all.
        let gap = lifted - probe;
        let away = length(gap);
        let seen = textureSampleLevel(probe_reach, clamped,
            (square * 16.0 + unfolded(gap) * 14.0 + 1.0) / (squares * 16.0), i, 0.0).rg;
        var open = 1.0;
        if (away > seen.x) {
            let spread = max(seen.y - seen.x * seen.x, 1e-4);
            let past = away - seen.x;
            open = spread / (spread + past * past);
            open = open * open * open;
        }
        weight = weight * max(open, 0.03);
        known = known + share * light.a * open;
        if (weight < 0.2) {
            weight = weight * weight * weight * 25.0;
        }
        weight = weight * (share + 1e-4) * light.a;
        // Roots blend as evenly as the eye sees.
        sum = sum + sqrt(light.rgb) * weight;
        total = total + weight;
    }
    let root = sum / max(total, 1e-9);
    // A few that see it are enough, as others may stand in a wall or behind it.
    return vec4<f32>(root * root, min(known * known * 64.0, 1.0));
}

// The same from the finest grid that holds the place. Grids fade into the next at their borders, and the
// last one into the sky, which also lights what no probe knows.
fn probed(pos: vec3<f32>, face: vec3<f32>, dir: vec3<f32>, view: vec3<f32>) -> vec4<f32> {
    let lift = face * 0.2 + view * 0.15;
    var out = vec4<f32>(0.0);
    var inside = 0.0;
    for (var i = 0; i < PROBE_GRIDS; i = i + 1) {
        let at = pos / g.probes[i].w - g.probes[i].xyz;
        let border = min(at, vec3<f32>(PROBE_CELLS - 1) - at);
        inside = clamp(min(border.x, min(border.y, border.z)), 0.0, 1.0);
        if (inside <= 0.0) {
            continue;
        }
        let light = probe_grid(i, at, face, dir, lift);
        let weight = (1.0 - out.w) * inside * light.w;
        out = out + vec4<f32>(light.rgb, 1.0) * weight;
        if (out.w > 0.99) {
            break;
        }
    }
    return vec4<f32>(out.rgb / max(out.w, 1e-6), inside * smoothstep(0.0, 0.02, out.w));
}
