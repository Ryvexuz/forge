// Bounced light at what the picture shows, for one pixel in four. Asking the probes takes longer than
// anything else about it, and what they say hardly changes from pixel to pixel.
@group(1) @binding(0) var distances: texture_2d<f32>;
// Light on a surface that faces no way in particular, and how much of it probes know.
@group(1) @binding(1) var light_out: texture_storage_2d<rgba16float, write>;
// How much more or less a surface gets for facing each axis, as a share. In w how far away it is, see `away`.
@group(1) @binding(2) var lean_out: texture_storage_2d<rgba16float, write>;
// What occlusion.wgsl has found, or a single texel.
@group(1) @binding(3) var openness: texture_2d<f32>;
@group(1) @binding(4) var<uniform> figures: Figures;
// How much of the light of the sky arrives, times whether it is that of the sky at all, and in w only the latter. That
// needs to know how the triangle itself faces, which costs the scene pass more than one more look.
@group(1) @binding(5) var part_out: texture_storage_2d<rgba16float, write>;

// For each channel how much of the light of the lamp that leads it arrives and is left to each pixel, and one more
// than the place of that lamp among those that can lead, over 255.
@group(1) @binding(6) var open_out: texture_storage_2d<rgba8unorm, write>;
@group(1) @binding(7) var lamps_out: texture_storage_2d<rgba8unorm, write>;

// What was found in the frame before, where that was another one of each two pixels next to each other.
struct Past {
    before: mat4x4<f32>,            // from places as seen from the eye to where they were in the picture
    turn: u32,                      // counts frames
    every: u32,                     // 1 when each pixel has to be found, else 2
    names: array<vec4<u32>, 16>,    // for each name of a lamp the one it has now, or 0, in 8 bits each
};
@group(1) @binding(8) var old_light: texture_2d<f32>;
@group(1) @binding(9) var old_lean: texture_2d<f32>;
@group(1) @binding(10) var old_part: texture_2d<f32>;
@group(1) @binding(11) var old_open: texture_2d<f32>;
@group(1) @binding(12) var old_lamps: texture_2d<f32>;
@group(1) @binding(13) var<uniform> past: Past;
// The same as `openness`, but without what the light of the probes knows as well. In y how much that says is open.
@group(1) @binding(14) var shade_out: texture_storage_2d<rgba16float, write>;
@group(1) @binding(15) var old_shade: texture_2d<f32>;

// The pixels that found nothing to keep. They have to be found, which takes many times as long: a few among those that
// keep theirs would hold up all that are on their way with them.
struct Late {
    count: atomic<u32>,
    pixels: array<u32>,
};
// What the card needs to know to go through the list.
struct Order {
    groups: atomic<u32>,
    y: u32,
    z: u32,
    pad: u32,
};
@group(2) @binding(0) var<storage, read_write> late: Late;
@group(2) @binding(1) var<storage, read_write> order: Order;

const FURTHEST: f32 = 60000.0;

fn place(pixel: vec2<i32>, limit: vec2<i32>) -> vec4<f32> {
    let at = clamp(pixel, vec2<i32>(0), limit);
    let z = min(textureLoad(distances, at, 0).r, FURTHEST);
    let ndc = (vec2<f32>(at) + 0.5) / vec2<f32>(limit + 1) * 2.0 - 1.0;
    let wide = widened(z);
    let across = g.right.xyz * (ndc.x * wide) - g.up.xyz * (ndc.y * wide);
    return vec4<f32>(g.eye.xyz + g.forward.xyz * z + across, z);
}

// As in occlusion.wgsl.
fn off_line(pixel: vec2<i32>, step: vec2<i32>, limit: vec2<i32>) -> f32 {
    let here = 1.0 / textureLoad(distances, pixel, 0).r;
    let next = 1.0 / textureLoad(distances, clamp(pixel + step, vec2<i32>(0), limit), 0).r;
    let after = 1.0 / textureLoad(distances, clamp(pixel + step * 2, vec2<i32>(0), limit), 0).r;
    return abs(2.0 * next - after - here);
}

fn way_along(pixel: vec2<i32>, p: vec4<f32>, step: vec2<i32>, limit: vec2<i32>) -> vec3<f32> {
    let first = any(pixel - step < vec2<i32>(0));
    let last = any(pixel + step > limit);
    if (!last && (first || off_line(pixel, step, limit) < 0.9 * off_line(pixel, -step, limit))) {
        return place(pixel + step, limit).xyz - p.xyz;
    }
    return p.xyz - place(pixel - step, limit).xyz;
}

struct Glowing {
    light: vec3<f32>,   // on the surface as it faces, as a white one sends it back
    way: vec3<f32>,     // where it comes from, as long as it is bright
    wide: f32,          // brightness times the solid angle of the source, over pi
    most: f32,          // how bright it would be on surfaces that face it
};

// Area that a lamp shows.
fn shown(light: Light) -> f32 {
    if (light.across.w > 0.5) {
        return 4.0 * length(cross(light.across.xyz, light.along.xyz));
    }
    return PI * light.size.x * light.size.x;
}

// What of the light of a round lamp arrives. On a surface that faces away from it that makes no difference, but what
// is next to it in the picture may face the lamp and be too narrow to have a pixel here. So it is that of a place in the
// air right in front of it.
fn arrives(light: Light, pos: vec3<f32>, face: vec3<f32>, turn: f32) -> f32 {
    let way = light.position.xyz - pos;
    let far = length(way);
    if (far >= light.position.w) {
        return 1.0;
    }
    // Asked for once, as pixels next to each other go both ways.
    let faces = dot(face, way) > 0.05 * far;
    return lamplight(light, select(pos + face * 0.04, pos, faces), select(way / far, face, faces), turn, 1.0);
}

// A lamp that gives less than the first share of what else arrives is not worth its shadow, and from the second on it
// counts in full. In between it fades, so that no line shows where that is.
const FAINT = vec2<f32>(0.02, 0.06);

// Adds light that arrives from `ray` to what is there. `light` is what a surface that faces it sends back.
fn arrive(out: ptr<function, Glowing>, light: vec3<f32>, ray: Ray, slant: f32, size: f32) {
    let bright = brightness(light);
    (*out).light = (*out).light + light * slant;
    (*out).way = (*out).way + ray.matte * bright;
    (*out).wide = (*out).wide + bright * min(ray.power * size / PI, 1.0);
}

// Light of small things that glow, from the lamps that stand for them. It is as soft as bounced light,
// and mirrors show the things themselves. `known` is how bright what else arrives is, to which the lamps add up one
// after the other, the strongest first.
//
// Those that lead a channel come before the others, in a loop of their own, and what is known of them is packed: with
// more than 96 registers fewer pixels can be on their way at once, see README.md.
fn from_glows(pixel: vec2<i32>, pos: vec3<f32>, face: vec3<f32>, known: f32) -> Glowing {
    var out = Glowing(vec3<f32>(0.0), vec3<f32>(0.0), 0.0, 0.0);
    let first = i32(g.mist.w);
    var total = max(known, 1e-9);
    let at = leading_at(pos);
    // One more than their places among those that can lead, and what they leave to each pixel.
    let names = pack4x8unorm(vec4<f32>(at.lamp - first + 1) / 255.0);
    let shares = pack4x8unorm(led(at));
    var opens = 0u;
    // Pictures that add up look in other places each time.
    let turn = select(0.0, turn_at(vec2<f32>(pixel)), adds_up);
    for (var k = 0u; k < 4u; k = k + 1u) {
        let name = extractBits(names, 8u * k, 8u);
        if (name == 0u) {
            continue;
        }
        let i = first + i32(name) - 1;
        let ray = local_light(lights[i], pos, face, 1.0);
        let light = lights[i].color.rgb * (ray.power / PI);
        let bright = brightness(light);
        out.most = out.most + bright;
        // Pixels may face another way than what is here, so this does not ask for how light falls on it.
        let counts = smoothstep(FAINT.x, FAINT.y, bright / total);
        if (counts <= 0.0) {
            continue;
        }
        let arrived = counts * arrives(lights[i], pos, face, turn);
        let slant = max(dot(face, ray.matte), 0.0);
        let share = f32(extractBits(shares, 8u * k, 8u)) / 255.0;
        total = total + bright * arrived * slant;
        opens = insertBits(opens, u32(arrived * share * 255.0 + 0.5), 8u * k, 8u);
        arrive(&out, light * (arrived * (1.0 - share)), ray, slant, shown(lights[i]));
    }
    textureStore(open_out, pixel, unpack4x8unorm(opens));
    textureStore(lamps_out, pixel, unpack4x8unorm(names));

    var walk = lamps_at(pos);
    if (u32(first) / 32u >= u32(g.cells.z)) {
        return out;
    }
    walk.word = walk.word + u32(first) / 32u;
    walk.bits = cells[walk.word] & (0xffffffffu << (u32(first) % 32u));
    for (var i = next_light(&walk); i >= 0; i = next_light(&walk)) {
        let k = channel_of(lights[i]);
        if (k >= 0 && extractBits(names, 8u * u32(max(k, 0)), 8u) == u32(i - first + 1)) {
            continue;
        }
        let ray = local_light(lights[i], pos, face, 1.0);
        let light = lights[i].color.rgb * (ray.power / PI);
        out.most = out.most + brightness(light);
        let slant = dot(face, ray.matte);
        let gives = brightness(light) * slant;
        let counts = smoothstep(FAINT.x, FAINT.y, gives / total);
        if (counts <= 0.0) {
            continue;
        }
        let arrived = counts * lamplight(lights[i], pos, face, -1.0, 1.0);
        total = total + gives * arrived;
        arrive(&out, light * arrived, ray, slant, shown(lights[i]));
    }
    return out;
}

// Whether no probe is anywhere near.
fn beyond(p: vec4<f32>) -> bool {
    let gap = p.xyz - g.eye.xyz;
    let last = f32(PROBE_CELLS.x) * g.probes[PROBE_GRIDS - 1].w;
    return dot(gap, gap) > last * last;
}

// All pixels, or the half of them whose turn it is: like the black fields of a chessboard, and the white ones in the
// next frame.
@compute @workgroup_size(8, 8)
fn cs_nearby(@builtin(global_invocation_id) id: vec3<u32>) {
    let limit = vec2<i32>(textureDimensions(distances)) - 1;
    let pixel = vec2<i32>(id.xy);
    if (past.every == 1u) {
        find(pixel, limit);
    } else {
        find(vec2<i32>(pixel.x * 2 + ((pixel.y + i32(past.turn)) & 1), pixel.y), limit);
    }
}

// The other half. They keep what the frame before has found for the same surface.
@compute @workgroup_size(8, 8)
fn cs_again(@builtin(global_invocation_id) id: vec3<u32>) {
    let limit = vec2<i32>(textureDimensions(distances)) - 1;
    let pixel = vec2<i32>(vec2<i32>(id.xy).x * 2 + ((i32(id.y) + i32(past.turn) + 1) & 1), i32(id.y));
    if (any(pixel > limit) || kept(pixel, limit)) {
        return;
    }
    let i = atomicAdd(&late.count, 1u);
    late.pixels[i] = u32(pixel.x) | (u32(pixel.y) << 16u);
    if (i % 64u == 0u) {
        atomicAdd(&order.groups, 1u);
    }
}

@compute @workgroup_size(64)
fn cs_late(@builtin(global_invocation_id) id: vec3<u32>) {
    if (id.x >= atomicLoad(&late.count)) {
        return;
    }
    let pixel = late.pixels[id.x];
    find(vec2<i32>(vec2<u32>(pixel & 0xffffu, pixel >> 16u)), vec2<i32>(textureDimensions(distances)) - 1);
}

// Takes what is known of a place from the last frame, if that has found it. What it had taken from the one before
// itself does not count, so nothing gets older than that.
fn kept(pixel: vec2<i32>, limit: vec2<i32>) -> bool {
    let p = place(pixel, limit);
    // What figures keep away moves along with them.
    if (beyond(p) || by_figures(p.xyz)) {
        return false;
    }
    let then = past.before * vec4<f32>(p.xyz - g.eye.xyz, 1.0);
    if (then.w <= 0.0) {
        return false;
    }
    let at = (then.xy / then.w * vec2<f32>(0.5, -0.5) + 0.5) * vec2<f32>(limit + 1);
    var cell = vec2<i32>(floor(at));
    let off = at - floor(at) - 0.5;
    if (((cell.x + cell.y + i32(past.turn)) & 1) == 0) {
        if (abs(off.x) > abs(off.y)) {
            cell.x = cell.x + select(1, -1, off.x < 0.0);
        } else {
            cell.y = cell.y + select(1, -1, off.y < 0.0);
        }
    }
    if (any(cell < vec2<i32>(0)) || any(cell > limit)) {
        return false;
    }
    // How far away this surface was there.
    let step = vec2<f32>(cell) + 0.5 - at;
    let dx = way_along(pixel, p, vec2<i32>(1, 0), limit);
    let dy = way_along(pixel, p, vec2<i32>(0, 1), limit);
    let there = past.before * vec4<f32>(p.xyz - g.eye.xyz + dx * step.x + dy * step.y, 1.0);
    let lean = textureLoad(old_lean, cell, 0);
    if (abs(abs(lean.w) - there.w) > 0.01 * there.w + 0.01) {
        return false;
    }
    let old = vec4<u32>(textureLoad(old_lamps, cell, 0) * 255.0 + 0.5);
    var names = vec4<u32>(0u);
    for (var k = 0; k < 4; k = k + 1) {
        let name = old[k];
        names[k] = extractBits(past.names[name / 16u][(name / 4u) % 4u], 8u * (name % 4u), 8u);
        if (name > 0u && names[k] == 0u) {
            return false;
        }
    }
    let light = textureLoad(old_light, cell, 0);
    textureStore(light_out, pixel, light);
    shaded(pixel, textureLoad(old_shade, cell, 0).y, light.w);
    textureStore(lean_out, pixel, lean);
    textureStore(part_out, pixel, textureLoad(old_part, cell, 0));
    textureStore(open_out, pixel, textureLoad(old_open, cell, 0));
    textureStore(lamps_out, pixel, vec4<f32>(names) / 255.0);
    return true;
}

// Probes stand next to walls and below tables too, and what those keep away is not in their light. Only what is left of
// that is for corners and gaps to take. `free` is what probes know to be open, and `known` how much they know at all.
fn shaded(pixel: vec2<i32>, free: f32, known: f32) -> f32 {
    var shade = vec4<f32>(1.0);
    if (g.finish.y > 0.0) {
        shade = textureLoad(openness, pixel, 0);
        shade.r = mix(shade.r, min(shade.r / max(free, 0.05), 1.0), known);
    }
    textureStore(shade_out, pixel, vec4<f32>(shade.r, free, shade.ba));
    return shade.r;
}

fn find(pixel: vec2<i32>, limit: vec2<i32>) {
    if (any(pixel > limit)) {
        return;
    }
    let p = place(pixel, limit);
    if (beyond(p)) {
        textureStore(light_out, pixel, vec4<f32>(0.0));
        textureStore(part_out, pixel, vec4<f32>(0.0));
        textureStore(lean_out, pixel, halved(vec4<f32>(0.0, 0.0, 0.0, p.w)));
        textureStore(open_out, pixel, vec4<f32>(0.0));
        textureStore(lamps_out, pixel, vec4<f32>(0.0));
        shaded(pixel, 1.0, 0.0);
        return;
    }
    let dx = way_along(pixel, p, vec2<i32>(1, 0), limit);
    let dy = way_along(pixel, p, vec2<i32>(0, 1), limit);
    let view = toward_eye(p.xyz);
    var face = cross(dx, dy);
    face = face / max(length(face), 1e-12);
    face = face * select(-1.0, 1.0, dot(face, view) > 0.0);
    var found = probed(p.xyz, face, face, view);
    found.light = vec4<f32>(mended(found, face, hemisphere(face, 1.0)), found.light.w);
    var lean = found.lean / max(length(found.lean), 1.0);
    var light = found.light;
    let gaps = shaded(pixel, found.free, light.w);
    var narrow = 0.0;
    let glows = from_glows(pixel, p.xyz, face, brightness(light.rgb));
    var away = p.w;
    // The edge of a low step can be thinner than a pixel here and face any way, and the light of small things
    // often comes in low. What it says is of little use to the pixels next to it, and a distance below zero says so.
    let torn = min(off_line(pixel, vec2<i32>(1, 0), limit), off_line(pixel, vec2<i32>(-1, 0), limit))
        + min(off_line(pixel, vec2<i32>(0, 1), limit), off_line(pixel, vec2<i32>(0, -1), limit));
    if (torn * p.w * p.w > 0.002 + 0.0004 * p.w && glows.most > 0.1 * brightness(light.rgb) + 0.001) {
        away = -p.w;
    }
    if (glows.light.r + glows.light.g + glows.light.b > 0.0) {
        // Where probes know little, `surrounding_near` takes that much less of it.
        light.w = max(light.w, 0.05);
        let more = glows.light / light.w;
        let known = brightness(light.rgb) / max(1.0 + dot(lean, face), 0.1);
        let way = lean * known + glows.way / light.w;
        let all = brightness(light.rgb + more);
        lean = way / max(all - dot(way, face), max(length(way), 1e-9));
        light = vec4<f32>(light.rgb + more, light.w);
        // Only where all of the light comes from one side is there room for how wide that is.
        narrow = (1.0 - glows.wide / max(length(glows.way), 1e-9)) * smoothstep(0.85, 1.0, length(lean));
    }
    let around = figures_at(p.xyz);
    if (around != 0u) {
        // Light from one direction makes probes lean by two, and one times its way is a quarter of what it gives.
        let share = 1.0 / max(light.w, 1e-3);
        let even = brightness(found.light.rgb) / max(1.0 + dot(found.lean / max(length(found.lean), 1.0), face), 0.1);
        let single = 0.25 * share * glows.way;
        let all = max(even + length(single), 1e-9);
        let mean = (0.5 * even * found.lean + single) / all;
        var open = past_figures(around, p.xyz, face, mean, all / max(brightness(light.rgb), 1e-9));
        // Of what the picture shows of them, the gaps between things know already.
        open = min(open / clamp(mix(1.0, gaps, g.finish.y), 0.05, 1.0), 1.0);
        light = vec4<f32>(light.rgb * open, light.w);
    }
    let even = light.rgb / max(1.0 + dot(lean, face), 0.1);
    // How much of what the open sky gives without anything in front of it.
    let part = even * max(1.0 + dot(lean, face), 0.05) / max(hemisphere(face, 1.0), vec3<f32>(1e-6));
    let sky = light.w * smoothstep(0.6, 0.9, found.sky);
    textureStore(light_out, pixel, vec4<f32>(even, light.w));
    // Already times whether it is the sky, as the share says nothing where it is not, and texels are blended.
    textureStore(part_out, pixel, vec4<f32>(part, 1.0) * sky);
    textureStore(lean_out, pixel, halved(vec4<f32>(lean * (1.0 + max(narrow, 0.0)), away)));
}
