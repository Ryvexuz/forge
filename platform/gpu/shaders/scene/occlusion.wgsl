@group(0) @binding(0) var<uniform> g: Globals;
@group(0) @binding(1) var distances: texture_2d<f32>;

// How far around corners and gaps count, in metres. Bounced light knows of what is further away.
const RADIUS: f32 = 1.5;
// What is nearer than this part of that counts in full.
const FULL: f32 = 0.6;
const SLICES: i32 = 2;
const STEPS: i32 = 6;       // to each side
const SUN_STEPS: i32 = 14;
const PI: f32 = 3.14159265;

fn limit() -> vec2<i32> {
    return vec2<i32>(textureDimensions(distances)) - 1;
}

// View-space position: right, up, and distance along the view.
fn position(pixel: vec2<i32>) -> vec3<f32> {
    let at = clamp(pixel, vec2<i32>(0), limit());
    let z = textureLoad(distances, at, 0).r;
    let ndc = (vec2<f32>(at) + 0.5) / vec2<f32>(limit() + 1) * 2.0 - 1.0;
    let wide = vec2<f32>(length(g.right.xyz), -length(g.up.xyz)) * widened(z);
    return vec3<f32>(ndc * wide, z);
}

// The way to the next pixel, from the one or the other side. Seen from the flatter one both lie on the
// same surface. Past the border of the picture there is none.
fn way_along(pixel: vec2<i32>, p: vec3<f32>, step: vec2<i32>) -> vec3<f32> {
    let a = position(pixel + step) - p;
    let b = p - position(pixel - step);
    let first = any(pixel - step < vec2<i32>(0));
    let last = any(pixel + step > limit());
    return select(b, a, !last && (first || abs(a.z) < abs(b.z)));
}

// Where a place in the view is among the pixels.
fn pixel_of(p: vec3<f32>) -> vec2<f32> {
    let wide = vec2<f32>(length(g.right.xyz), -length(g.up.xyz)) * widened(p.z);
    return (p.xy / wide * 0.5 + 0.5) * vec2<f32>(limit() + 1);
}

// Share of the light from above a surface, more from where it faces, that comes through between two
// horizons. All angles are from the eye, that of the normal too.
fn between(horizon: f32, normal: f32) -> f32 {
    return 0.25 * (cos(normal) + 2.0 * horizon * sin(normal) - cos(2.0 * horizon - normal));
}

// How much of its surroundings a surface sees (Jimenez et al. 2016, "Practical realtime strategies for
// accurate indirect occlusion"): in each slice through the eye and the surface, how high things rise to
// both sides.
fn openness(pixel: vec2<i32>, p: vec3<f32>, n: vec3<f32>, eye: vec3<f32>, turn: vec2<f32>) -> f32 {
    let reach = min(0.5 * RADIUS / (widened(p.z) * g.right.w), 0.5 * f32(limit().y + 1));
    var open = 0.0;
    for (var i = 0; i < SLICES; i = i + 1) {
        let angle = (f32(i) + turn.x) * PI / f32(SLICES);
        let across = vec3<f32>(cos(angle), sin(angle), 0.0);
        let way = across - eye * dot(across, eye);
        let axis = normalize(cross(way, eye));
        let flat = n - axis * dot(n, axis);
        let size = max(length(flat), 1e-4);
        let lean = sign(dot(way, flat)) * acos(clamp(dot(flat, eye) / size, -1.0, 1.0));
        for (var side = -1.0; side < 2.0; side = side + 2.0) {
            // As far down as the surface itself lets light come from.
            let lowest = cos(lean + side * 0.5 * PI);
            var highest = lowest;
            for (var k = 0; k < STEPS; k = k + 1) {
                let r = (f32(k) + turn.y) / f32(STEPS);
                let off = vec2<f32>(across.x, -across.y) * (side * (r * r * reach + 1.0));
                let v = position(pixel + vec2<i32>(round(off))) - p;
                let long = max(length(v), 1e-5);
                let counts = clamp((RADIUS - long) / (RADIUS * (1.0 - FULL)), 0.0, 1.0);
                highest = max(highest, mix(lowest, dot(v, eye) / long, counts));
            }
            open = open + size * between(side * acos(clamp(highest, -1.0, 1.0)), lean);
        }
    }
    return clamp(open / f32(SLICES), 0.0, 1.0);
}

// Whether something small stands between a surface and the sun, which the shadow maps are too coarse for or
// hold off to keep surfaces from shading themselves.
fn sun_open(p: vec3<f32>, n: vec3<f32>, turn: f32) -> f32 {
    let sun = vec3<f32>(dot(g.sun_dir.xyz, normalize(g.right.xyz)), dot(g.sun_dir.xyz, normalize(g.up.xyz)),
        dot(g.sun_dir.xyz, g.forward.xyz));
    if (max(g.sun_color.r, max(g.sun_color.g, g.sun_color.b)) <= 0.0 || dot(n, sun) <= 0.0) {
        return 1.0;
    }
    let far = looks_away(p.z);
    let long = min(0.25 + 0.02 * far, 1.5);
    let start = p + n * (0.002 + 0.001 * far);
    // Thicker things could be anything behind what is seen of them.
    let thick = 0.05 + 0.3 * long;
    for (var i = 0; i < SUN_STEPS; i = i + 1) {
        let t = (f32(i) + turn) / f32(SUN_STEPS);
        let at = start + sun * (t * t * long);
        let there = vec2<i32>(floor(pixel_of(at)));
        if (any(there < vec2<i32>(0)) || any(there > limit())) {
            break;
        }
        let behind = at.z - textureLoad(distances, there, 0).r;
        if (behind > 0.001 * far && behind < thick) {
            // What is at the end of the way would come and go.
            return smoothstep(0.7, 1.0, t);
        }
    }
    return 1.0;
}

// For one pixel in four. Red is the open share of the hemisphere, green the distance it belongs to, and blue
// how much of the sun small things leave.
@fragment
fn fs_occlusion(in: Quad) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(in.clip.xy);
    let p = position(pixel);
    if (looks_away(p.z) > 150.0) {
        return vec4<f32>(1.0, p.z, 1.0, 1.0);
    }
    let dx = way_along(pixel, p, vec2<i32>(1, 0));
    let dy = way_along(pixel, p, vec2<i32>(0, 1));
    let eye = select(-normalize(p), vec3<f32>(0.0, 0.0, -1.0), is_parallel());
    var n = normalize(cross(dx, dy));
    n = n * select(1.0, -1.0, dot(n, eye) < 0.0);

    // Sixteen rotations in a tile of four by four. The blur averages exactly one tile.
    let cell = pixel & vec2<i32>(3);
    let turn = f32((cell.x * 5 + cell.y * 3 + (cell.x ^ cell.y) * 6) & 15) / 16.0;
    let other = fract(turn * 7.0 + 0.5 / 16.0);
    return vec4<f32>(openness(pixel, p, n, eye, vec2<f32>(turn, other)), p.z, sun_open(p, n, other), 1.0);
}
