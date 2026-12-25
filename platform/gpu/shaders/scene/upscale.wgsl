// Adds the samples of this picture to those of the ones before, at the full size of the target.
//
// Each picture has one sample for each of its own pixels, in another place every time. A pixel of the
// result takes the samples around it, weighed by how near they are, and keeps in alpha how much has
// added up. The way back into the last picture is that of past.wgsl. What comes from there has to lie
// within what the samples of this picture show around the pixel (Karis 2014, Salvi 2016), or within what
// they have shown of late, or thin things would come and go with the samples. That the weights are those
// of pixels of the target and not of the picture follows the documentation of AMD FidelityFX Super
// Resolution 2.
@group(0) @binding(0) var<uniform> g: Globals;
@group(0) @binding(1) var color: texture_2d<f32>;
@group(0) @binding(2) var past: texture_2d<f32>;
@group(0) @binding(3) var range: texture_2d<f32>;
@group(0) @binding(4) var history: texture_2d<f32>;
@group(0) @binding(5) var smoothly: sampler;

// How many samples right at the pixel the history counts for at most.
const MOST: f32 = 12.0;
// The share of a sample falls to a tenth this far from it: one pixel.
const NARROW: f32 = 2.29;

// Catmull-Rom in five fetches, and what has added up.
fn remembered(uv: vec2<f32>) -> vec4<f32> {
    let size = vec2<f32>(textureDimensions(history));
    let at = uv * size;
    let center = floor(at - 0.5) + 0.5;
    let f = at - center;
    let w0 = f * (-0.5 + f * (1.0 - 0.5 * f));
    let w1 = 1.0 + f * f * (-2.5 + 1.5 * f);
    let w2 = f * (0.5 + f * (2.0 - 1.5 * f));
    let w3 = f * f * (-0.5 + 0.5 * f);
    let w12 = w1 + w2;
    let t0 = (center - 1.0) / size;
    let t12 = (center + w2 / w12) / size;
    let t3 = (center + 2.0) / size;
    var places = array<vec3<f32>, 5>(
        vec3<f32>(t12.x, t12.y, w12.x * w12.y),
        vec3<f32>(t12.x, t0.y, w12.x * w0.y),
        vec3<f32>(t0.x, t12.y, w0.x * w12.y),
        vec3<f32>(t3.x, t12.y, w3.x * w12.y),
        vec3<f32>(t12.x, t3.y, w12.x * w3.y),
    );
    var sum = vec4<f32>(0.0);
    var count = 0.0;
    for (var i = 0; i < 5; i = i + 1) {
        let c = textureSampleLevel(history, smoothly, places[i].xy, 0.0);
        if (i == 0) {
            count = c.a;
        }
        sum = sum + vec4<f32>(compressed(c.rgb), 1.0) * places[i].z;
    }
    return vec4<f32>(max(sum.rgb / sum.a, vec3<f32>(0.0)), count);
}

@fragment
fn fs_upscale(in: Quad) -> @location(0) vec4<f32> {
    let limit = vec2<i32>(textureDimensions(color)) - 1;
    let inner = vec2<f32>(limit + 1);
    let outer = vec2<f32>(textureDimensions(history));
    let grow = outer.y / inner.y;
    let place = (in.uv + g.shift.xy * vec2<f32>(0.5, -0.5)) * inner;
    let pixel = clamp(vec2<i32>(floor(place)), vec2<i32>(0), limit);
    let off = place - vec2<f32>(pixel) - 0.5;
    let found = textureLoad(past, pixel, 0);
    let back = in.uv - found.xy;
    let pixels = length(found.xy * outer);

    var before = vec4<f32>(0.0);
    var count = 0.0;
    if (found.z > 0.0 && all(back >= vec2<f32>(0.0)) && all(back <= vec2<f32>(1.0))) {
        before = remembered(back);
        count = before.a * MOST * found.z;
    }

    // With nothing to add to, the samples have to fill the pixels between them.
    let sharp = NARROW * mix(1.0, grow * grow, clamp(count * 0.5, 0.0, 1.0));
    var sum = vec4<f32>(0.0);
    var mean = vec3<f32>(0.0);
    var square = vec3<f32>(0.0);
    var low = vec3<f32>(1.0);
    var high = vec3<f32>(-1.0);
    for (var i = 0; i < 9; i = i + 1) {
        let step = vec2<i32>(i % 3, i / 3) - 1;
        let c = split(compressed(textureLoad(color, clamp(pixel + step, vec2<i32>(0), limit), 0).rgb));
        let gap = vec2<f32>(step) - off;
        sum = sum + vec4<f32>(c, 1.0) * exp(-sharp * dot(gap, gap));
        mean = mean + c / 9.0;
        square = square + c * c / 9.0;
        low = min(low, c);
        high = max(high, c);
    }
    let fresh = sum.xyz / max(sum.w, 1e-6);
    if (count <= 0.0) {
        return vec4<f32>(expanded(joined(fresh)), 1.0 / MOST);
    }

    let spread = sqrt(max(square - mean * mean, vec3<f32>(0.0)));
    let wide = mix(1.6, 1.0, clamp(pixels / 4.0, 0.0, 1.0));
    low = max(low, mean - spread * wide);
    high = min(high, mean + spread * wide);
    let lately = textureLoad(range, pixel, 0).rg;
    let below = max(low.x - lately.x, 0.0);
    let above = max(lately.y - high.x, 0.0);
    let room = vec3<f32>(0.0, 0.5, 0.5) * max(below, above);
    low = low - room - vec3<f32>(below, 0.0, 0.0);
    high = high + room + vec3<f32>(above, 0.0, 0.0);
    let held = split(before.rgb);
    let kept = clamp(held, low, high);
    // What had to give way says that the rest is not worth much either.
    let gone = length(held - kept) / (length(spread) + 0.02);
    count = count * mix(1.0, 0.4, clamp(gone, 0.0, 1.0));

    let share = max(exp(-NARROW * grow * grow * dot(off, off)), 0.02);
    let blended = mix(kept, fresh, share / (count + share));
    return vec4<f32>(expanded(joined(blended)), min(count + share, MOST) / MOST);
}
