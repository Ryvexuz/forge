@group(0) @binding(0) var<uniform> g: Globals;
@group(0) @binding(1) var distances: texture_2d<f32>;
@group(0) @binding(2) var<storage, read> lights: array<Light>;
@group(0) @binding(3) var<storage, read> cells: array<u32>;
@group(0) @binding(4) var<uniform> figures: Figures;

// How far around corners and gaps count, in metres. Bounced light knows of what is further away.
const RADIUS: f32 = 1.5;
// What is nearer than this part of that counts in full.
const FULL: f32 = 0.6;
// How thick things are, and how much thicker for each metre between them and the surface.
const THICK: f32 = 0.25;
const THICKER: f32 = 0.6;
const TOPS: f32 = 0.3;
const SLICES: i32 = 2;
// Whether pictures add up. Then each looks along one of the slices, and the next two along the other.
override adds_up: bool = false;
const STEPS: i32 = 6;       // to each side
const WAY_STEPS: i32 = 14;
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

// How far off a pixel is from where the two next to it on one side lead. Along a flat surface one over the
// distance grows evenly, however steeply it is seen.
fn off_line(pixel: vec2<i32>, step: vec2<i32>) -> f32 {
    let here = 1.0 / textureLoad(distances, pixel, 0).r;
    let next = 1.0 / textureLoad(distances, clamp(pixel + step, vec2<i32>(0), limit()), 0).r;
    let after = 1.0 / textureLoad(distances, clamp(pixel + step * 2, vec2<i32>(0), limit()), 0).r;
    return abs(2.0 * next - after - here);
}

// The way to the next pixel, from the side where that lies on the same surface. With the nearer of both a step in
// the ground far away would make its edge look steep. Past the border of the picture there is none. Where both sides
// are as good, as in the middle of something three pixels wide, it is always the same one: rounding would choose.
fn way_along(pixel: vec2<i32>, p: vec3<f32>, step: vec2<i32>) -> vec3<f32> {
    let first = any(pixel - step < vec2<i32>(0));
    let last = any(pixel + step > limit());
    if (!last && (first || off_line(pixel, step) < 0.9 * off_line(pixel, -step))) {
        return position(pixel + step) - p;
    }
    return p - position(pixel - step);
}

// Where a place in the view is among the pixels.
fn pixel_of(p: vec3<f32>) -> vec2<f32> {
    let wide = vec2<f32>(length(g.right.xyz), -length(g.up.xyz)) * widened(p.z);
    return (p.xy / wide * 0.5 + 0.5) * vec2<f32>(limit() + 1);
}

// The angle with a cosine from 0 to 1 or, below zero, what is missing to half a turn, less than 0.0005 off.
fn angle_of(cosine: vec2<f32>) -> vec2<f32> {
    let x = abs(cosine);
    let up = sqrt(max(1.0 - x, vec2<f32>(0.0))) * (((-0.0187293 * x + 0.0742610) * x - 0.2121144) * x + 1.5707288);
    return select(PI - up, up, cosine >= vec2<f32>(0.0));
}

// Share of the light from above a surface, more from where it faces, that comes from between the eye and a
// horizon. All angles are from the eye, that of the normal too.
fn between(horizon: f32, normal: f32) -> f32 {
    return 0.25 * (cos(normal) + 2.0 * horizon * sin(normal) - cos(2.0 * horizon - normal));
}

// How much of its surroundings a surface sees (Jimenez et al. 2016, "Practical realtime strategies for accurate
// indirect occlusion"): in each slice through the eye and the surface, what lies to both sides. The picture shows the
// front of things. Each counts as so thick, and light comes in behind it (Therrien et al. 2023, "Screen Space Indirect
// Lighting with Visibility Bitmask"). A bit stands for a 32nd of the light of a slice.
fn openness(pixel: vec2<i32>, p: vec3<f32>, n: vec3<f32>, eye: vec3<f32>, turn: vec2<f32>) -> f32 {
    let reach = min(0.5 * RADIUS / (widened(p.z) * g.right.w), 0.5 * f32(limit().y + 1));
    // `position`, with all that is the same for each step worked out once.
    let last = limit();
    let wide = vec2<f32>(length(g.right.xyz), -length(g.up.xyz));
    let each = 2.0 * wide / vec2<f32>(last + 1);
    let corner = 0.5 * each - wide;
    var open = 0.0;
    // Half of the pixels take the one and half the other. The light nearby keeps every second pixel for a picture, so a
    // pixel changes after two.
    let first = (pixel.x + pixel.y + i32(g.shift.z / 11.176476)) & 1;
    for (var k = 0; k < select(SLICES, 1, adds_up); k = k + 1) {
        let i = select(k, first, adds_up);
        let angle = (f32(i) + turn.x) * PI / f32(SLICES);
        let across = vec3<f32>(cos(angle), sin(angle), 0.0);
        let way = across - eye * dot(across, eye);
        let axis = normalize(cross(way, eye));
        let flat = n - axis * dot(n, axis);
        let size = max(length(flat), 1e-4);
        let lean = sign(dot(way, flat)) * acos(clamp(dot(flat, eye) / size, -1.0, 1.0));
        let low = between(lean - 0.5 * PI, lean);
        let all = low + between(lean + 0.5 * PI, lean);
        let normal = vec2<f32>(cos(lean), sin(lean));
        // In 32nds.
        let whole = 32.0 / all;
        var shut = 0u;
        for (var side = -1.0; side < 2.0; side = side + 2.0) {
            // As far down as the surface itself lets light come from.
            let lowest = -side * normal.y;
            // Rounded to the next 32nd. Steps seldom meet the very top of a thing, so its front goes a little further.
            let start = low * whole + 0.5 - vec2<f32>(side * TOPS, 0.0);
            for (var s = 0; s < STEPS; s = s + 1) {
                let r = (f32(s) + turn.y) / f32(STEPS);
                let off = vec2<f32>(across.x, -across.y) * (side * (r * r * reach + 1.0));
                let at = clamp(pixel + vec2<i32>(round(off)), vec2<i32>(0), last);
                let z = textureLoad(distances, at, 0).r;
                let v = vec3<f32>((vec2<f32>(at) * each + corner) * widened(z), z) - p;
                let long2 = max(dot(v, v), 1e-10);
                let long = sqrt(long2);
                let counts = clamp((RADIUS - long) / (RADIUS * (1.0 - FULL)), 0.0, 1.0);
                if (counts <= 0.0) {
                    continue;
                }
                // How far towards the eye its front is, and its back.
                let thick = THICK + THICKER * long;
                let front = dot(v, eye);
                let back = front - thick;
                let back2 = max(long2 - thick * (front + back), 1e-10);
                let ends = max(vec2<f32>(front, back) * inverseSqrt(vec2<f32>(long2, back2)), vec2<f32>(lowest));
                // `between` for both horizons, from their cosines.
                let c = clamp(mix(vec2<f32>(lowest), ends, counts), vec2<f32>(-1.0), vec2<f32>(1.0));
                let turned = 2.0 * c * c;
                let past = normal.x * (2.0 - turned)
                    + side * normal.y * 2.0 * (angle_of(c) - c * sqrt(1.0 - 0.5 * turned));
                let bits = vec2<u32>(clamp(start + side * 0.25 * whole * past, vec2<f32>(0.0), vec2<f32>(32.0)));
                let first = min(bits.x, bits.y);
                let count = max(bits.x, bits.y) - first;
                if (count > 0u) {
                    shut = shut | ((0xffffffffu >> (32u - count)) << first);
                }
            }
        }
        open = open + size * all * (1.0 - f32(countOneBits(shut)) / 32.0);
    }
    // A slice alone can be worth more than one. The blur takes them together.
    return select(clamp(open / f32(SLICES), 0.0, 1.0), max(open, 0.0), adds_up);
}

// How much of the light from a direction gets past what the picture shows within `long` metres.
fn way_open(p: vec3<f32>, n: vec3<f32>, dir: vec3<f32>, long: f32, turn: f32) -> f32 {
    let far = looks_away(p.z);
    let start = p + n * (0.002 + 0.001 * far);
    // Thicker things could be anything behind what is seen of them.
    let thick = 0.05 + 0.3 * long;
    for (var i = 0; i < WAY_STEPS; i = i + 1) {
        let t = (f32(i) + turn) / f32(WAY_STEPS);
        let at = start + dir * (t * t * long);
        if (at.z <= 0.0) {
            break;
        }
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

fn to_view(dir: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(dot(dir, normalize(g.right.xyz)), dot(dir, normalize(g.up.xyz)),
        dot(dir, g.forward.xyz));
}

// Whether something small stands between a surface and the sun, which the shadow maps are too coarse for or
// hold off to keep surfaces from shading themselves.
fn sun_open(p: vec3<f32>, n: vec3<f32>, turn: f32) -> f32 {
    let sun = to_view(g.sun_dir.xyz);
    if (max(g.sun_color.r, max(g.sun_color.g, g.sun_color.b)) <= 0.0 || dot(n, sun) <= 0.0) {
        return 1.0;
    }
    return way_open(p, n, sun, min(0.25 + 0.02 * looks_away(p.z), 1.5), turn);
}

// How much of the light of lamps without shadow maps gets past figures and what is close to a surface. For the
// latter only the way to the brightest there is looked at, so the more of them are alike the less one sees of it.
fn lamps_open(p: vec3<f32>, n: vec3<f32>, turn: vec2<f32>) -> f32 {
    let far = looks_away(p.z);
    if (g.cells.z == 0.0 || far > 60.0) {
        return 1.0;
    }
    let pos = g.eye.xyz + normalize(g.right.xyz) * p.x + normalize(g.up.xyz) * p.y + g.forward.xyz * p.z;
    let face = normalize(g.right.xyz) * n.x + normalize(g.up.xyz) * n.y + g.forward.xyz * n.z;
    let around = figures_at(pos);
    var sum = 0.0;
    var left = 0.0;
    var most = 0.0;
    var past = 1.0;
    var way = vec4<f32>(0.0);
    var walk = lamps_at(pos);
    for (var i = next_lamp(&walk); i >= 0; i = next_lamp(&walk)) {
        let place = lights[i].position;
        let size = lights[i].size;
        let d = place.xyz - pos;
        let dist2 = max(dot(d, d), 1e-6);
        let x = dist2 / (place.w * place.w);
        let above = dot(d, face);
        if (x >= 1.0 || above <= 0.0) {
            continue;
        }
        let l = d * inverseSqrt(dist2);
        let axis = lights[i].axis;
        var cone = clamp((dot(-l, axis.xyz) - lights[i].color.w) * axis.w, 0.0, 1.0);
        if (lights[i].across.w > 0.5) {
            cone = sqrt(max(dot(-l, axis.xyz), 0.0));
        }
        let color = lights[i].color.rgb;
        let light = max(color.r, max(color.g, color.b)) * cone * cone * (1.0 - x * x) * (1.0 - x * x)
            * dot(l, face) / max(dist2, size.x * size.x);
        if (size.y < 0.0) {
            var open = 1.0;
            // A shadow in little of the light does not show.
            if (around != 0u && light > 0.06 * sum) {
                open = lamp_past_figures(around, pos, face, d, size.x);
            }
            sum = sum + light;
            left = left + light * open;
            if (light > most) {
                most = light;
                past = open;
                way = vec4<f32>(d, size.x);
            }
        }
    }
    if (most <= 0.0) {
        return 1.0;
    }
    // Another part of the lamp for each pixel in a tile, whose mean has soft edges.
    let dist = length(way.xyz);
    let dir = way.xyz / dist;
    let side = normalize(cross(dir, select(vec3<f32>(0.0, 1.0, 0.0), vec3<f32>(1.0, 0.0, 0.0), abs(dir.y) > 0.9)));
    let angle = turn.y * 2.0 * PI;
    let aim = way.xyz + (side * cos(angle) + cross(dir, side) * sin(angle)) * (way.w * sqrt(turn.x));
    let long = min(0.6 + 0.04 * far, dist - way.w);
    if (long <= 0.0) {
        return left / sum;
    }
    let open = way_open(p, n, to_view(normalize(aim)), long, turn.x);
    return max(left - most * max(past - open, 0.0), 0.0) / sum;
}

// For one pixel in four. Red is the open share of the hemisphere, green the distance it belongs to, and the
// others how much small things leave of the sun and of lamps.
@fragment
fn fs_occlusion(in: Quad) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(in.clip.xy);
    let p = position(pixel);
    if (looks_away(p.z) > 150.0) {
        return halved(vec4<f32>(1.0, p.z, 1.0, 1.0));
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
    return halved(vec4<f32>(openness(pixel, p, n, eye, vec2<f32>(turn, other)), p.z, sun_open(p, n, other),
        lamps_open(p, n, vec2<f32>(other, turn))));
}
