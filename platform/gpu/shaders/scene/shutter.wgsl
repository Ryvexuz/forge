// Smears what moves along its way while a shutter is open.
//
// The way of each pixel since the last picture follows from its depth, or from moved.wgsl. That of past.wgsl
// will not do, which goes on for a bit beside what moves. The longest one in each square and
// those around it says how far a pixel has to look, because what passes in front of it also reaches it, as in
// "A plausible reconstruction filter for motion blur" (McGuire et al. 2012). What is found there covers the
// pixel for as much of the time as it takes to pass it: first what is nearer than the pixel, along the
// longest way, then what the pixel itself belongs to, along its own way, and what lies behind for the rest.
struct Shutter {
    share: f32,             // how much of the time between two pictures it is open, halved
    most: f32,              // nothing is smeared further than this to each side, in pixels of the result
    size: vec2<f32>,        // of the result
};

@group(0) @binding(0) var<uniform> g: Globals;
@group(0) @binding(1) var<uniform> shutter: Shutter;
@group(0) @binding(2) var picture: texture_2d<f32>;
@group(0) @binding(3) var ways: texture_2d<f32>;        // in pixels to each side, and how far away it is
@group(0) @binding(4) var tiles: texture_2d<f32>;       // longest ways, in pixels to each side, and how far others are off
@group(0) @binding(5) var smoothly: sampler;
@group(0) @binding(6) var to: texture_storage_2d<rgba16float, write>;
@group(0) @binding(7) var depth: texture_depth_2d;
@group(0) @binding(8) var movers: texture_2d<f32>;      // from moved.wgsl, or a single texel

// Pixels of `ways` along a tile, which is at least as long as the longest way.
const TILE: i32 = 32;
const TAPS: i32 = 10;
// Two moments are not closer to each other than this, in pixels.
const APART: f32 = 1.0;
// Where no way is further off the longest one than this, in pixels and as a share of its length, all of it
// moves as one, as with a camera that turns.
const ALIKE: f32 = 1.0;
const ALIKE_SHARE: f32 = 0.15;

@compute @workgroup_size(8, 8)
fn cs_ways(@builtin(global_invocation_id) id: vec3<u32>) {
    let size = textureDimensions(to);
    if (any(id.xy >= size)) {
        return;
    }
    let pixel = vec2<i32>(id.xy);
    let near = textureLoad(depth, pixel, 0);
    let place = (vec2<f32>(id.xy) + 0.5) / vec2<f32>(size) * vec2<f32>(2.0, -2.0) + vec2<f32>(-1.0, 1.0)
        - g.shift.xy;
    let ray = g.forward.xyz + g.right.xyz * place.x + g.up.xyz * place.y;
    let clip = g.before * vec4<f32>(ray, near / g.up.w);
    var way = (place - clip.xy / max(clip.w, 1e-4)) * vec2<f32>(0.5, -0.5);
    if (textureDimensions(movers).x > 1u) {
        let own = textureLoad(movers, pixel, 0);
        way = select(way, own.xy, own.w > 0.5);
    }
    // Nothing has gone anywhere in the first picture after a cut.
    let long = way * shutter.size * shutter.share * step(0.5, g.past.z);
    let kept = long * min(1.0, shutter.most / max(length(long), 1e-4));
    textureStore(to, pixel, vec4<f32>(kept, min(g.up.w / max(near, 1e-9), 65000.0), 0.0));
}

@compute @workgroup_size(8, 8)
fn cs_longest(@builtin(global_invocation_id) id: vec3<u32>) {
    if (any(id.xy >= textureDimensions(to))) {
        return;
    }
    let limit = vec2<i32>(textureDimensions(ways)) - 1;
    var best = vec2<f32>(0.0);
    var least = vec2<f32>(1e4);
    var most = vec2<f32>(-1e4);
    for (var i = 0; i < TILE * TILE / 4; i = i + 1) {
        // One of each four, in turns.
        let step = vec2<i32>(i % (TILE / 2), i / (TILE / 2)) * 2 + vec2<i32>((i / (TILE / 2)) & 1, 0);
        let way = textureLoad(ways, min(vec2<i32>(id.xy) * TILE + step, limit), 0).xy;
        best = select(best, way, dot(way, way) > dot(best, best));
        least = min(least, way);
        most = max(most, way);
    }
    textureStore(to, vec2<i32>(id.xy), vec4<f32>(best, length(most - least), 0.0));
}

@compute @workgroup_size(8, 8)
fn cs_around(@builtin(global_invocation_id) id: vec3<u32>) {
    if (any(id.xy >= textureDimensions(to))) {
        return;
    }
    let limit = vec2<i32>(textureDimensions(tiles)) - 1;
    var best = vec2<f32>(0.0);
    var those: array<vec3<f32>, 9>;
    for (var i = 0; i < 9; i = i + 1) {
        let p = clamp(vec2<i32>(id.xy) + vec2<i32>(i % 3, i / 3) - 1, vec2<i32>(0), limit);
        those[i] = textureLoad(tiles, p, 0).xyz;
        best = select(best, those[i].xy, dot(those[i].xy, those[i].xy) > dot(best, best));
    }
    var off = 0.0;
    for (var i = 0; i < 9; i = i + 1) {
        off = max(off, length(those[i].xy - best) + those[i].z);
    }
    textureStore(to, vec2<i32>(id.xy), vec4<f32>(best, off, 0.0));
}

// From 0 where `a` is beside or behind `b` to 1 where it is clearly before it.
fn before(a: f32, b: f32) -> f32 {
    return clamp((b - a) / (0.05 * min(a, b) + 0.02), 0.0, 1.0);
}

// What there is at a place of the picture: its way, and how far away it is.
fn way_at(uv: vec2<f32>) -> vec3<f32> {
    let size = vec2<f32>(textureDimensions(ways));
    return textureLoad(ways, vec2<i32>(clamp(uv * size, vec2<f32>(0.0), size - 1.0)), 0).xyz;
}

// Whether what goes along `theirs` comes by here in the moment for which one looked along `way`.
fn passes(theirs: vec2<f32>, way: vec2<f32>, part: f32) -> f32 {
    return 1.0 - smoothstep(0.5, 1.5, length((theirs - way) * part));
}

@fragment
fn fs_smear(in: Quad) -> @location(0) vec4<f32> {
    let own = textureLoad(picture, vec2<i32>(in.clip.xy), 0);
    let size = shutter.size;
    let inner = vec2<f32>(textureDimensions(ways));
    let noise = fract(52.9829189 * fract(dot(floor(in.clip.xy) + g.shift.z, vec2<f32>(0.06711056, 0.00583715))));
    // The edges of tiles do not show if each pixel asks a little beside them.
    let turned = 6.2831853 * noise;
    let tile = in.uv * inner / f32(TILE) + vec2<f32>(cos(turned), sin(turned)) * 0.25;
    let limit = vec2<i32>(textureDimensions(tiles)) - 1;
    let around = textureLoad(tiles, clamp(vec2<i32>(floor(tile)), vec2<i32>(0), limit), 0).xyz;
    let longest = around.xy;
    if (length(longest) < 0.5) {
        return own;
    }
    let taps = clamp(i32(ceil(2.0 * length(longest) / APART)), 3, TAPS);
    if (around.z < ALIKE + ALIKE_SHARE * length(longest)) {
        var sum = vec3<f32>(0.0);
        let mine = way_at(in.uv).xy / size;
        for (var i = 0; i < taps; i = i + 1) {
            let part = (f32(i) + noise) / f32(taps) * 2.0 - 1.0;
            sum = sum + textureSampleLevel(picture, smoothly, in.uv + mine * part, 0.0).rgb;
        }
        return vec4<f32>(stored(sum / f32(taps), in.clip.xy), own.a);
    }
    let here = way_at(in.uv);
    let mine = here.xy;
    let rests = length(mine) < 0.5;
    // What passes in front, what is here, and what lies behind, each with its share of the time.
    var front = vec4<f32>(0.0);
    var middle = vec4<f32>(0.0);
    var back = vec4<f32>(0.0);
    for (var i = 0; i < taps; i = i + 1) {
        // One moment. What was this far on along its way is here in it.
        let part = (f32(i) + noise) / f32(taps) * 2.0 - 1.0;
        let guess = way_at(in.uv + longest * part / size);
        if (before(guess.z, here.z) > 0.0) {
            let uv = in.uv + guess.xy * part / size;
            let there = way_at(uv);
            let share = before(there.z, here.z) * passes(there.xy, guess.xy, part);
            front = front + vec4<f32>(textureSampleLevel(picture, smoothly, uv, 0.0).rgb, 1.0) * share;
        }
        if (!rests) {
            let uv = in.uv + mine * part / size;
            let there = way_at(uv);
            let color = vec4<f32>(textureSampleLevel(picture, smoothly, uv, 0.0).rgb, 1.0);
            middle = middle + color * (1.0 - before(there.z, here.z)) * passes(there.xy, mine, part);
            // The closest place where one sees what is behind this tells most.
            back = back + color * before(here.z, there.z) * (1.05 - abs(part));
        }
    }
    front = front / f32(taps);
    middle = middle / f32(taps);
    if (rests) {
        middle = vec4<f32>(own.rgb, 1.0);
    }
    let left = 1.0 - front.w;
    middle = middle * min(1.0, left / max(middle.w, 1e-4));
    var sum = front + middle;
    if (back.w > 0.0) {
        sum = sum + back / back.w * (1.0 - sum.w);
    }
    // Nothing is known of what is behind, or beside the picture.
    let color = select(own.rgb, sum.rgb / sum.w, sum.w > 0.01);
    return vec4<f32>(stored(color, in.clip.xy), own.a);
}
