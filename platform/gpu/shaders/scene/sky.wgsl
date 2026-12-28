// The light of the sky as a clear atmosphere gives it (Hillaire 2020), in tables: how much of the sun gets
// through, what light does that is scattered again and again, and what the sky looks like from the ground.
// Kilometres, and light as shares of what the sun sends to the top of the air. The three colours are those of sky.rs, and
// only become those of a screen at the end.
struct Job {
    sun: vec4<f32>,     // sine of its height, half its width, height of the eye, 1 for the second table of the sky
    air: vec4<f32>,     // how much air, dust and ozone there is, for 1 as on Earth on a clear day
    ground: vec4<f32>,  // how much of each colour the land around sends back
};
@group(0) @binding(0) var<uniform> job: Job;
@group(0) @binding(1) var smooth_edge: sampler;
@group(0) @binding(2) var through_table: texture_2d<f32>;
@group(0) @binding(3) var many_table: texture_2d<f32>;
@group(0) @binding(4) var table: texture_storage_2d<rgba16float, write>;

const PI: f32 = 3.14159265;
const LAND: f32 = 6360.0;
const SPACE: f32 = 6460.0;

struct Medium {
    air: vec3<f32>,     // light that air scatters in one kilometre
    dust: f32,
    lost: vec3<f32>,    // all that does not go on
};

fn medium(height: f32) -> Medium {
    var out: Medium;
    let h = max(height, 0.0);
    out.air = vec3<f32>(7.845e-3, 14.077e-3, 31.625e-3) * (exp(-h / 8.0) * job.air.x);
    let dust = exp(-h / 1.2) * job.air.y;
    out.dust = 3.996e-3 * dust;
    let ozone = max(0.0, 1.0 - abs(h - 25.0) / 15.0) * job.air.z;
    out.lost = out.air + 8.396e-3 * dust + vec3<f32>(2.351e-3, 1.728e-3, 0.0) * ozone;
    return out;
}

// The way from a distance `r` from the middle of the planet to a sphere around it.
fn leaves(r: f32, up: f32) -> f32 {
    return -r * up + sqrt(max(r * r * (up * up - 1.0) + SPACE * SPACE, 0.0));
}

// The same down to the land, or a negative number.
fn lands(r: f32, up: f32) -> f32 {
    let inside = r * r * (up * up - 1.0) + LAND * LAND;
    if (inside < 0.0 || up >= 0.0) {
        return -1.0;
    }
    return max(-r * up - sqrt(inside), 0.0);
}

fn into(share: vec2<f32>, size: vec2<f32>) -> vec2<f32> {
    return (0.5 + clamp(share, vec2<f32>(0.0), vec2<f32>(1.0)) * (size - 1.0)) / size;
}

// ---- What gets through --------------------------------------------------------------------------

const EDGE: f32 = 1132.0671;    // sqrt(SPACE^2 - LAND^2)

@compute @workgroup_size(8, 8, 1)
fn cs_through(@builtin(global_invocation_id) id: vec3<u32>) {
    let size = vec2<f32>(textureDimensions(table));
    let share = vec2<f32>(id.xy) / (size - 1.0);
    let rim = EDGE * share.y;
    let r = sqrt(rim * rim + LAND * LAND);
    let nearest = SPACE - r;
    let way = nearest + share.x * (rim + EDGE - nearest);
    let up = clamp((EDGE * EDGE - rim * rim - way * way) / max(2.0 * r * way, 1e-6), -1.0, 1.0);
    let steps = 48.0;
    var lost = vec3<f32>(0.0);
    for (var i = 0.5; i < steps; i = i + 1.0) {
        let t = way * i / steps;
        lost = lost + medium(sqrt(r * r + t * t + 2.0 * r * t * up) - LAND).lost;
    }
    textureStore(table, id.xy, vec4<f32>(exp(-lost * way / steps), 1.0));
}

// The share of the sun that reaches a place, `up` being the sine of its height there.
fn sunlight(r: f32, up: f32) -> vec3<f32> {
    let rim = sqrt(max(r * r - LAND * LAND, 0.0));
    let nearest = SPACE - r;
    let share = vec2<f32>((leaves(r, up) - nearest) / max(rim + EDGE - nearest, 1e-3), rim / EDGE);
    let got = textureSampleLevel(through_table, smooth_edge,
        into(share, vec2<f32>(textureDimensions(through_table))), 0.0).rgb;
    let horizon = -rim / r;
    return got * smoothstep(-job.sun.y, job.sun.y, up - horizon);
}

// ---- Scattered again and again ------------------------------------------------------------------

// Everything light does after it was scattered twice, as if it then went everywhere alike.
fn again(r: f32, sun_up: f32) -> vec3<f32> {
    let share = vec2<f32>(sun_up * 0.5 + 0.5, (r - LAND) / (SPACE - LAND));
    return textureSampleLevel(many_table, smooth_edge,
        into(share, vec2<f32>(textureDimensions(many_table))), 0.0).rgb;
}

@compute @workgroup_size(8, 8, 1)
fn cs_many(@builtin(global_invocation_id) id: vec3<u32>) {
    let size = vec2<f32>(textureDimensions(table));
    let share = vec2<f32>(id.xy) / (size - 1.0);
    let sun_up = share.x * 2.0 - 1.0;
    let sun = vec3<f32>(sqrt(max(1.0 - sun_up * sun_up, 0.0)), sun_up, 0.0);
    let r = LAND + clamp(share.y * (SPACE - LAND), 0.001, SPACE - LAND - 0.001);
    let ways = 8.0;
    let steps = 24.0;
    var light = vec3<f32>(0.0);
    var kept = vec3<f32>(0.0);
    for (var a = 0.5; a < ways; a = a + 1.0) {
        for (var b = 0.5; b < ways; b = b + 1.0) {
            let up = 1.0 - 2.0 * a / ways;
            let turn = 2.0 * PI * b / ways;
            let flat = sqrt(1.0 - up * up);
            let dir = vec3<f32>(flat * cos(turn), up, flat * sin(turn));
            let land = lands(r, up);
            let way = select(leaves(r, up), land, land >= 0.0);
            var clear = vec3<f32>(1.0);
            var start = 0.0;
            for (var i = 1.0; i <= steps; i = i + 1.0) {
                let to = way * i * i / (steps * steps);
                let at = vec3<f32>(0.0, r, 0.0) + dir * mix(start, to, 0.5);
                let far = length(at);
                let m = medium(far - LAND);
                let step = exp(-m.lost * (to - start));
                let all = (m.air + m.dust) * (1.0 - step) / m.lost * clear;
                light = light + all * sunlight(far, dot(at, sun) / far) / (4.0 * PI);
                kept = kept + all;
                clear = clear * step;
                start = to;
            }
            if (land >= 0.0) {
                let at = vec3<f32>(0.0, r, 0.0) + dir * land;
                let high = dot(at, sun) / LAND;
                light = light + clear * sunlight(LAND, high) * max(high, 0.0) * job.ground.rgb / PI;
            }
        }
    }
    let count = ways * ways;
    let sum = light / count / (1.0 - min(kept / count, vec3<f32>(0.99)));
    textureStore(table, id.xy, vec4<f32>(sum, 1.0));
}

// ---- The sky from the ground --------------------------------------------------------------------

// Across is the way around from the sun, on both sides alike. Down is the height, finest at the horizon: the
// upper half is the sky, the lower half what is below. `air.wgsl` finds its way back. There are two such tables, one
// below the other, for the sun and the moon.
const SEEN: vec2<f32> = vec2<f32>(192.0, 160.0);

@compute @workgroup_size(8, 8, 1)
fn cs_seen(@builtin(global_invocation_id) id: vec3<u32>) {
    let size = SEEN;
    let r = LAND + max(job.sun.z, 0.001);
    let half = size.y * 0.5;
    let dip = acos(LAND / r);
    let line = f32(id.y);
    var height: f32;
    if (line < half) {
        let part = 1.0 - line / (half - 1.0);
        height = part * part * (0.5 * PI + dip) - dip;
    } else {
        let part = (line - half) / (half - 1.0);
        height = -part * part * (0.5 * PI - dip) - dip;
    }
    let up = sin(height);
    let beside = f32(id.x) / (size.x - 1.0);
    let around = 1.0 - 2.0 * beside * beside;
    let flat = cos(height);
    let dir = vec3<f32>(flat * around, up, flat * sqrt(max(1.0 - around * around, 0.0)));
    let sun_up = job.sun.x;
    let sun = vec3<f32>(sqrt(max(1.0 - sun_up * sun_up, 0.0)), sun_up, 0.0);

    // From just above the horizon nothing lands, whatever rounding says.
    var land = -1.0;
    if (line >= half) {
        land = max(lands(r, up), 0.0);
    }
    let way = select(leaves(r, up), land, line >= half);
    let toward = dot(dir, sun);
    let air = 3.0 / (16.0 * PI) * (1.0 + toward * toward);
    let g = 0.8;
    let dust = 3.0 / (8.0 * PI) * (1.0 - g * g) * (1.0 + toward * toward)
        / ((2.0 + g * g) * pow(1.0 + g * g - 2.0 * g * toward, 1.5));
    let steps = 40.0;
    var light = vec3<f32>(0.0);
    var clear = vec3<f32>(1.0);
    var start = 0.0;
    for (var i = 1.0; i <= steps; i = i + 1.0) {
        let to = way * i * i / (steps * steps);
        let at = vec3<f32>(0.0, r, 0.0) + dir * mix(start, to, 0.5);
        let far = length(at);
        let m = medium(far - LAND);
        let high = dot(at, sun) / far;
        let step = exp(-m.lost * (to - start));
        let once = (m.air * air + m.dust * dust) * sunlight(far, high);
        let more = (m.air + m.dust) * again(far, high);
        light = light + (once + more) * (1.0 - step) / m.lost * clear;
        clear = clear * step;
        start = to;
    }
    if (line >= half) {
        let at = vec3<f32>(0.0, r, 0.0) + dir * land;
        let high = dot(at, sun) / LAND;
        let lit = sunlight(LAND, high) * max(high, 0.0) / PI + again(LAND, high);
        light = light + clear * lit * job.ground.rgb;
    }
    let mixed = vec3<f32>(dot(light, vec3<f32>(1.11408, -0.09559, -0.01849)),
        dot(light, vec3<f32>(-0.05021, 1.06754, -0.01733)), dot(light, vec3<f32>(-0.06928, 0.08560, 0.98368)));
    let at = id.xy + vec2<u32>(0u, u32(SEEN.y * job.sun.w));
    textureStore(table, at, vec4<f32>(max(mixed, vec3<f32>(0.0)), 1.0));
}
