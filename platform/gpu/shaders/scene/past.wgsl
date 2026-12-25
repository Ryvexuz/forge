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
    // The least and the greatest brightness around it of late.
    @location(1) range: vec4<f32>,
};

// The farthest that was around a place of the last picture.
fn farthest_around(at: vec2<f32>) -> f32 {
    let step = 1.0 / vec2<f32>(textureDimensions(was));
    var far = 0.0;
    for (var i = 0; i < 4; i = i + 1) {
        let off = vec2<f32>(f32(i & 1), f32(i >> 1u)) * 2.0 - 1.0;
        let some = textureGather(3, was, smoothly, at + off * step);
        far = max(far, max(max(some.x, some.y), max(some.z, some.w)));
    }
    return far;
}

@fragment
fn fs_past(in: Quad) -> Past {
    let pixel = vec2<i32>(in.clip.xy);
    let limit = vec2<i32>(textureDimensions(depth)) - 1;
    // The nearest thing around decides for all, so that the smooth edge of what moves goes with it.
    var at = pixel;
    var near = -1.0;
    var least = 1.0;
    var most = 0.0;
    for (var i = 0; i < 9; i = i + 1) {
        let p = clamp(pixel + vec2<i32>(i % 3, i / 3) - 1, vec2<i32>(0), limit);
        let d = textureLoad(depth, p, 0);
        if (d > near) {
            near = d;
            at = p;
        }
        let light = brightness(textureLoad(color, p, 0).rgb);
        least = min(least, light);
        most = max(most, light);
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
    if (own.w > 0.5) {
        way = own.xy;
        expected = own.z;
    }

    let back = in.uv - g.shift.xy * vec2<f32>(0.5, -0.5) - way;
    var keep = 0.0;
    if (g.past.z > 0.5 && clip.w > 0.0 && all(back >= vec2<f32>(0.0)) && all(back <= vec2<f32>(1.0))) {
        // Something else was in front of it.
        let far = farthest_around(back);
        keep = 1.0 - smoothstep(1.04, 1.10, (expected - 0.05) / max(far, 1e-3));
        // Light has changed over a wide area. Things that are thinner than a pixel do not do that, and
        // would lose all that has added up if single pixels counted.
        let now = textureSampleLevel(broad, smoothly, in.uv, 0.0).r;
        let then = textureSampleLevel(was_broad, smoothly, back, 0.0).r;
        keep = keep * (1.0 - 0.9 * smoothstep(0.12, 0.35, abs(now - then) / (max(now, then) + 0.02)));
        // Glass and particles have no depth and go their own ways.
        if (all(textureDimensions(solid) == textureDimensions(color))) {
            let gap = abs(compressed(textureLoad(color, pixel, 0).rgb)
                - compressed(textureLoad(solid, pixel, 0).rgb));
            keep = keep * (1.0 - 0.9 * smoothstep(0.02, 0.2, max(gap.r, max(gap.g, gap.b))));
        }
    }
    // What a thin thing leaves in one picture stays allowed until the samples meet it again.
    let pixels = length(way * size);
    let fades = mix(1.0, mix(0.06, 0.5, clamp(pixels / 8.0, 0.0, 1.0)), keep);
    let before = textureSampleLevel(was_range, smoothly, back, 0.0).rg;
    var out: Past;
    out.way = vec4<f32>(way, keep, away);
    out.range = vec4<f32>(min(least, mix(before.x, least, fades)), max(most, mix(before.y, most, fades)),
        0.0, 1.0);
    return out;
}
