// Adds the samples of this picture to those of the ones before, at the full size of the target.
//
// Each picture has one sample for each of its own pixels, in another place every time. A pixel of the
// result takes the samples around it, weighed by how near they are, and a second one keeps how much has
// added up. The way back into the last picture is that of past.wgsl. What comes from there has to lie
// within what the samples of this picture show around the pixel (Karis 2014, Salvi 2016). That is not
// asked where they have just missed something thin, or it would come and go with them. That the weights
// are those of pixels of the target and not of the picture follows the documentation of AMD FidelityFX
// Super Resolution 2.
@group(0) @binding(0) var<uniform> g: Globals;
@group(0) @binding(1) var color: texture_2d<f32>;
@group(0) @binding(2) var past: texture_2d<f32>;
@group(0) @binding(3) var history: texture_2d<f32>;
@group(0) @binding(4) var smoothly: sampler;
@group(0) @binding(5) var<storage, read> eyes: vec4<f32>;   // from eyes_adapt.wgsl
@group(0) @binding(6) var counts: texture_2d<f32>;          // how much has added up, as a share of MOST

struct Added {
    @location(0) light: vec4<f32>,
    @location(1) count: vec4<f32>,
};

var<private> dim: f32;     // one over `exposure`

// As `split(compressed(light * shown))`, but four times as much of brightness and green, and twice of red against blue.
// Each pixel of the target does this fourteen times.
fn told(light: vec3<f32>) -> vec3<f32> {
    let c = light / (dim + max(light.r, max(light.g, light.b)));
    return opposed(c);
}

fn opposed(c: vec3<f32>) -> vec3<f32> {
    let sides = c.r + c.b;
    return vec3<f32>(2.0 * c.g + sides, c.r - c.b, 2.0 * c.g - sides);
}

const EVEN: vec3<f32> = vec3<f32>(0.25, 0.5, 0.25);

// How many samples right at the pixel the history counts for at most.
const MOST: f32 = 8.0;
// The same where it moves by an eighth of a pixel or more.
const MOVING: f32 = 1.0;
// How much of its sharpness the history keeps each time it is read between pixels.
const CRISP: f32 = 0.7;
// How fast a sample counts for less with its distance, once there are others to fill the gaps.
const NARROW: f32 = 6.0;
// So many times the spread of the samples around it may the history be from their mean.
const WIDE: f32 = 0.9;

fn sample_at(p: vec2<i32>) -> vec3<f32> {
    return told(textureLoad(color, p, 0).rgb);
}

fn history_at(x: f32, y: f32) -> vec3<f32> {
    return told(textureSampleLevel(history, smoothly, vec2<f32>(x, y), 0.0).rgb);
}

// Between which brightnesses the last picture was around the pixel, from `remembered`.
var<private> was: vec2<f32>;

// Catmull-Rom in five fetches, and what has added up.
fn remembered(uv: vec2<f32>, size: vec2<f32>) -> vec4<f32> {
    let at = uv * size;
    let center = floor(at - 0.5) + 0.5;
    // With more than a half in CRISP these weights would read a little beside the place, up to a 25th of a
    // pixel, and that adds up from picture to picture. This is what they have to be asked for instead.
    let to = at - center;
    let f = to - (2.0 * CRISP - 1.0) * to * (1.0 - to) * (1.0 - 2.0 * to);
    let w0 = CRISP * f * (-1.0 + f * (2.0 - f));
    let w2 = f * (CRISP + f * (3.0 - 2.0 * CRISP + (CRISP - 2.0) * f));
    let w3 = CRISP * f * f * (f - 1.0);
    let w12 = 1.0 - w0 - w3;
    let t0 = (center - 1.0) / size;
    let t12 = (center + w2 / w12) / size;
    let t3 = (center + 2.0) / size;
    let middle = history_at(t12.x, t12.y);
    let own = w12.x * w12.y;
    let sides = vec4<f32>(w12.x * w0.y, w0.x * w12.y, w3.x * w12.y, w12.x * w3.y);
    let a = history_at(t12.x, t0.y);
    let b = history_at(t0.x, t12.y);
    let c = history_at(t3.x, t12.y);
    let d = history_at(t12.x, t3.y);
    let sum = middle * own + a * sides.x + b * sides.y + c * sides.z + d * sides.w;
    let four = vec4<f32>(a.x, b.x, c.x, d.x);
    let two = vec2<f32>(min(four.x, four.y), max(four.x, four.y));
    let more = vec2<f32>(min(four.z, four.w), max(four.z, four.w));
    was = vec2<f32>(min(two.x, more.x), max(two.y, more.y));
    return vec4<f32>(sum / (own + dot(sides, vec4<f32>(1.0))),
        textureSampleLevel(counts, smoothly, t12, 0.0).r);
}

@fragment
fn fs_upscale(in: Quad) -> Added {
    dim = 1.0 / exposure();
    let limit = vec2<i32>(textureDimensions(color)) - 1;
    let inner = vec2<f32>(limit + 1);
    let outer = vec2<f32>(textureDimensions(history));
    let grow = outer.y / inner.y;
    let place = (in.uv + g.shift.xy * vec2<f32>(0.5, -0.5)) * inner;
    let pixel = clamp(vec2<i32>(floor(place)), vec2<i32>(0), limit);
    let off = place - vec2<f32>(pixel) - 0.5;
    let found = textureLoad(past, pixel, 0).xyz;
    let holds = both_of(found.z);
    let back = in.uv - found.xy;

    var before = vec4<f32>(0.0);
    var count = 0.0;
    // What moves is read between pixels, which softens the history a little every time.
    let moves = clamp(8.0 * length(found.xy * outer), 0.0, 1.0);
    if (holds.x > 0.0 && all(abs(back - 0.5) <= vec2<f32>(0.5))) {
        before = remembered(back, outer);
        count = min(before.a * MOST, mix(MOST, MOVING, moves)) * holds.x;
    }

    // The sample here and those beside it.
    let c0 = sample_at(pixel);
    let c1 = sample_at(vec2<i32>(max(pixel.x - 1, 0), pixel.y));
    let c2 = sample_at(vec2<i32>(min(pixel.x + 1, limit.x), pixel.y));
    let c3 = sample_at(vec2<i32>(pixel.x, max(pixel.y - 1, 0)));
    let c4 = sample_at(vec2<i32>(pixel.x, min(pixel.y + 1, limit.y)));
    // Those at the corners say more about what may be here. An edge at rest would lose its smooth steps without them.
    let c5 = sample_at(clamp(pixel + vec2<i32>(-1, -1), vec2<i32>(0), limit));
    let c6 = sample_at(clamp(pixel + vec2<i32>(1, -1), vec2<i32>(0), limit));
    let c7 = sample_at(clamp(pixel + vec2<i32>(-1, 1), vec2<i32>(0), limit));
    let c8 = sample_at(clamp(pixel + vec2<i32>(1, 1), vec2<i32>(0), limit));
    let mean = (c0 + c1 + c2 + c3 + c4 + c5 + c6 + c7 + c8) / 9.0;
    let square = (c0 * c0 + c1 * c1 + c2 * c2 + c3 * c3 + c4 * c4 + c5 * c5 + c6 * c6 + c7 * c7 + c8 * c8) / 9.0;
    let spread = sqrt(max(square - mean * mean, vec3<f32>(0.0))) * WIDE;
    let low = max(min(min(min(min(c0, c1), min(c2, c3)), c4), min(min(c5, c6), min(c7, c8))), mean - spread);
    let high = min(max(max(max(max(c0, c1), max(c2, c3)), c4), max(max(c5, c6), max(c7, c8))), mean + spread);
    let within = clamp(before.rgb, low, high);
    // A sample that has met it shows it in its present light.
    // Nor does it when all that is around was brighter or darker than anything is now: then the light has
    // changed, and what is remembered would glow.
    let apart = max(was.x - high.x, low.x - was.y);
    let trust = select(holds.y, 0.0, holds.y > 0.98) * (1.0 - clamp(5.0 * apart, 0.0, 1.0));
    let kept = mix(within, before.rgb, trust);
    // What had to give way says that the rest is not worth much either.
    let gone = (1.0 - trust) * dot(abs(before.rgb - within), EVEN) / (0.3 * dot(high - low, EVEN) + 0.03);
    count = count * (1.0 - 0.5 * min(gone, 1.0));

    // The less there is to add to, the more samples have to fill the pixels between them, or a grid stays
    // of what has gone.
    let sharp = mix(3.0, max(NARROW, 3.0 * grow * grow), min(count * 0.5, 1.0));
    let far = dot(off, off);
    let share = exp2(-sharp * far);
    let beside = exp2(-sharp * (far + 1.0 + 2.0 * vec4<f32>(off.x, -off.x, off.y, -off.y)));
    let fresh = (c0 * share + c1 * beside.x + c2 * beside.y + c3 * beside.z + c4 * beside.w)
        / (share + dot(beside, vec4<f32>(1.0)));
    let more = max(share, 0.02);
    let blended = mix(kept, fresh, more / (count + more));
    var out: Added;
    out.light = vec4<f32>(stored(expanded(joined(blended * EVEN)) * dim, in.clip.xy), 1.0);
    out.count = vec4<f32>(min(count + more, MOST) / MOST);
    return out;
}
