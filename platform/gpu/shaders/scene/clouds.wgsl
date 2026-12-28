// Clouds with depth: noise in space that tells how dense they are (Schneider 2015), and the light of the sun and
// the sky that gets through them to the eye (Hillaire 2016). Metres. The eye is below them.
struct Job {
    layer: vec4<f32>,   // how far above the eye they begin, how high they are, how much of the noise they are,
                        // how much light a metre of cloud takes at most
    eye: vec4<f32>,     // where the eye is among them: x, z; then how far up the surface is that they shade,
                        // and how wide the picture of their shade is
    tile: vec4<u32>,    // first texel of this part of the picture
    sun: vec4<f32>,     // light of the sun up there; then how much of the sky has thin clouds of ice above all others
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
// For what the picture itself shows of them.
struct Look {
    last: mat4x4<f32>,  // from a direction to where the last picture has it, in clip space
    off: vec4<f32>,     // how far what the eye sees has moved since, for a height of one; how much a new ray counts
                        // against what was there; 1 when there is something
    turn: vec4<u32>,    // which texel of each block has its turn; texels along a block; a number that moves noise
};
@group(0) @binding(11) var<uniform> look: Look;
@group(0) @binding(12) var distances: texture_2d<f32>;
@group(0) @binding(13) var fresh: texture_2d<f32>;
@group(0) @binding(14) var history: texture_2d<f32>;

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
    if (h <= 0.0 || h >= 1.0 || job.layer.z <= 0.0) {
        return 0.0;
    }
    let weather = textureSampleLevel(shapes, tiled, vec3<f32>(at / WEATHER, 0.37), 0.0).a;
    let cover = job.layer.z;
    // Fields of clouds and gaps between them, as far as there is a choice.
    let here = clamp(cover + (weather - 0.45) * 2.4 * cover * (1.0 - cover), 0.0, 1.0);
    // Flat below and round above. The more there are, the more they join to a layer.
    let top = mix(0.35 + 0.5 * weather, 0.85, here * here);
    let p = vec3<f32>(at.x, up, at.y);
    let mass = textureSampleLevel(shapes, tiled, p / SHAPE, 0.0);
    // Where the air is damp enough lies at one height, and only by a little lower in the middle of a cloud.
    let form = smoothstep(0.0, 0.16, h + 0.1 * (mass.b - 0.5)) * (1.0 - smoothstep(0.35 * top, 1.15 * top, h));
    let least = mix(0.88, 0.18, here);
    var d = clamp(stretched(mass.r * form, least, least + 0.35), 0.0, 1.0);
    if (fine && d > 0.0 && d < 1.0) {
        let curls = textureSampleLevel(details, tiled, p / DETAIL, 0.0).rg;
        let small = textureSampleLevel(details, tiled, p / (DETAIL * 0.23) + 0.31, 0.0).rg;
        let bite = curls.r * 0.5 + curls.g * 0.25 + small.r * 0.17 + small.g * 0.08;
        // Wisps below, and above heads that swell out of each other.
        let part = mix(bite, 1.0 - bite, clamp(h * 8.0, 0.0, 1.0));
        d = clamp(stretched(d, part * 0.8, 1.0) * mix(1.2, 3.0, clamp(h * 5.0, 0.0, 1.0)), 0.0, 1.0);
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
    for (var i = 1; i <= 6; i = i + 1) {
        let to = 30.0 * f32(i * i);
        let t = mix(before, to, 0.5);
        let high = up + job.toward.y * t;
        sum = sum + dense(at + job.toward.xz * t, high, i < 4) * (to - before);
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

// Light that a cloud gives off at a distance, as it looks behind the air before it. That takes some of its light and
// adds its own, a share of what all of it would.
fn behind_air(light: vec3<f32>, clear: f32, dir: vec3<f32>, far: f32) -> vec4<f32> {
    let high = height_along(dir.y, far);
    let slope = far / max(high, 1.0);
    let whole = job.air.rgb * 8000.0 + job.dust.rgb * 1200.0;
    let before = job.air.rgb * (8000.0 * (1.0 - exp(-high / 8000.0)))
        + job.dust.rgb * (1200.0 * (1.0 - exp(-high / 1200.0)));
    let seen = exp(-before * slope);
    let share = (1.0 - seen) / max(1.0 - exp(-whole * slope), vec3<f32>(1e-4));
    return vec4<f32>(light * seen + computed(dir) * share * (1.0 - clear), clear);
}

// Metres from where the others begin to clouds of ice, which are too thin to have depth.
const ICE: f32 = 6500.0;

// What clouds of ice shine, and how much comes through. Wind draws the crystals that fall out of them into threads.
fn icy(dir: vec3<f32>) -> vec4<f32> {
    let far = rises(dir.y, job.layer.x + ICE);
    let near = 1.0 - smoothstep(60000.0, 160000.0, far);
    if (job.sun.w <= 0.0 || near <= 0.0) {
        return vec4<f32>(0.0, 0.0, 0.0, 1.0);
    }
    let at = job.eye.xy + dir.xz * far;
    // Fields of them, whose threads bend.
    let field = textureSampleLevel(shapes, tiled, vec3<f32>(at / 64000.0, 0.71), 0.0).a;
    let bend = vec2<f32>(textureSampleLevel(shapes, tiled, vec3<f32>(at / 160000.0, 0.13), 0.0).a,
        textureSampleLevel(shapes, tiled, vec3<f32>(at / 110000.0, 0.47), 0.0).a) - 0.5;
    let p = at + bend * 20000.0;
    let along = vec2<f32>(p.x * 0.88 + p.y * 0.47, p.y * 0.88 - p.x * 0.47);
    let broad = textureSampleLevel(shapes, tiled, vec3<f32>(along / vec2<f32>(39000.0, 15000.0), 0.29), 0.0).r;
    let threads = textureSampleLevel(shapes, tiled, vec3<f32>(along / vec2<f32>(52000.0, 5200.0), 0.57), 0.0).g;
    let fine = textureSampleLevel(shapes, tiled, vec3<f32>(along / vec2<f32>(31000.0, 1900.0), 0.83), 0.0).b;
    // Where there is little only threads are left, and where there is much they join to a veil.
    let least = mix(0.95, 0.15, job.sun.w);
    let mass = clamp((field * 0.7 + broad * 0.6 - least) * 1.8, 0.0, 1.0);
    let drawn = clamp((threads * 0.6 + fine * 0.4 - 0.25) * 1.6, 0.0, 1.0);
    let thick = 0.4 * mass * mix(drawn * drawn, 1.0, 0.45 * mass);
    let through = exp(-thick / max(dir.y, 0.25));
    let cosine = dot(dir, job.toward.xyz);
    let sun = thrown(cosine, 1.0) + 0.7 * thrown(cosine, 0.4);
    let light = (job.sun.rgb * sun + around()[0] * 0.6) * (1.0 - through);
    return mix(vec4<f32>(0.0, 0.0, 0.0, 1.0), behind_air(light, through, dir, far), near);
}

// What the clouds in a direction shine, and how much comes through them. `shift` is from 0 to 1, where rays begin.
fn marched(dir: vec3<f32>, shift: f32) -> vec4<f32> {
    let start = rises(dir.y, job.layer.x);
    let end = rises(dir.y, job.layer.x + job.layer.y);
    // Those that far away are behind too much air to be seen, and there is not a picture of each.
    let near = 1.0 - smoothstep(50000.0, 100000.0, start);
    if (near <= 0.0) {
        return vec4<f32>(0.0, 0.0, 0.0, 1.0);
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
        out = behind_air(light, clear, dir, far / (1.0 - clear));
    }
    out = mix(vec4<f32>(0.0, 0.0, 0.0, 1.0), out, near);
    let above = icy(dir);
    return vec4<f32>(out.rgb + above.rgb * out.a, out.a * above.a);
}

// Neighbours begin at different depths (Jimenez 2014).
fn spread(texel: vec2<u32>) -> f32 {
    return fract(52.9829189 * fract(dot(vec2<f32>(texel), vec2<f32>(0.06711056, 0.00583715))));
}

@compute @workgroup_size(8, 8, 1)
fn cs_clouds(@builtin(global_invocation_id) id: vec3<u32>) {
    let texel = id.xy + job.tile.xy;
    let dir = cloud_way((vec2<f32>(texel) + 0.5) / f32(textureDimensions(picture).x));
    textureStore(picture, texel, marched(dir, spread(texel)));
}

// ---- What the picture shows ---------------------------------------------------------------------

fn way_at(place: vec2<f32>) -> vec3<f32> {
    let ndc = place * 2.0 - 1.0;
    return normalize(g.forward.xyz + g.right.xyz * ndc.x - g.up.xyz * ndc.y);
}

// Whether the sky shows in a texel or right beside it.
fn is_open(texel: vec2<u32>) -> bool {
    let limit = vec2<i32>(textureDimensions(distances)) - 1;
    for (var i = 0; i < 9; i = i + 1) {
        let at = clamp(vec2<i32>(texel) + vec2<i32>(i % 3, i / 3) - 1, vec2<i32>(0), limit);
        if (textureLoad(distances, at, 0).r > 1e5) {
            return true;
        }
    }
    return false;
}

// A ray for one texel of each block. All of them lie side by side, which keeps the units of the GPU full.
@compute @workgroup_size(8, 8, 1)
fn cs_rays(@builtin(global_invocation_id) id: vec3<u32>) {
    let size = textureDimensions(distances);
    let texel = id.xy * look.turn.z + look.turn.xy;
    // Less than nothing says that there was no ray.
    var out = vec4<f32>(-1.0);
    if (all(texel < size) && is_open(texel)) {
        let dir = way_at((vec2<f32>(texel) + 0.5) / vec2<f32>(size));
        out = vec4<f32>(0.0, 0.0, 0.0, 1.0);
        if (dir.y > 0.0) {
            out = marched(dir, fract(spread(texel) + f32(look.turn.w) * 0.618034));
        }
    }
    textureStore(picture, id.xy, out);
}

// The last picture between texels, as sharp as it was (Catmull and Rom 1974), and nothing that none of the four
// around it has.
fn before(place: vec2<f32>) -> vec4<f32> {
    let size = vec2<f32>(textureDimensions(history));
    let at = place * size;
    let middle = floor(at - 0.5) + 0.5;
    let f = at - middle;
    let w0 = f * (-0.5 + f * (1.0 - 0.5 * f));
    let w1 = 1.0 + f * f * (-2.5 + 1.5 * f);
    let w2 = f * (0.5 + f * (2.0 - 1.5 * f));
    let w3 = f * f * (-0.5 + 0.5 * f);
    let both = w1 + w2;
    let p0 = (middle - 1.0) / size;
    let p1 = (middle + w2 / both) / size;
    let p3 = (middle + 2.0) / size;
    let sum = textureSampleLevel(history, clamped, vec2<f32>(p1.x, p0.y), 0.0) * (both.x * w0.y)
        + textureSampleLevel(history, clamped, vec2<f32>(p0.x, p1.y), 0.0) * (w0.x * both.y)
        + textureSampleLevel(history, clamped, p1, 0.0) * (both.x * both.y)
        + textureSampleLevel(history, clamped, vec2<f32>(p3.x, p1.y), 0.0) * (w3.x * both.y)
        + textureSampleLevel(history, clamped, vec2<f32>(p1.x, p3.y), 0.0) * (both.x * w3.y);
    let whole = both.x * w0.y + w0.x * both.y + both.x * both.y + w3.x * both.y + both.x * w3.y;
    var least = vec4<f32>(1e9);
    var most = vec4<f32>(-1e9);
    let limit = vec2<i32>(size) - 1;
    for (var i = 0; i < 4; i = i + 1) {
        let near = textureLoad(history, clamp(vec2<i32>(middle) + vec2<i32>(i & 1, i >> 1u), vec2<i32>(0), limit), 0);
        least = min(least, near);
        most = max(most, near);
    }
    return clamp(sum / whole, least, most);
}

// Puts new rays into what the last picture had there. Where it had nothing the picture of the whole sky serves
// until a ray comes.
@compute @workgroup_size(8, 8, 1)
fn cs_look(@builtin(global_invocation_id) id: vec3<u32>) {
    let size = textureDimensions(picture);
    if (any(id.xy >= size)) {
        return;
    }
    let dir = way_at((vec2<f32>(id.xy) + 0.5) / vec2<f32>(size));
    var out = vec4<f32>(0.0, 0.0, 0.0, 1.0);
    if (dir.y > 0.0) {
        var known = false;
        if (look.off.w > 0.0) {
            let then = vec3<f32>(dir.x + look.off.x * dir.y, dir.y, dir.z + look.off.y * dir.y);
            let clip = look.last * vec4<f32>(then, 0.0);
            let place = vec2<f32>(clip.x, -clip.y) / max(clip.w, 1e-6) * 0.5 + 0.5;
            known = clip.w > 0.0 && all(place >= vec2<f32>(0.0)) && all(place <= vec2<f32>(1.0));
            if (known) {
                out = before(place);
            }
        }
        if (!known) {
            out = clouds_along(dir);
        }
        let block = id.xy / look.turn.z;
        if (all(block * look.turn.z + look.turn.xy == id.xy)) {
            let new_one = textureLoad(fresh, block, 0);
            if (new_one.a >= 0.0) {
                out = mix(out, new_one, look.off.z);
            }
        }
    }
    textureStore(picture, id.xy, out);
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
