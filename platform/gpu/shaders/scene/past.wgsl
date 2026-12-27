// Finds for each pixel where it was in the last picture, and how much of what had added up there still
// holds. upscale.wgsl puts the two together.
@group(0) @binding(0) var<uniform> g: Globals;
@group(0) @binding(1) var depth: texture_depth_2d;
@group(0) @binding(2) var color: texture_2d<f32>;
@group(0) @binding(3) var movers: texture_2d<f32>;      // from moved.wgsl, or a single texel
@group(0) @binding(4) var solid: texture_2d<f32>;       // `color` without glass and particles, the same
@group(0) @binding(5) var was: texture_2d<f32>;         // what this pass has found last time
@group(0) @binding(6) var smoothly: sampler;
@group(0) @binding(7) var<storage, read> eyes: vec4<f32>;   // from eyes_adapt.wgsl

const FAR: f32 = 65000.0;
// How much less in each picture something counts as thin that no sample meets any more, and how much
// more that is where it moves by a pixel.
const FADES: f32 = 0.045;
const FASTER: f32 = 0.1;

fn distance_at(depth: f32) -> f32 {
    return min(g.up.w / max(depth, 1e-9), FAR);
}

// How far it has come across the picture, how much of the history holds and whether something thin is
// here (see `both`, 1 when this picture has met it and less the longer ago that was), and how far away
// it is.
@fragment
fn fs_past(in: Quad) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(in.clip.xy);
    let limit = vec2<i32>(textureDimensions(depth)) - 1;
    let own_depth = textureLoad(depth, pixel, 0);
    // The nearest thing around decides for all, so that the smooth edge of what moves goes with it.
    var at = pixel;
    var near = own_depth;
    var corners: array<f32, 4>;
    for (var i = 0; i < 4; i = i + 1) {
        let p = clamp(pixel + vec2<i32>(i & 1, i >> 1u) * 2 - 1, vec2<i32>(0), limit);
        let d = textureLoad(depth, p, 0);
        corners[i] = d;
        if (d > near * 1.02) {
            near = d;
            at = p;
        }
    }

    let size = vec2<f32>(limit + 1);
    let place = (vec2<f32>(at) + 0.5) / size * vec2<f32>(2.0, -2.0) + vec2<f32>(-1.0, 1.0) - g.shift.xy;
    let ray = g.forward.xyz + g.right.xyz * place.x + g.up.xyz * place.y;
    // Everything is divided by how far away it is, so that this holds for the sky too.
    let clip = g.before * vec4<f32>(ray, near / g.up.w);
    var way = (place - clip.xy / max(clip.w, 1e-4)) * vec2<f32>(0.5, -0.5);
    var expected = min(clip.w * distance_at(near), FAR);
    if (textureDimensions(movers).x > 1u) {
        let own = textureLoad(movers, at, 0);
        if (own.w > 0.5) {
            way = own.xy;
            expected = own.z;
        }
    }

    // Thin is what is nearer than both of its sides, along one of the diagonals.
    let sides = min(max(corners[0], corners[3]), max(corners[1], corners[2]));
    var thin = select(0.0, 1.0, own_depth > 1.002 * sides);
    var keep = 0.0;
    let back = in.uv - g.shift.xy * vec2<f32>(0.5, -0.5) - way;
    if (g.past.z > 0.5 && clip.w > 0.0 && all(abs(back - 0.5) <= vec2<f32>(0.5))) {
        // Something else was in front of it.
        let some = textureGather(3, was, smoothly, back);
        let far = max(max(some.x, some.y), max(some.z, some.w));
        keep = 1.0 - smoothstep(1.04, 1.10, (expected - 0.05) / max(far, 1e-3));
        // That something thin is here stays known for a while when samples miss it. It was met by any of
        // the pixels around, for the samples were in other places.
        let four = textureGather(2, was, smoothly, back);
        let a = both_of(four.x);
        let b = both_of(four.y);
        let c = both_of(four.z);
        let d = both_of(four.w);
        let known = max(max(a.y, b.y), max(c.y, d.y));
        // Not so where that has gone its own way since, or where a spark or something in front of it was.
        // They would leave their colour here.
        let held = min(min(a.x, b.x), min(c.x, d.x));
        let parted = length((textureSampleLevel(was, smoothly, back, 0.0).xy - way) * size);
        let stays = held * (1.0 - clamp(2.0 * parted - 0.5, 0.0, 1.0));
        thin = max(thin, keep * stays * (known - FADES - FASTER * min(length(way * size), 1.0)));
        // Glass and particles have no depth and go their own ways.
        if (textureDimensions(solid).x > 1u) {
            let shown = exposure();
            let gap = abs(compressed(textureLoad(color, pixel, 0).rgb * shown)
                - compressed(textureLoad(solid, pixel, 0).rgb * shown));
            keep = keep * (1.0 - 0.9 * smoothstep(0.02, 0.2, max(gap.r, max(gap.g, gap.b))));
            thin = min(thin, keep);
        }
    }
    return vec4<f32>(way, both(keep, thin), distance_at(own_depth));
}
