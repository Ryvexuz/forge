// Bounced light: probes on three grids around the eye, each three times as wide as the one before.
// Needs the globals as `g` and the sampler `clamped`. bounce/mod.rs has the same sizes.
@group(0) @binding(18) var probe_light: texture_2d_array<f32>;  // as a white surface reflects it, over `sloped`; w: 0
                                                                // for a probe that knows nothing, else 1 and how much of
                                                                // the light is that of the open sky
@group(0) @binding(19) var probe_reach: texture_2d_array<f32>;  // how far things are, and its square, in cells;
                                                                // blue: how much of what is around a direction is
                                                                // open for as far as corners count

@group(0) @binding(20) var probe_lean: texture_2d_array<f32>;   // a texel for each: how its brightness grows along
                                                                // each axis, and what that is on average; below them
                                                                // what their texels make of the whole sky, and its lean

@group(0) @binding(26) var probe_sight: texture_2d_array<f32>;  // what it sees in each direction, times w

const PROBE_CELLS = vec3<i32>(16, 8, 16);
const PROBE_GRIDS: i32 = 3;

fn is_bounced() -> bool {
    return !lacks(BOUNCE) && g.bounced.x > 0.0;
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

// How bright a probe is toward `dir` for how it leans. Its texels are far apart, and blending them would level what
// is brightest and darkest between them. So they only say how much each differs from this. keep.wgsl has the same.
fn sloped(lean: vec4<f32>, dir: vec3<f32>) -> f32 {
    return max(1.0 + dot(lean.xyz, dir) / max(lean.w, 1e-9), 0.25);
}

struct Probed {
    light: vec4<f32>,   // from around a direction, and in w how much of it probes know
    lean: vec3<f32>,    // how much brighter it is for each axis, as a share
    inside: f32,        // whether the place is among the probes at all
    sky: f32,           // how much it is the light of the open sky
    free: f32,          // how much of it comes past what is near, as corners count it
};

// Light from around `dir` that reaches a place on grid `i`, and how well the grid knows it.
// `at` is in cells from its lowest probe, and `lift` leads off the surface.
fn probe_grid(i: i32, at: vec3<f32>, face: vec3<f32>, dir: vec3<f32>, lift: vec3<f32>) -> Probed {
    let lowest = vec3<i32>(floor(g.probes[i].xyz));
    let lifted = at + lift;
    let base = clamp(floor(lifted), vec3<f32>(0.0), vec3<f32>(PROBE_CELLS - 2));
    let part = clamp(lifted - base, vec3<f32>(0.0), vec3<f32>(1.0));
    let way = unfolded(dir) * 6.0 + 1.0;
    let squares = vec2<f32>(vec2<i32>(PROBE_CELLS.x * PROBE_CELLS.y, PROBE_CELLS.z));
    var sum = vec3<f32>(0.0);
    var lean = vec4<f32>(0.0);
    var total = 0.0;
    var known = 0.0;
    var sky = 0.0;
    var free = 0.0;
    for (var k = 0; k < 8; k = k + 1) {
        let step = vec3<i32>(k & 1, (k >> 1u) & 1, k >> 2u);
        let near = select(1.0 - part, part, step == vec3<i32>(1));
        let share = near.x * near.y * near.z;
        let probe = base + vec3<f32>(step);
        let square = probe_square(lowest + vec3<i32>(probe));
        let light = textureSampleLevel(probe_light, clamped, (square * 8.0 + way) / (squares * 8.0),
            i, 0.0);
        // All texels of a probe know something or none does.
        if (light.a < 1.0) {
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
        known = known + share * open;
        if (weight < 0.2) {
            weight = weight * weight * weight * 25.0;
        }
        weight = weight * (share + 1e-4);
        let grows = textureLoad(probe_lean, vec2<i32>(square), i, 0);
        // Roots blend as evenly as the eye sees.
        sum = sum + sqrt(light.rgb * sloped(grows, dir)) * weight;
        lean = lean + weight * grows;
        // Those that do not see the place, as from outside of a hall, say nothing about its sky.
        sky = sky + weight * open * (light.a - 1.0);
        free = free + weight * textureSampleLevel(probe_reach, clamped,
            (square * 16.0 + unfolded(dir) * 14.0 + 1.0) / (squares * 16.0), i, 0.0).b;
        total = total + weight;
    }
    let root = sum / max(total, 1e-9);
    // A few that see it are enough, as others may stand in a wall or behind it.
    return Probed(vec4<f32>(root * root, min(known * known * 64.0, 1.0)), lean.xyz / max(lean.w, 1e-9), 1.0,
        sky / max(total, 1e-9), free / max(total, 1e-9));
}

// The light that probes have found around `dir`, where the whole sky gives `sky`. Their few texels blend to something a
// little else, up to a tenth under a sky with a lamp in it, and other for each way that a face looks. As far as it is the
// light of the sky that is known.
fn mended(found: Probed, dir: vec3<f32>, sky: vec3<f32>) -> vec3<f32> {
    let lean = textureLoad(probe_lean, vec2<i32>(8, PROBE_CELLS.z), 0, 0);
    if (lean.w <= 0.0 || found.sky <= 0.0) {
        return found.light.rgb;
    }
    let way = vec2<f32>(0.0, f32(PROBE_CELLS.z)) + unfolded(dir) * 6.0 + 1.0;
    let made = textureSampleLevel(probe_lean, clamped, way / vec2<f32>(textureDimensions(probe_lean)), 0, 0.0).rgb;
    let light = found.light.rgb;
    return max(light + found.sky * (sky - made * sloped(lean, dir)), 0.5 * light);
}

struct Sighted {
    light: vec4<f32>,   // what a half rough mirror shows, times how well that is known in w
    far: f32,           // how far the way is free, 1 for as far as probes can tell
};

// What is seen from a place on grid `i` in one direction, as `probe_grid`.
fn sight_grid(i: i32, at: vec3<f32>, face: vec3<f32>, dir: vec3<f32>, lift: vec3<f32>) -> Sighted {
    // Written to hold few values at a time, as this is where a surface needs the most registers.
    let lifted = at + lift;
    let base = clamp(floor(lifted), vec3<f32>(0.0), vec3<f32>(PROBE_CELLS - 2));
    let first = vec3<i32>(floor(g.probes[i].xyz)) + vec3<i32>(base);
    let part = lifted - base;
    let squares = vec2<f32>(vec2<i32>(PROBE_CELLS.x * PROBE_CELLS.y, PROBE_CELLS.z)) * 16.0;
    var sum = vec4<f32>(0.0);
    var far = 0.0;
    var total = 0.0;
    for (var k = 0; k < 8; k = k + 1) {
        let step = vec3<i32>(k & 1, (k >> 1u) & 1, k >> 2u);
        let near = clamp(select(1.0 - part, part, step == vec3<i32>(1)), vec3<f32>(0.0), vec3<f32>(1.0));
        let share = near.x * near.y * near.z;
        if (share < 0.01) {
            continue;
        }
        let square = probe_square(first + step) * 16.0 + 1.0;
        let gap = part - vec3<f32>(step);
        let away = length(gap);
        let seen = textureSampleLevel(probe_reach, clamped, (square + unfolded(gap) * 14.0) / squares, i, 0.0).rg;
        var weight = share;
        if (away > seen.x) {
            let spread = max(seen.y - seen.x * seen.x, 1e-4);
            let past = away - seen.x;
            let open = spread / (spread + past * past);
            weight = weight * max(open * open * open, 0.01);
        }
        // Where the way from the place ends is in another direction for the probe.
        let reach = textureSampleLevel(probe_reach, clamped, (square + unfolded(dir) * 14.0) / squares, i, 0.0).r;
        let end = gap + dir * max(reach - dot(gap, dir), 0.3);
        sum = sum + weight * textureSampleLevel(probe_sight, clamped, (square + unfolded(end) * 14.0) / squares, i, 0.0);
        far = far + weight * reach;
        total = total + weight;
    }
    return Sighted(sum / max(total, 1e-6), far / max(total, 1e-6));
}

// What is seen from a place in one direction. Things that are not in the picture are in this too, as large
// patches of colour.
fn sighted(pos: vec3<f32>, face: vec3<f32>, dir: vec3<f32>, view: vec3<f32>) -> Sighted {
    let lift = face * 0.2 + view * 0.15;
    var out = Sighted(vec4<f32>(0.0), 0.0);
    for (var i = 0; i < PROBE_GRIDS; i = i + 1) {
        let at = pos / g.probes[i].w - g.probes[i].xyz;
        let border = min(at, vec3<f32>(PROBE_CELLS - 1) - at);
        let inside = clamp(min(border.x, min(border.y, border.z)), 0.0, 1.0);
        if (inside <= 0.0) {
            continue;
        }
        let found = sight_grid(i, at, face, dir, lift);
        let weight = (1.0 - out.light.w) * inside;
        out.light = out.light + found.light * weight;
        out.far = out.far + smoothstep(2.3, 2.55, found.far) * weight * found.light.w;
        if (out.light.w > 0.98) {
            break;
        }
    }
    return out;
}

// The same from the finest grid that holds the place. Grids fade into the next at their borders, and the
// last one into the sky, which also lights what no probe knows.
fn probed(pos: vec3<f32>, face: vec3<f32>, dir: vec3<f32>, view: vec3<f32>) -> Probed {
    let lift = face * 0.2 + view * 0.15;
    var out = Probed(vec4<f32>(0.0), vec3<f32>(0.0), 0.0, 0.0, 0.0);
    for (var i = 0; i < PROBE_GRIDS; i = i + 1) {
        let at = pos / g.probes[i].w - g.probes[i].xyz;
        let border = min(at, vec3<f32>(PROBE_CELLS - 1) - at);
        let inside = clamp(min(border.x, min(border.y, border.z)), 0.0, 1.0);
        out.inside = max(out.inside, inside);
        if (inside <= 0.0) {
            continue;
        }
        let found = probe_grid(i, at, face, dir, lift);
        let weight = (1.0 - out.light.w) * inside * found.light.w;
        out.light = out.light + vec4<f32>(found.light.rgb, 1.0) * weight;
        out.lean = out.lean + found.lean * weight;
        out.sky = out.sky + found.sky * weight;
        out.free = out.free + found.free * weight;
        if (out.light.w > 0.99) {
            break;
        }
    }
    let share = 1.0 / max(out.light.w, 1e-6);
    return Probed(vec4<f32>(out.light.rgb * share, out.inside * smoothstep(0.0, 0.02, out.light.w)),
        out.lean * share, out.inside, out.sky * share, out.free * share);
}
