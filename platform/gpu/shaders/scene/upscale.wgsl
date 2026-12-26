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
@group(0) @binding(3) var least: texture_2d<f32>;
@group(0) @binding(4) var most: texture_2d<f32>;
@group(0) @binding(5) var history: texture_2d<f32>;
@group(0) @binding(6) var smoothly: sampler;

// How many samples right at the pixel the history counts for at most.
const MOST: f32 = 7.0;
// The same where it moves by an eighth of a pixel or more.
const MOVING: f32 = 1.3;
// How much of its sharpness the history keeps each time it is read between pixels.
const CRISP: f32 = 0.7;
// How fast the share of a sample falls to nothing at one pixel from it.
const SHARE: f32 = 2.0;

// Catmull-Rom in five fetches, and what has added up.
fn remembered(uv: vec2<f32>) -> vec4<f32> {
    let size = vec2<f32>(textureDimensions(history));
    let at = uv * size;
    let center = floor(at - 0.5) + 0.5;
    let f = at - center;
    let w0 = CRISP * f * (-1.0 + f * (2.0 - f));
    let w1 = 1.0 + f * f * (CRISP - 3.0 + (2.0 - CRISP) * f);
    let w2 = f * (CRISP + f * (3.0 - 2.0 * CRISP + (CRISP - 2.0) * f));
    let w3 = CRISP * f * f * (f - 1.0);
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

    var before = vec4<f32>(0.0);
    var count = 0.0;
    if (found.z > 0.0 && all(back >= vec2<f32>(0.0)) && all(back <= vec2<f32>(1.0))) {
        before = remembered(back);
        // What moves is read between pixels, which softens the history a little every time.
        let moves = clamp(8.0 * length(found.xy * outer), 0.0, 1.0);
        count = min(before.a * MOST, mix(MOST, MOVING, moves)) * found.z;
    }

    let low = unboxed(textureLoad(least, pixel, 0).rgb);
    let high = unboxed(textureLoad(most, pixel, 0).rgb);
    let held = split(before.rgb);
    let kept = clamp(held, low, high);
    // What had to give way says that the rest is not worth much either.
    let gone = length(held - kept) / (0.3 * length(high - low) + 0.02);
    count = count * mix(1.0, 0.1, clamp(gone, 0.0, 1.0));

    // The four samples around it. Their weights end where the next one takes over. The less there is to
    // add to, the more they have to fill the pixels between them, or a grid stays of what has gone.
    let sharp = SHARE * mix(1.0, grow * grow, clamp(count * 0.5, 0.0, 1.0));
    let corner = vec2<i32>(floor(place - 0.5));
    let f = place - 0.5 - vec2<f32>(corner);
    let near = vec4<f32>(1.0 - f * f, f * (2.0 - f));
    let weights = pow(max(vec4<f32>(near.x * near.y, near.z * near.y, near.x * near.w, near.z * near.w),
        vec4<f32>(1e-4)), vec4<f32>(sharp));
    var sum = vec3<f32>(0.0);
    for (var i = 0; i < 4; i = i + 1) {
        let p = clamp(corner + vec2<i32>(i & 1, i >> 1u), vec2<i32>(0), limit);
        sum = sum + compressed(textureLoad(color, p, 0).rgb) * weights[i];
    }
    let fresh = split(sum / dot(weights, vec4<f32>(1.0)));
    if (count <= 0.0) {
        return vec4<f32>(expanded(joined(fresh)), 1.0 / MOST);
    }

    let share = max(pow((1.0 - off.x * off.x) * (1.0 - off.y * off.y), sharp), 0.02);
    let blended = mix(kept, fresh, share / (count + share));
    return vec4<f32>(expanded(joined(blended)), min(count + share, MOST) / MOST);
}
