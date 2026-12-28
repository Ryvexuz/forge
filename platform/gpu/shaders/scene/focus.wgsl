// Blurs what is not where the lens focuses, as a camera with a wide opening does.
//
// A point that is out of focus becomes a disc whose size grows with one over its distance. What lies behind
// the focus never spreads over what is sharp before it, but what lies before the focus spreads over all else.
// So both are gathered on their own at half the size and joined at the full one, as in "Next generation post
// processing in Call of Duty: Advanced Warfare" (Jimenez 2014). Sizes are radii in pixels: below zero before the
// focus and above behind it.
struct Focus {
    near: f32,              // radius of what is right at the eye, for a distance of one
    far: f32,               // and of what is as far away as can be
    most: f32,              // no disc is larger
    blades: f32,            // how many edges the opening has, or 0 for a round one
};

@group(0) @binding(0) var<uniform> g: Globals;
@group(0) @binding(2) var<uniform> focus: Focus;
@group(0) @binding(3) var color: texture_2d<f32>;       // the sharp picture
@group(0) @binding(4) var depth: Depths;
@group(0) @binding(5) var small: texture_2d<f32>;        // colours, and radii in its own pixels
@group(0) @binding(6) var tiles: texture_2d<f32>;       // the largest radius before the focus and behind it
@group(0) @binding(7) var behind: texture_2d<f32>;      // what is gathered, each times how much there is
@group(0) @binding(8) var before: texture_2d<f32>;
@group(0) @binding(9) var smoothly: sampler;
@group(0) @binding(10) var to: texture_storage_2d<rgba16float, write>;
@group(0) @binding(11) var also_to: texture_storage_2d<rgba16float, write>;

// Pixels of the half-sized picture along a tile.
const TILE: i32 = 8;
const TAPS: i32 = 48;
// Discs of a few pixels need no more than this for each of them.
const DENSE: f32 = 4.0;
const TURN: f32 = 2.39996323;

fn radius_of(depth: f32) -> f32 {
    return clamp(focus.far - focus.near * depth, -focus.most, focus.most);
}

fn radius_at(p: vec2<i32>) -> f32 {
    var sum = 0.0;
    for (var i = 0; i < SAMPLES; i = i + 1) {
        sum = sum + radius_of(textureLoad(depth, p, i));
    }
    return sum / f32(SAMPLES);
}

@compute @workgroup_size(8, 8)
fn cs_halve(@builtin(global_invocation_id) id: vec3<u32>) {
    let size = textureDimensions(to);
    if (any(id.xy >= size)) {
        return;
    }
    let limit = vec2<i32>(textureDimensions(color)) - 1;
    var colors: array<vec3<f32>, 4>;
    var radii: array<f32, 4>;
    var least = focus.most;
    var most = -focus.most;
    for (var i = 0; i < 4; i = i + 1) {
        let p = min(vec2<i32>(id.xy) * 2 + vec2<i32>(i & 1, i >> 1u), limit);
        colors[i] = textureLoad(color, p, 0).rgb;
        radii[i] = radius_at(p);
        least = min(least, radii[i]);
        most = max(most, radii[i]);
    }
    // What is before the focus covers the rest, and of all else what is furthest away shows most.
    let own = select(most, least, least < -1.0);
    var sum = vec4<f32>(0.0);
    for (var i = 0; i < 4; i = i + 1) {
        let share = clamp(1.5 - abs(radii[i] - own) / max(1.0, 0.25 * abs(own)), 0.001, 1.0);
        sum = sum + vec4<f32>(colors[i], 1.0) * share;
    }
    textureStore(to, vec2<i32>(id.xy), vec4<f32>(sum.rgb / sum.a, 0.5 * own));
}

@compute @workgroup_size(8, 8)
fn cs_tiles(@builtin(global_invocation_id) id: vec3<u32>) {
    if (any(id.xy >= textureDimensions(to))) {
        return;
    }
    let limit = vec2<i32>(textureDimensions(small)) - 1;
    var most = vec2<f32>(0.0);
    for (var i = 0; i < TILE * TILE; i = i + 1) {
        let p = min(vec2<i32>(id.xy) * TILE + vec2<i32>(i % TILE, i / TILE), limit);
        let radius = textureLoad(small, p, 0).a;
        most = max(most, vec2<f32>(-radius, radius));
    }
    textureStore(to, vec2<i32>(id.xy), vec4<f32>(most, 0.0, 0.0));
}

// What is before the focus in the tiles around spreads this far into this one, or further.
@compute @workgroup_size(8, 8)
fn cs_spread(@builtin(global_invocation_id) id: vec3<u32>) {
    if (any(id.xy >= textureDimensions(to))) {
        return;
    }
    let at = vec2<i32>(id.xy);
    let limit = vec2<i32>(textureDimensions(tiles)) - 1;
    let reach = i32(ceil(0.5 * focus.most / f32(TILE)));
    var most = vec2<f32>(0.0);
    for (var y = -reach; y <= reach; y = y + 1) {
        for (var x = -reach; x <= reach; x = x + 1) {
            let step = vec2<i32>(x, y);
            let other = textureLoad(tiles, clamp(at + step, vec2<i32>(0), limit), 0).xy;
            let gap = f32(TILE) * length(vec2<f32>(max(abs(step) - 1, vec2<i32>(0))));
            most.x = max(most.x, select(0.0, other.x, other.x > gap));
            if (max(abs(x), abs(y)) <= 1) {
                most.y = max(most.y, other.y);
            }
        }
    }
    textureStore(to, at, vec4<f32>(most, 0.0, 0.0));
}

// How far the edge of the opening is along a way, for a round one of one.
fn opening(angle: f32) -> f32 {
    if (focus.blades < 3.0) {
        return 1.0;
    }
    let part = 6.2831853 / focus.blades;
    return cos(0.5 * part) / cos(angle - part * floor(angle / part) - 0.5 * part);
}

@compute @workgroup_size(8, 8)
fn cs_gather(@builtin(global_invocation_id) id: vec3<u32>) {
    let size = textureDimensions(small);
    if (any(id.xy >= size)) {
        return;
    }
    let at = vec2<i32>(id.xy);
    let limit = vec2<i32>(size) - 1;
    let own = textureLoad(small, at, 0);
    let wide = textureLoad(tiles, at / TILE, 0).xy;
    let reach = max(wide.x, max(abs(own.a), min(wide.y, 2.0)));
    if (reach < 0.25) {
        textureStore(to, at, vec4<f32>(0.0));
        textureStore(also_to, at, vec4<f32>(0.0));
        return;
    }
    let start = 6.2831853 * fract(52.9829189 * fract(dot(vec2<f32>(at) + g.shift.z, vec2<f32>(0.06711056, 0.00583715))));
    let taps = clamp(i32(ceil(DENSE * reach * reach)), 8, TAPS);
    // Nothing behind the focus spreads further than what is here, unless something before it hides that.
    let covered = own.a < 0.5;
    var far = vec4<f32>(0.0);
    var near = vec4<f32>(0.0);
    for (var i = 0; i < taps; i = i + 1) {
        let away = reach * sqrt((f32(i) + 0.5) / f32(taps));
        let angle = f32(i) * TURN;
        let turned = angle + start;
        let step = vec2<f32>(cos(turned), sin(turned)) * (away * opening(turned));
        let tap = textureLoad(small, clamp(vec2<i32>(floor(vec2<f32>(at) + 0.5 + step)), vec2<i32>(0), limit), 0);
        let radius = abs(tap.a);
        // The larger a disc is, the less light falls on each of its points.
        let thin = 1.0 / (max(radius, 0.5) * max(radius, 0.5));
        if (tap.a < -0.25) {
            near = near + vec4<f32>(tap.rgb, 1.0) * (clamp(radius - away + 0.5, 0.0, 1.0) * thin);
        } else {
            let spread = select(min(radius, own.a), radius, covered);
            // Behind something that is before the focus nobody knows what is there, so it is guessed from
            // what is around, and most from what is next to it.
            if (own.a < -0.25) {
                let gap = 1.0 / (1.0 + away * away);
                far = far + vec4<f32>(tap.rgb, 1.0) * (gap * gap);
            } else {
                far = far + vec4<f32>(tap.rgb, 1.0) * (clamp(spread - away + 0.5, 0.0, 1.0) * thin);
            }
        }
    }
    let there = clamp(near.a * reach * reach / f32(taps), 0.0, 1.0);
    textureStore(to, at, vec4<f32>(far.rgb / max(far.a, 1e-6), 1.0) * select(0.0, 1.0, far.a > 0.0));
    textureStore(also_to, at, vec4<f32>(near.rgb / max(near.a, 1e-6), 1.0) * there);
}

fn softened(picture: texture_2d<f32>, uv: vec2<f32>, by: f32) -> vec4<f32> {
    let step = by / vec2<f32>(textureDimensions(picture));
    return 0.25 * (textureSampleLevel(picture, smoothly, uv - step, 0.0)
        + textureSampleLevel(picture, smoothly, uv + step, 0.0)
        + textureSampleLevel(picture, smoothly, uv + vec2<f32>(step.x, -step.y), 0.0)
        + textureSampleLevel(picture, smoothly, uv + vec2<f32>(-step.x, step.y), 0.0));
}

@fragment
fn fs_join(in: Quad) -> @location(0) vec4<f32> {
    let at = vec2<i32>(in.clip.xy);
    let sharp = textureLoad(color, at, 0);
    // How much of the pixel is out of focus.
    var blurred = 0.0;
    var close = 0.0;
    var size = 0.0;
    for (var i = 0; i < SAMPLES; i = i + 1) {
        let radius = radius_of(textureLoad(depth, at, i));
        let share = smoothstep(0.35, 1.2, abs(radius)) / f32(SAMPLES);
        blurred = blurred + share;
        size = max(size, 0.5 * abs(radius));
        close = close + select(0.0, share, radius < 0.0);
    }
    // As much as the points of a disc lie apart, so that small ones do not grow.
    let far = softened(behind, in.uv, min(0.12 * size, 0.6));
    let near = softened(before, in.uv, 0.5);
    var light = sharp.rgb;
    if (far.a > 0.0) {
        light = mix(light, far.rgb / far.a, blurred * min(far.a * 4.0, 1.0));
    }
    if (near.a > 0.0) {
        // Where nothing behind it is known there is only this.
        light = mix(light, near.rgb / near.a, max(near.a, close * (1.0 - min(far.a * 4.0, 1.0))));
    }
    return vec4<f32>(stored(light, in.clip.xy), sharp.a);
}
