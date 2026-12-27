// Light that hangs in the air: what fine drops or dust scatter to the eye from the sun, from lamps and
// from all around, after Wronski 2014, "Volumetric fog and lighting". The view is cut into cells. The first
// step finds what each of them scatters, the second adds that up from the eye on.
struct Cells {
    before: mat4x4<f32>,    // `view_proj` of the last picture
    much: vec4<f32>,        // share of the light that a metre takes at the floor, 1 / the height at which a third
                            // is left, height of the floor, how much the air throws forward
    color: vec4<f32>,       // what is left of light that it scatters; w: share that this frame adds to the last ones
    shift: vec4<f32>,       // where in its cell each place is looked at in this frame; w: its number
};

@group(1) @binding(0) var<uniform> m: Cells;
@group(1) @binding(1) var last: texture_3d<f32>;
@group(1) @binding(2) var into: texture_storage_3d<rgba16float, write>;
@group(1) @binding(3) var deep: texture_2d<f32>;    // from mist_deep.wgsl

// What a cell holds that nobody has looked into.
const UNKNOWN = vec4<f32>(0.0, 0.0, 0.0, -1000.0);

// A place in the view, from one in the cells.
fn place_in(at: vec3<f32>, size: vec3<f32>) -> vec3<f32> {
    let part = at / size;
    // At the eye itself there is no way to look.
    let z = max(mist_metres(part.z), 1e-3);
    let across = (part.xy * 2.0 - 1.0) * z;
    return g.eye.xyz + g.forward.xyz * z + g.right.xyz * across.x - g.up.xyz * across.y;
}

// How much of its light the air sends each way, for light that arrives from `toward` and an eye that looks along
// `dir` (Henyey and Greenstein). One on average.
fn thrown(dir: vec3<f32>, toward: vec3<f32>) -> f32 {
    let k = m.much.w;
    let d = max(1.0 + k * k - 2.0 * k * dot(dir, toward), 1e-3);
    return (1.0 - k * k) / (d * sqrt(d));
}

// The part of a ray from the eye that lies in a cell.
struct Within {
    dir: vec3<f32>,
    start: f32,     // metres from the eye
    end: f32,
    wide2: f32,     // square of how wide the cell is
};

// 1 / distance^2 to a lamp, as a mean over that part. Cells are much deeper than wide, and looking at one place
// in them would make those next to a lamp flicker. `apart` is from the eye to the lamp. A cell shows nothing finer
// than it is wide, so nothing finer is put into it, which would be a bright block.
fn nearness(way: Within, apart: vec3<f32>) -> f32 {
    let along = dot(apart, way.dir);
    let h = sqrt(max(dot(apart, apart) - along * along, 0.0) + 4.0 * way.wide2);
    return (atan((way.end - along) / h) - atan((way.start - along) / h)) / (h * (way.end - way.start));
}

// Share of the light of a lamp that a place in the air sends to the eye. From the air panels are as small as
// any other lamp.
fn lamp_in_air(light: Light, pos: vec3<f32>, way: Within) -> f32 {
    let dir = way.dir;
    let d = light.position.xyz - pos;
    let dist2 = max(dot(d, d), 1e-6);
    let x = dist2 / (light.position.w * light.position.w);
    if (x >= 1.0) {
        return 0.0;
    }
    let toward = d * inverseSqrt(dist2);
    let facing = dot(-toward, light.axis.xyz);
    let near = nearness(way, light.position.xyz - g.eye.xyz);
    var power = 0.0;
    if (light.across.w > 0.5) {
        let area = 4.0 * length(cross(light.across.xyz, light.along.xyz));
        power = max(facing, 0.0) / (1.0 / near + area / PI);
    } else {
        let cone = clamp((facing - light.color.w) * light.axis.w, 0.0, 1.0);
        power = cone * cone * min(near, 1.0 / (light.size.x * light.size.x));
    }
    let window = 1.0 - x * x;
    return power * window * window * thrown(dir, toward) / (4.0 * PI);
}

// One texel is enough, as several frames and the cells around it come on top.
fn lamp_open(light: Light, pos: vec3<f32>) -> f32 {
    if (light.size.y < 0.0) {
        return 1.0;
    }
    var tile = i32(light.size.y);
    let ray = pos - light.position.xyz;
    if (light.size.z > 0.5) {
        let a = abs(ray);
        if (a.x >= a.y && a.x >= a.z) {
            tile = tile + select(0, 1, ray.x < 0.0);
        } else if (a.y >= a.z) {
            tile = tile + select(2, 3, ray.y < 0.0);
        } else {
            tile = tile + select(4, 5, ray.z < 0.0);
        }
    }
    let place = tiles[tile].place;
    let at = tiles[tile].matrix * vec4<f32>(pos, 1.0);
    if (at.w <= 0.0 || at.z >= at.w) {
        return 1.0;
    }
    let edge = g.texels.w;
    let uv = clamp(place.xy + at.xy / at.w * place.z, place.xy + edge, place.xy + place.z - edge);
    return textureSampleCompareLevel(shadows, shadow_cmp, uv, 3 + i32(place.w), at.z / at.w);
}

// Light from all around, as a mean over all directions: what one of the eight probes around the place knows
// that nothing hides from it, the nearer ones more often. Frames average them.
fn from_around(pos: vec3<f32>, dice: vec3<f32>) -> vec3<f32> {
    let up = vec3<f32>(0.0, 1.0, 0.0);
    var found = 0.5 * (hemisphere(up, 1.0) + hemisphere(-up, 1.0));
    if (!is_bounced()) {
        return found;
    }
    let squares = vec2<f32>(vec2<i32>(PROBE_CELLS.x * PROBE_CELLS.y, PROBE_CELLS.z));
    for (var i = 0; i < PROBE_GRIDS; i = i + 1) {
        let at = pos / g.probes[i].w - g.probes[i].xyz;
        if (any(at < vec3<f32>(0.0)) || any(at > vec3<f32>(PROBE_CELLS - 1))) {
            continue;
        }
        for (var k = 0; k < 3; k = k + 1) {
            let turn = fract(dice + f32(k) * vec3<f32>(0.618, 0.382, 0.5));
            let probe = min(floor(at + turn), vec3<f32>(PROBE_CELLS - 1));
            let square = probe_square(vec3<i32>(floor(g.probes[i].xyz)) + vec3<i32>(probe));
            let above = textureSampleLevel(probe_light, clamped,
                (square * 8.0 + unfolded(up) * 6.0 + 1.0) / (squares * 8.0), i, 0.0);
            if (above.a <= 0.0) {
                continue;
            }
            let below = textureSampleLevel(probe_light, clamped,
                (square * 8.0 + unfolded(-up) * 6.0 + 1.0) / (squares * 8.0), i, 0.0);
            found = 0.5 * (above.rgb + below.rgb);
            let gap = at - probe;
            let seen = textureSampleLevel(probe_reach, clamped,
                (square * 16.0 + unfolded(gap) * 14.0 + 1.0) / (squares * 16.0), i, 0.0).r;
            if (length(gap) <= seen) {
                return found;
            }
        }
    }
    return found;
}

// Light that the air at a place sends to the eye, if it takes all there is.
fn light_in(pos: vec3<f32>, dice: vec3<f32>, way: Within) -> vec3<f32> {
    let dir = way.dir;
    var light = from_around(pos, dice);
    if (max(g.sun_color.r, max(g.sun_color.g, g.sun_color.b)) > 0.0) {
        light = light + g.sun_color.rgb * (sunlight_at(pos) * thrown(dir, g.sun_dir.xyz) / (4.0 * PI));
    }
    var walk = lamps_at(pos);
    for (var i = next_light(&walk); i >= 0; i = next_light(&walk)) {
        let lamp = lamp_in_air(lights[i], pos, way);
        if (lamp > 0.0) {
            light = light + lights[i].color.rgb * (lamp * lamp_open(lights[i], pos));
        }
    }
    return light;
}

@compute @workgroup_size(4, 4, 4)
fn cs_scatter(@builtin(global_invocation_id) id: vec3<u32>) {
    let count = textureDimensions(into);
    if (any(id >= count)) {
        return;
    }
    let size = vec3<f32>(count);
    // Neighbours look at different places, so that together they see more.
    let cell = vec3<f32>(id);
    let dice = fract(m.shift.xyz + vec3<f32>(0.7549, 0.5698, 0.4302) * dot(cell, vec3<f32>(1.0, 7.0, 13.0)));
    if (mist_metres(cell.z / size.z) > textureLoad(deep, vec2<i32>(id.xy), 0).r) {
        textureStore(into, id, UNKNOWN);
        return;
    }
    // What the frames before have found at the same place.
    var known = UNKNOWN;
    if (m.color.w < 1.0) {
        let clip = m.before * vec4<f32>(place_in(cell + 0.5, size), 1.0);
        if (clip.w > 0.0) {
            let at = vec3<f32>(clip.xy / clip.w * vec2<f32>(0.5, -0.5) + 0.5, mist_part(clip.w));
            if (all(at >= vec3<f32>(0.0)) && all(at <= vec3<f32>(1.0))) {
                known = textureSampleLevel(last, clamped, at, 0.0);
            }
        }
    }
    // Half of the cells go without a look in each frame.
    let odd = (id.x + id.y + id.z + u32(m.shift.w)) & 1u;
    if (known.a >= 0.0 && odd == 1u) {
        textureStore(into, id, known);
        return;
    }
    let first = known.a < 0.0;
    let pos = place_in(cell + select(dice, vec3<f32>(0.5), first), size);
    let taken = m.much.x * exp(-max(pos.y - m.much.z, 0.0) * m.much.y);
    var out = vec4<f32>(0.0, 0.0, 0.0, taken);
    if (taken > 1e-6) {
        let ray = pos - g.eye.xyz;
        let slant = 1.0 / dot(normalize(ray), g.forward.xyz);
        let start = mist_metres(cell.z / size.z);
        let end = mist_metres((cell.z + 1.0) / size.z);
        let wide = 2.0 * length(g.right.xyz) * start / size.x;
        let way = Within(normalize(ray), start * slant, end * slant, wide * wide);
        out = vec4<f32>(light_in(pos, dice, way) * m.color.rgb * taken, taken);
    }
    if (!first) {
        out = mix(known, out, m.color.w);
    }
    textureStore(into, id, out);
}

// `last` is what the first step has just found here.
@compute @workgroup_size(8, 8, 1)
fn cs_add(@builtin(global_invocation_id) id: vec3<u32>) {
    let count = textureDimensions(into);
    if (any(id.xy >= count.xy)) {
        return;
    }
    let part = (vec2<f32>(id.xy) + 0.5) / vec2<f32>(count.xy) * 2.0 - 1.0;
    // Slices are flat, and rays at the edge of the view are longer.
    let slant = length(g.forward.xyz + g.right.xyz * part.x - g.up.xyz * part.y);
    var light = vec3<f32>(0.0);
    var left = 1.0;
    var start = 0.0;
    for (var k = 0u; k < count.z; k = k + 1u) {
        let to = mist_metres(f32(k + 1u) / f32(count.z));
        let long = (to - start) * slant;
        start = to;
        let here = max(textureLoad(last, vec3<u32>(id.xy, k), 0), vec4<f32>(0.0));
        let stays = exp(-here.a * long);
        // All that the slice scatters, less what it takes itself on the way.
        light = light + here.rgb * (left * select(long, (1.0 - stays) / max(here.a, 1e-9), here.a > 1e-6));
        left = left * stays;
        textureStore(into, vec3<u32>(id.xy, k), vec4<f32>(light, left));
    }
}
