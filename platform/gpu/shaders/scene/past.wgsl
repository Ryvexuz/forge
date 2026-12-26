// Finds for each pixel where it was in the last picture, and how much of what had added up there still
// holds. upscale.wgsl puts the two together.
@group(0) @binding(0) var<uniform> g: Globals;
@group(0) @binding(1) var depth: texture_depth_2d;
@group(0) @binding(2) var color: texture_2d<f32>;
@group(0) @binding(3) var movers: texture_2d<f32>;      // from moved.wgsl, or a single texel
@group(0) @binding(4) var solid: texture_2d<f32>;       // `color` without glass and particles, the same
@group(0) @binding(5) var broad: texture_2d<f32>;       // brightness of blocks of eight by eight pixels
@group(0) @binding(6) var was: texture_2d<f32>;         // what this pass has found last time
@group(0) @binding(7) var was_range: texture_2d<f32>;
@group(0) @binding(8) var was_broad: texture_2d<f32>;
@group(0) @binding(9) var smoothly: sampler;

const FAR: f32 = 65000.0;
// So many times the spread of the samples around it may the history be from their mean.
const WIDE: f32 = 1.6;

fn brightness(c: vec3<f32>) -> f32 {
    return split(compressed(c)).x;
}

@fragment
fn fs_broad(in: Quad) -> @location(0) vec4<f32> {
    let texel = 1.0 / vec2<f32>(textureDimensions(color));
    let corner = floor(in.clip.xy) * 8.0;
    var sum = 0.0;
    for (var i = 0; i < 16; i = i + 1) {
        let at = corner + vec2<f32>(f32(i & 3), f32(i >> 2u)) * 2.0 + 1.0;
        sum = sum + brightness(textureSampleLevel(color, smoothly, at * texel, 0.0).rgb);
    }
    return vec4<f32>(sum / 16.0, 0.0, 0.0, 1.0);
}

struct Past {
    // How far it has come across the picture, how much of the history holds, and how far away it is.
    @location(0) way: vec4<f32>,
    // How much darker and brighter than both of its sides a thin thing here has been of late.
    @location(1) range: vec4<f32>,
    // The corners of the box of colours that the history has to lie in, for upscale.wgsl.
    @location(2) low: vec4<f32>,
    @location(3) high: vec4<f32>,
};

// The farthest that was around a place of the last picture.
fn farthest_around(at: vec2<f32>) -> f32 {
    let some = textureGather(3, was, smoothly, at);
    return max(max(some.x, some.y), max(some.z, some.w));
}

@fragment
fn fs_past(in: Quad) -> Past {
    let pixel = vec2<i32>(in.clip.xy);
    let limit = vec2<i32>(textureDimensions(depth)) - 1;
    // The nearest thing around decides for all, so that the smooth edge of what moves goes with it.
    var at = pixel;
    var near = -1.0;
    var low = vec3<f32>(1.0);
    var high = vec3<f32>(-1.0);
    var mean = vec3<f32>(0.0);
    var square = vec3<f32>(0.0);
    var light: array<f32, 9>;
    var depths: array<f32, 9>;
    for (var i = 0; i < 9; i = i + 1) {
        let p = clamp(pixel + vec2<i32>(i % 3, i / 3) - 1, vec2<i32>(0), limit);
        let d = textureLoad(depth, p, 0);
        if (d > near) {
            near = d;
            at = p;
        }
        let c = split(compressed(textureLoad(color, p, 0).rgb));
        light[i] = c.x;
        depths[i] = d;
        low = min(low, c);
        high = max(high, c);
        mean = mean + c / 9.0;
        square = square + c * c / 9.0;
    }

    // Depth is even across a plane. What rises above the slope of one is an edge.
    let own_depth = textureLoad(depth, pixel, 0);
    let other = textureLoad(depth, clamp(2 * pixel - at, vec2<i32>(0), limit), 0);
    if (near + other - 2.0 * own_depth < 0.02 * near) {
        at = pixel;
        near = own_depth;
    }

    let size = vec2<f32>(limit + 1);
    let place = (vec2<f32>(at) + 0.5) / size * vec2<f32>(2.0, -2.0) + vec2<f32>(-1.0, 1.0) - g.shift.xy;
    let ray = g.forward.xyz + g.right.xyz * place.x + g.up.xyz * place.y;
    var away = FAR;
    var there = vec4<f32>(ray, 0.0);
    if (near > 0.0) {
        away = min(distance_of(near), FAR);
        there = vec4<f32>(ray * away, 1.0);
    }
    let clip = g.before * there;
    var way = (place - clip.xy / max(clip.w, 1e-4)) * vec2<f32>(0.5, -0.5);
    var expected = select(FAR, clip.w, near > 0.0);
    let own = textureLoad(movers, min(at, vec2<i32>(textureDimensions(movers)) - 1), 0);
    // Without a last picture nothing has a way, for the next one compares with it.
    if (own.w > 0.5 && g.past.z > 0.5) {
        way = own.xy;
        expected = own.z;
    }

    let back = in.uv - g.shift.xy * vec2<f32>(0.5, -0.5) - way;
    let before = textureSampleLevel(was_range, smoothly, back, 0.0).rg;
    var keep = 0.0;
    var clear = 0.0;
    if (g.past.z > 0.5 && clip.w > 0.0 && all(back >= vec2<f32>(0.0)) && all(back <= vec2<f32>(1.0))) {
        // Something else was in front of it.
        let far = farthest_around(back);
        keep = 1.0 - smoothstep(1.04, 1.10, (expected - 0.05) / max(far, 1e-3));
        // Light has changed over a wide area. A thin thing can do that too when all samples along it miss
        // it at once, but by no more than it stands out.
        let now = textureSampleLevel(broad, smoothly, in.uv, 0.0).r;
        let then = textureSampleLevel(was_broad, smoothly, back, 0.0).r;
        let change = max(abs(now - then) - 0.5 * max(before.x, before.y), 0.0);
        keep = keep * (1.0 - 0.9 * smoothstep(0.06, 0.2, change / (max(now, then) + 0.02)));
        // Glass and particles have no depth and go their own ways.
        if (all(textureDimensions(solid) == textureDimensions(color))) {
            let gap = abs(compressed(textureLoad(color, pixel, 0).rgb)
                - compressed(textureLoad(solid, pixel, 0).rgb));
            clear = smoothstep(0.02, 0.2, max(gap.r, max(gap.g, gap.b)));
            keep = keep * (1.0 - 0.9 * clear);
        }
    }
    // What a thin thing leaves in one picture stays allowed until the samples meet it again. Not so when
    // that has gone its own way. Then it was the edge of something that has moved on.
    let then_at = clamp(vec2<i32>(back * size), vec2<i32>(0), limit);
    let parted = length((way - textureLoad(was, then_at, 0).xy) * size);
    let loose = clamp(max(0.25 * min(length(way * size), 1.0), 2.0 * parted - 0.5), 0.0, 1.0);
    let fades = mix(1.0, mix(0.06, 1.0, loose), keep);
    var out: Past;
    // Its own, for next to a thin thing that the next sample misses nothing has been hidden.
    keep = keep * (1.0 - 0.6 * clamp(2.0 * parted - 0.5, 0.0, 1.0));
    out.way = vec4<f32>(way, keep, select(FAR, min(distance_of(own_depth), FAR), own_depth > 0.0));
    // Thin is what is nearer than both of its sides and differs from them the same way. The edge of a
    // shadow is not, and neither is what a flash lights for a moment. That takes on the new light at once.
    var thin = vec2<f32>(0.0);
    for (var i = 0; i < 4; i = i + 1) {
        let a = light[i];
        let b = light[8 - i];
        if (depths[4] > 1.002 * max(depths[i], depths[8 - i])) {
            thin = max(thin, vec2<f32>(min(a, b) - light[4], light[4] - max(a, b)));
        }
    }
    // A spark is thin too, but is gone from here in the next picture.
    thin = max(thin * (1.0 - clear), before * (1.0 - fades));
    out.range = vec4<f32>(thin, 0.0, 1.0);

    let spread = sqrt(max(square - mean * mean, vec3<f32>(0.0))) * WIDE;
    low = max(low, mean - spread);
    high = min(high, mean + spread);
    // The samples of this picture may have missed it, and it has had some colour.
    let below = max(low.x - (mean.x - thin.x), 0.0);
    let above = max(mean.x + thin.y - high.x, 0.0);
    let room = vec3<f32>(0.0, 0.5, 0.5) * max(below, above);
    out.low = vec4<f32>(boxed(low - room - vec3<f32>(below, 0.0, 0.0)), 1.0);
    out.high = vec4<f32>(boxed(high + room + vec3<f32>(above, 0.0, 0.0)), 1.0);
    return out;
}
