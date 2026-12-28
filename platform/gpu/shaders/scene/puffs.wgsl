// Particles and trails: many small see-through pictures that are drawn from back to front.
struct Puffs {
    shape: vec4<f32>,       // columns and rows of the flipbook, seconds of stretch, 1 with a picture
    light: vec4<f32>,       // share that is lit, metres of softness, 1 to add light, 1 when multiplied
    start: vec4<u32>,       // first number in `points`, facing, first in `order`, 1 at half size
    texels: vec4<f32>,      // size of one picture of the flipbook, its smallest useful level
};

@group(2) @binding(0) var<uniform> puffs: Puffs;
@group(2) @binding(1) var<storage, read> points: array<f32>;
@group(2) @binding(2) var<storage, read> order: array<u32>;
@group(2) @binding(3) var picture: texture_2d<f32>;
@group(2) @binding(4) var depths: texture_depth_2d;    // of the layer

struct PuffOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) uv: vec4<f32>,                 // in the picture, for this frame and the next
    @location(1) side: vec2<f32>,               // -1 to 1 across the quad
    @location(2) base: vec4<f32>,               // colour as lit without the next two, opacity
    @location(3) @interpolate(flat) blend: vec2<f32>,   // share of the next frame, level
    @location(4) ball: vec3<f32>,               // light on what faces the eye, as on a ball
    @location(5) through: vec3<f32>,            // light from behind, where the picture is thin
    @location(6) haze: vec3<f32>,               // fog in front of it
};

fn vector(at: u32) -> vec3<f32> {
    return vec3<f32>(points[at], points[at + 1u], points[at + 2u]);
}

// Outside of the view.
fn no_puff() -> PuffOut {
    var out: PuffOut;
    out.clip = vec4<f32>(0.0, 0.0, 2.0, 1.0);
    return out;
}

fn direction(v: vec3<f32>, other: vec3<f32>) -> vec3<f32> {
    let size = length(v);
    return select(other, v / max(size, 1e-6), size > 1e-6);
}

// Light and fog at a place, for a quad with these sides. The quad is lit as if it were as round as
// a ball, with light that goes a good way into it. All of that is linear in the direction the ball
// faces, so the fragment shader has little left to do.
fn around(out: ptr<function, PuffOut>, pos: vec3<f32>, right: vec3<f32>, up: vec3<f32>) {
    if (is_flat()) {
        return;
    }
    let toward = toward_eye(pos);
    let air = haze_at(pos);
    let mist = mist_at(pos);
    (*out).haze = air.rgb * (air.a * mist.a) + mist.rgb;
    let color = (*out).base.rgb * ((1.0 - air.a) * mist.a);
    let lit = puffs.light.x;
    if (lit <= 0.0) {
        (*out).base = vec4<f32>(color, (*out).base.a);
        return;
    }
    let toward_sun = g.sun_dir.xyz;
    let sun = g.sun_color.rgb * (sunlight_at(pos) / PI);
    var lamps = vec3<f32>(0.0);
    var walk = lamps_at(pos);
    for (var i = next_lamp(&walk); i >= 0; i = next_lamp(&walk)) {
        let power = local_light(lights[i], pos, toward, 1.0).power;
        if (power > 0.0) {
            // Half of what a surface that faces it would get.
            lamps = lamps + lights[i].color.rgb * (power * lamplight_at(lights[i], pos) * 0.5 / PI);
        }
    }
    let up_there = vec3<f32>(0.0, 1.0, 0.0);
    let open = Indirect(vec3<f32>(0.0), 1.0);
    let above = surrounding(pos, up_there, up_there, up_there, open);
    let under = surrounding(pos, -up_there, -up_there, -up_there, open);
    let middle = 0.5 * (above + under) + lamps;
    let slope = 0.5 * (above - under);
    let side = (*out).side;
    let sunward = side.x * dot(toward_sun, right) + side.y * dot(toward_sun, up);
    let rise = side.x * right.y + side.y * up.y;
    let light = sun * (0.55 + 0.3 * sunward) + middle + slope * rise;
    (*out).base = vec4<f32>(color * mix(vec3<f32>(1.0), light, lit), (*out).base.a);
    (*out).ball = color * lit * (sun * (0.3 * dot(toward_sun, toward)) + slope * toward.y);
    let behind = pow(clamp(-dot(toward, toward_sun), 0.0, 1.0), 6.0);
    (*out).through = color * lit * sun * (1.5 * behind);
}

// The level of the picture at which a texel is about a pixel, for something `size` metres wide.
fn level_of(size: f32, away: f32) -> f32 {
    let pixels = size / max(widened(away) * g.right.w * f32(1u + puffs.start.w), 1e-9);
    return clamp(log2(puffs.texels.x / max(pixels, 1e-3)), 0.0, puffs.texels.z);
}

// Corners of a picture in the flipbook, short of its neighbours by half a texel of that level.
fn in_book(frame: f32, corner: vec2<f32>, level: f32) -> vec2<f32> {
    let across = i32(puffs.shape.x);
    let count = across * i32(puffs.shape.y);
    let at = ((i32(frame) % count) + count) % count;
    let border = 0.5 * exp2(level) / puffs.texels.xy;
    let cell = vec2<f32>(vec2<i32>(at % across, at / across));
    return (cell + mix(border, 1.0 - border, corner)) / puffs.shape.xy;
}

@vertex
fn vs_particle(@builtin(vertex_index) index: u32, @builtin(instance_index) instance: u32) -> PuffOut {
    let at = puffs.start.x + order[puffs.start.z + instance] * 14u;
    let pos = vector(at);
    let size = points[at + 3u];
    let color = vec4<f32>(vector(at + 8u), points[at + 11u]);
    let away = dot(pos - g.eye.xyz, g.forward.xyz);
    // Fades out before it can fill the view of a camera that passes through it.
    let near = select(smoothstep(0.5 * size, 1.5 * size, away), 1.0, is_parallel());
    if (size <= 0.0 || color.a * near <= 0.0) {
        return no_puff();
    }
    let side = vec2<f32>(f32(index & 1u), f32(index >> 1u)) * 2.0 - 1.0;
    let toward = toward_eye(pos);
    var right = normalize(g.right.xyz);
    var up = normalize(g.up.xyz);
    var tall = size * points[at + 13u];
    var angle = points[at + 7u];
    switch (puffs.start.y) {
        case 1u: {      // upright
            up = vec3<f32>(0.0, 1.0, 0.0);
            right = direction(cross(up, toward), right);
        }
        case 2u: {      // along the way
            let velocity = vector(at + 4u);
            let seen = velocity - toward * dot(velocity, toward);
            up = direction(seen, up);
            right = direction(cross(up, toward), right);
            tall = tall + length(seen) * puffs.shape.z;
            angle = 0.0;
        }
        case 3u: {      // on the ground
            right = vec3<f32>(1.0, 0.0, 0.0);
            up = vec3<f32>(0.0, 0.0, -1.0);
        }
        default: {}
    }
    if (angle != 0.0) {
        let turned_right = right * cos(angle) + up * sin(angle);
        up = up * cos(angle) - right * sin(angle);
        right = turned_right;
    }
    var out: PuffOut;
    let corner = pos + right * (side.x * 0.5 * size) + up * (side.y * 0.5 * tall);
    out.clip = g.view_proj * vec4<f32>(corner, 1.0);
    out.side = side;
    out.base = vec4<f32>(color.rgb, color.a * near);
    let frame = points[at + 12u];
    let level = level_of(size, away);
    let place = vec2<f32>(side.x, -side.y) * 0.5 + 0.5;
    out.uv = vec4<f32>(in_book(floor(frame), place, level), in_book(floor(frame) + 1.0, place, level));
    out.blend = vec2<f32>(frame - floor(frame), level);
    around(&out, pos, right, up);
    return out;
}

const HAS_BEFORE: u32 = 0x40000000u;
const HAS_AFTER: u32 = 0x80000000u;

// The direction of a way as the eye sees it, across the line of sight.
fn seen_along(way: vec3<f32>, toward: vec3<f32>, other: vec3<f32>) -> vec3<f32> {
    return direction(way - toward * dot(way, toward), other);
}

// A stretch between two points of a trail. Neighbours share the direction of their common side.
@vertex
fn vs_ribbon(@builtin(vertex_index) index: u32, @builtin(instance_index) instance: u32) -> PuffOut {
    let entry = order[puffs.start.z + instance];
    let first = puffs.start.x + (entry & 0x3fffffffu) * 9u;
    let ends = array<vec3<f32>, 2>(vector(first), vector(first + 9u));
    let end = index & 1u;
    let at = first + end * 9u;
    let pos = ends[end];
    let toward = toward_eye(pos);
    let step = seen_along(ends[1] - ends[0], toward, normalize(g.right.xyz));
    var way = step;
    if (end == 0u && (entry & HAS_BEFORE) != 0u) {
        way = way + seen_along(ends[0] - vector(first - 9u), toward, step);
    }
    if (end == 1u && (entry & HAS_AFTER) != 0u) {
        way = way + seen_along(vector(first + 18u) - ends[1], toward, step);
    }
    let along = direction(way, step);
    // A side that cuts a corner at an angle has to be longer to keep the trail as wide. Not without
    // end where it turns back.
    let up = cross(toward, along) / max(dot(along, step), 0.5);
    let width = points[at + 3u];
    let across = f32(index >> 1u) * 2.0 - 1.0;
    let away = dot(pos - g.eye.xyz, g.forward.xyz);
    var out: PuffOut;
    out.clip = g.view_proj * vec4<f32>(pos + up * (across * 0.5 * width), 1.0);
    out.side = vec2<f32>(0.0, across);
    out.base = vec4<f32>(vector(at + 4u), points[at + 7u]);
    let place = vec2<f32>(points[at + 8u], 0.5 - 0.5 * across);
    out.uv = vec4<f32>(place, place);
    out.blend = vec2<f32>(0.0, level_of(max(points[first + 3u], points[first + 12u]), away));
    around(&out, 0.5 * (ends[0] + ends[1]), step, cross(toward, step));
    return out;
}

@fragment
fn fs_puff(in: PuffOut) -> @location(0) vec4<f32> {
    let square = min(dot(in.side, in.side), 1.0);
    var shown = vec4<f32>(1.0);
    if (puffs.shape.w > 0.5) {
        shown = textureSampleLevel(picture, tiled, in.uv.xy, in.blend.y);
        if (in.blend.x > 0.0) {
            shown = mix(shown, textureSampleLevel(picture, tiled, in.uv.zw, in.blend.y), in.blend.x);
        }
    } else {
        shown.a = (1.0 - square) * (1.0 - square);
    }
    if (puffs.light.w < 0.5 || puffs.shape.w < 0.5) {
        shown = vec4<f32>(shown.rgb * shown.a, shown.a);
    }
    var opacity = in.base.a;
    if (puffs.light.y > 0.0) {
        let behind = distance_of(textureLoad(depths, vec2<i32>(in.clip.xy), 0));
        opacity = opacity * clamp((behind - distance_of(in.clip.z)) / puffs.light.y, 0.0, 1.0);
    }
    shown = shown * opacity;
    var light = in.base.rgb;
    if (puffs.light.x > 0.0) {
        light = light + in.ball * sqrt(1.0 - square) + in.through * (1.0 - shown.a);
    }
    let cover = select(shown.a, 0.0, puffs.light.z > 0.5);
    return vec4<f32>(shown.rgb * light + in.haze * cover, cover);
}
