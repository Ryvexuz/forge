// Clouds with depth: noise in space that tells how dense they are (Schneider 2015), and the light of the sun and
// the sky that gets through them to the eye (Hillaire 2016). Metres. The eye is below them.
struct Job {
    layer: vec4<f32>,   // how far above the eye they begin, how high they are, how much of the noise they are,
                        // how much light a metre of cloud takes at most
    eye: vec4<f32>,     // where the eye is among them: x, z; then how far up the surface is that they shade,
                        // and how wide the picture of their shade is
    tile: vec4<u32>,    // first texel of this part of the picture
    sun: vec4<f32>,     // light of the sun up there
    air: vec4<f32>,     // light that a metre of air takes at the eye
    dust: vec4<f32>,    // the same for dust; then the share of the sun that comes down between clouds
    toward: vec4<f32>,  // the sun
};
@group(0) @binding(0) var<uniform> g: Globals;
@group(0) @binding(1) var tiled: sampler;
@group(0) @binding(2) var panorama: texture_2d<f32>;
@group(0) @binding(3) var<uniform> job: Job;
@group(0) @binding(4) var shapes: texture_3d<f32>;
@group(0) @binding(5) var details: texture_3d<f32>;
@group(0) @binding(6) var picture: texture_storage_2d<rgba16float, write>;
@group(0) @binding(7) var space: texture_storage_3d<rgba8unorm, write>;
// Only for `cloud_map.wgsl`.
@group(0) @binding(8) var clamped: sampler;
@group(0) @binding(9) var cloud_maps: texture_2d_array<f32>;
@group(0) @binding(10) var cloud_shade: texture_2d_array<f32>;

const PI: f32 = 3.14159265;
const PLANET: f32 = 6360000.0;

// ---- Noise --------------------------------------------------------------------------------------

// Jarzynski and Olano 2020.
fn chance(cell: vec3<i32>, period: i32) -> vec3<f32> {
    let c = ((cell % period) + period) % period;
    var v = vec3<u32>(c + period * 131) * 1664525u + 1013904223u;
    v.x = v.x + v.y * v.z;
    v.y = v.y + v.z * v.x;
    v.z = v.z + v.x * v.y;
    v = v ^ (v >> vec3<u32>(16u));
    v.x = v.x + v.y * v.z;
    v.y = v.y + v.z * v.x;
    v.z = v.z + v.x * v.y;
    return vec3<f32>(v) / 4294967296.0;
}

// One at points that are spread by chance, less away from them.
fn lumps(at: vec3<f32>, period: i32) -> f32 {
    let p = at * f32(period);
    let cell = vec3<i32>(floor(p));
    let f = p - floor(p);
    var least = 1.0;
    for (var i = 0; i < 27; i = i + 1) {
        let step = vec3<i32>(i % 3, i / 3 % 3, i / 9) - 1;
        let off = vec3<f32>(step) + chance(cell + step, period) - f;
        least = min(least, dot(off, off));
    }
    return 1.0 - sqrt(least);
}

fn waves(at: vec3<f32>, period: i32) -> f32 {
    let p = at * f32(period);
    let cell = vec3<i32>(floor(p));
    let f = p - floor(p);
    let s = f * f * f * (f * (f * 6.0 - 15.0) + 10.0);
    var sum = 0.0;
    for (var i = 0; i < 8; i = i + 1) {
        let step = vec3<i32>(i & 1, (i >> 1u) & 1, i >> 2u);
        let slope = chance(cell + step, period) * 2.0 - 1.0;
        let near = select(1.0 - s, s, step == vec3<i32>(1));
        sum = sum + near.x * near.y * near.z * dot(slope, f - vec3<f32>(step));
    }
    return sum;
}

fn lumps_of_all_sizes(at: vec3<f32>, period: i32) -> f32 {
    return lumps(at, period) * 0.625 + lumps(at, period * 2) * 0.25 + lumps(at, period * 4) * 0.125;
}

fn stretched(v: f32, low: f32, high: f32) -> f32 {
    return (v - low) / (high - low);
}

@compute @workgroup_size(4, 4, 4)
fn cs_shapes(@builtin(global_invocation_id) id: vec3<u32>) {
    let at = (vec3<f32>(id) + 0.5) / vec3<f32>(textureDimensions(space));
    var wave = 0.0;
    var size = 0.6;
    for (var period = 4; period < 32; period = period * 2) {
        wave = wave + waves(at, period) * size;
        size = size * 0.5;
    }
    let round = lumps_of_all_sizes(at, 4);
    // Waves that end in lumps.
    let mass = clamp(stretched(0.5 + wave, round - 1.0, 1.0), 0.0, 1.0);
    textureStore(space, id, vec4<f32>(mass, round, lumps_of_all_sizes(at, 8), lumps_of_all_sizes(at, 2)));
}

@compute @workgroup_size(4, 4, 4)
fn cs_details(@builtin(global_invocation_id) id: vec3<u32>) {
    let at = (vec3<f32>(id) + 0.5) / vec3<f32>(textureDimensions(space));
    textureStore(space, id, vec4<f32>(lumps_of_all_sizes(at, 3), lumps_of_all_sizes(at, 6), 0.0, 1.0));
}

// ---- Clouds -------------------------------------------------------------------------------------

// Metres after which the noise repeats. The weather has another period, so that the whole does not.
const SHAPE: f32 = 7300.0;
const DETAIL: f32 = 900.0;
const WEATHER: f32 = 41000.0;

// How dense they are at a place, from 0 to 1. `up` is metres above the eye.
fn dense(at: vec2<f32>, up: f32, fine: bool) -> f32 {
    let h = (up - job.layer.x) / job.layer.y;
    if (h <= 0.0 || h >= 1.0) {
        return 0.0;
    }
    let weather = textureSampleLevel(shapes, tiled, vec3<f32>(at / WEATHER, 0.37), 0.0).a;
    let cover = job.layer.z;
    // Fields of clouds and gaps between them, as far as there is a choice.
    let here = clamp(cover + (weather - 0.45) * 2.4 * cover * (1.0 - cover), 0.0, 1.0);
    // Flat below and round above. The more there are, the more they join to a layer.
    let top = mix(0.35 + 0.5 * weather, 0.85, here * here);
    let form = smoothstep(0.0, 0.05, h) * (1.0 - smoothstep(0.35 * top, 1.15 * top, h));
    let p = vec3<f32>(at.x, up, at.y);
    let mass = textureSampleLevel(shapes, tiled, p / SHAPE, 0.0);
    let least = mix(0.88, 0.18, here);
    var d = clamp(stretched(mass.r * form, least, least + 0.35), 0.0, 1.0);
    if (fine && d > 0.0 && d < 1.0) {
        let curls = textureSampleLevel(details, tiled, p / DETAIL, 0.0).rg;
        let bite = curls.r * 0.65 + curls.g * 0.35;
        // Wisps below and lumps above.
        let part = mix(1.0 - bite, bite, clamp(h * 6.0, 0.0, 1.0));
        d = clamp(stretched(d, part * 0.6, 1.0) * 3.0, 0.0, 1.0);
    }
    return d;
}

// Distance to where a ray gets as high above the eye as this, over a round planet.
fn rises(up: f32, high: f32) -> f32 {
    let b = PLANET * up;
    let c = high * (2.0 * PLANET + high);
    return c / (b + sqrt(b * b + c));
}

fn height_along(up: f32, t: f32) -> f32 {
    return t * up + t * t * (1.0 - up * up) / (2.0 * PLANET);
}

fn lobe(g_: f32, cosine: f32) -> f32 {
    let d = 1.0 + g_ * g_ - 2.0 * g_ * cosine;
    return (1.0 - g_ * g_) / (4.0 * PI * d * sqrt(d));
}

// How much of a light droplets throw on at an angle. `soft` is 1 for light that comes straight from it and less
// the more often it was thrown before.
fn thrown(cosine: f32, soft: f32) -> f32 {
    return mix(lobe(-0.25 * soft, cosine), lobe(0.8 * soft, cosine), 0.7);
}

// How much cloud there is between a place and the sun, as an exponent.
fn shaded_by(at: vec2<f32>, up: f32) -> f32 {
    var sum = 0.0;
    var before = 0.0;
    for (var i = 1; i <= 5; i = i + 1) {
        let to = 60.0 * f32(i * i);
        let t = mix(before, to, 0.5);
        let high = up + job.toward.y * t;
        sum = sum + dense(at + job.toward.xz * t, high, i < 2) * (to - before);
        before = to;
    }
    return sum * job.layer.w;
}

// Light of the sky from above and of the land from below.
fn around() -> array<vec3<f32>, 2> {
    var sky = vec3<f32>(0.0);
    for (var i = 0; i < 6; i = i + 1) {
        let turn = f32(i) * PI / 3.0;
        sky = sky + computed(vec3<f32>(cos(turn) * 0.8, 0.6, sin(turn) * 0.8)) / 6.0;
    }
    let land = (g.sun_color.rgb * (max(job.toward.y, 0.0) * job.dust.w / PI) + sky) * g.below.rgb;
    return array<vec3<f32>, 2>(sky, land);
}

@compute @workgroup_size(8, 8, 1)
fn cs_clouds(@builtin(global_invocation_id) id: vec3<u32>) {
    let texel = id.xy + job.tile.xy;
    let dir = cloud_way((vec2<f32>(texel) + 0.5) / f32(textureDimensions(picture).x));
    let start = rises(dir.y, job.layer.x);
    let end = rises(dir.y, job.layer.x + job.layer.y);
    // Those that far away are behind too much air to be seen, and there is not a picture of each.
    let near = 1.0 - smoothstep(50000.0, 100000.0, start);
    if (near <= 0.0) {
        textureStore(picture, texel, vec4<f32>(0.0, 0.0, 0.0, 1.0));
        return;
    }
    let long = min(end - start, 20000.0);
    // Long steps through the open, and short ones where there is something.
    let wide = clamp(long / 40.0, 36.0, 200.0);
    let fine = wide * 0.3;
    let cosine = dot(dir, job.toward.xyz);
    let lights = around();
    var light = vec3<f32>(0.0);
    var clear = 1.0;
    var far = 0.0;
    // Neighbours begin at different depths (Jimenez 2014).
    let shift = fract(52.9829189 * fract(dot(vec2<f32>(texel), vec2<f32>(0.06711056, 0.00583715))));
    var t = start + wide * shift;
    var step = wide;
    var empty = 0;
    // How much is before the sun changes little from one short step to the next, and shows less further in.
    var deep = 0.0;
    var since = 2;
    for (var i = 0; i < 120 && t < start + long; i = i + 1) {
        let at = job.eye.xy + dir.xz * t;
        let up = height_along(dir.y, t);
        var d = dense(at, up, false);
        if (d > 0.0 && step == wide) {
            // It began somewhere on the way here. Where exactly keeps the dots of the lattice out of it.
            var open = max(t - wide, start);
            for (var k = 0; k < 4; k = k + 1) {
                let half = mix(open, t, 0.5);
                if (dense(job.eye.xy + dir.xz * half, height_along(dir.y, half), false) > 0.0) {
                    t = half;
                } else {
                    open = half;
                }
            }
            step = fine;
            empty = 0;
            since = 2;
            continue;
        }
        if (d > 0.0) {
            d = dense(at, up, true);
        }
        empty = select(empty + 1, 0, d > 0.0);
        if (empty > 3) {
            step = wide;
        }
        if (d > 0.0) {
            if (since > 1 || clear > 0.4) {
                deep = shaded_by(at, up);
                since = 0;
            }
            since = since + 1;
            // Light that was thrown on once, and a few times, which gets further and spreads more evenly
            // (Wrenninge et al. 2013).
            var sun = thrown(cosine, 1.0) * exp(-deep) + 0.7 * thrown(cosine, 0.4) * exp(-0.4 * deep);
            // Light that was thrown on many times comes from all sides. It gets thinner with depth as it does
            // in a layer that takes none (Bohren 1987), for droplets that throw 85 % of it forward. Out of thin
            // parts most of it leaves before that.
            sun = sun + 0.5 / PI * sqrt(d) / (1.0 + 0.11 * deep);
            let h = clamp((up - job.layer.x) / job.layer.y, 0.0, 1.0);
            let even = lights[0] * (0.12 + 0.5 * h) + lights[1] * (0.35 * (1.0 - h));
            let through = exp(-d * job.layer.w * step);
            light = light + (job.sun.rgb * sun + even) * (clear * (1.0 - through));
            far = far + t * clear * (1.0 - through);
            clear = clear * through;
            if (clear < 0.02) {
                clear = 0.0;
                break;
            }
        }
        t = t + step;
    }
    var out = vec4<f32>(0.0, 0.0, 0.0, 1.0);
    if (clear < 1.0) {
        // The air before them takes some of their light and adds its own, a share of what all of it would.
        let mean = far / (1.0 - clear);
        let slope = mean / max(height_along(dir.y, mean), 1.0);
        let high = height_along(dir.y, mean);
        let whole = job.air.rgb * 8000.0 + job.dust.rgb * 1200.0;
        let before = job.air.rgb * (8000.0 * (1.0 - exp(-high / 8000.0)))
            + job.dust.rgb * (1200.0 * (1.0 - exp(-high / 1200.0)));
        let seen = exp(-before * slope);
        let share = (1.0 - seen) / max(1.0 - exp(-whole * slope), vec3<f32>(1e-4));
        out = vec4<f32>(light * seen + computed(dir) * share * (1.0 - clear), clear);
    }
    textureStore(picture, texel, mix(vec4<f32>(0.0, 0.0, 0.0, 1.0), out, near));
}

// How much of the sun gets through to a level below them.
@compute @workgroup_size(8, 8, 1)
fn cs_shade(@builtin(global_invocation_id) id: vec3<u32>) {
    let side = f32(textureDimensions(picture).x);
    let texel = id.xy + job.tile.xy;
    let at = job.eye.xy + ((vec2<f32>(texel) + 0.5) / side - 0.5) * job.eye.w;
    // Along a sun that is hardly up the way would be endless.
    let up = max(job.toward.y, 0.06);
    let steps = 24;
    let step = job.layer.y / f32(steps);
    var sum = 0.0;
    for (var i = 0; i < steps; i = i + 1) {
        let high = job.layer.x + (f32(i) + 0.5) * step;
        sum = sum + dense(at + job.toward.xz * ((high - job.eye.z) / up), high, true);
    }
    let left = exp(-sum * step / up * job.layer.w);
    textureStore(picture, texel, vec4<f32>(left, left, left, 1.0));
}
