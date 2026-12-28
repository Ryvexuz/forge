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
// See `from_sky`. It needs to know how the triangle itself faces, which costs the scene pass more than one more look.
@group(1) @binding(5) var part_out: texture_storage_2d<rgba16float, write>;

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
    if (!last && (first || off_line(pixel, step, limit) < off_line(pixel, -step, limit))) {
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

// Light of small things that glow, from the lamps that stand for them. It is as soft as bounced light,
// and mirrors show the things themselves.
fn from_glows(pos: vec3<f32>, face: vec3<f32>) -> Glowing {
    var out = Glowing(vec3<f32>(0.0), vec3<f32>(0.0), 0.0, 0.0);
    let first = u32(g.cells.w);
    var walk = lamps_at(pos);
    if (first / 32u >= u32(g.cells.z)) {
        return out;
    }
    walk.word = walk.word + first / 32u;
    walk.bits = cells[walk.word] & (0xffffffffu << (first % 32u));
    for (var i = next_light(&walk); i >= 0; i = next_light(&walk)) {
        let ray = local_light(lights[i], pos, face, 1.0);
        let slant = dot(face, ray.matte);
        // What it would give to a surface that faces it.
        let light = lights[i].color.rgb * (ray.power / PI);
        out.most = out.most + brightness(light);
        if (max(light.r, max(light.g, light.b)) * slant < 1e-4) {
            continue;
        }
        let open = lamplight(lights[i], pos, face, -1.0, 1.0);
        out.light = out.light + light * (slant * open);
        let bright = brightness(light) * open;
        out.way = out.way + ray.matte * bright;
        out.wide = out.wide + bright * min(ray.power * shown(lights[i]) / PI, 1.0);
    }
    return out;
}

@compute @workgroup_size(8, 8)
fn cs_nearby(@builtin(global_invocation_id) id: vec3<u32>) {
    let limit = vec2<i32>(textureDimensions(distances)) - 1;
    let pixel = vec2<i32>(id.xy);
    if (any(pixel > limit)) {
        return;
    }
    let p = place(pixel, limit);
    let gap = p.xyz - g.eye.xyz;
    let last = f32(PROBE_CELLS.x) * g.probes[PROBE_GRIDS - 1].w;
    if (dot(gap, gap) > last * last) {
        textureStore(light_out, pixel, vec4<f32>(0.0));
        textureStore(part_out, pixel, vec4<f32>(0.0));
        textureStore(lean_out, pixel, vec4<f32>(0.0, 0.0, 0.0, p.w));
        return;
    }
    let dx = way_along(pixel, p, vec2<i32>(1, 0), limit);
    let dy = way_along(pixel, p, vec2<i32>(0, 1), limit);
    let view = toward_eye(p.xyz);
    var face = cross(dx, dy);
    face = face / max(length(face), 1e-12);
    face = face * select(-1.0, 1.0, dot(face, view) > 0.0);
    let found = probed(p.xyz, face, face, view);
    var lean = found.lean / max(length(found.lean), 1.0);
    var light = found.light;
    var narrow = 0.0;
    let glows = from_glows(p.xyz, face);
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
        if (g.finish.y > 0.0 && textureDimensions(openness).x > 1u) {
            open = min(open / clamp(mix(1.0, textureLoad(openness, pixel, 0).r, g.finish.y), 0.05, 1.0), 1.0);
        }
        light = vec4<f32>(light.rgb * open, light.w);
    }
    let even = light.rgb / max(1.0 + dot(lean, face), 0.1);
    let part = from_sky(even, lean, face);
    textureStore(light_out, pixel, vec4<f32>(even, light.w));
    textureStore(part_out, pixel, vec4<f32>(min(part.rgb, vec3<f32>(100.0)), light.w * part.w));
    textureStore(lean_out, pixel, vec4<f32>(lean * (1.0 + max(narrow, 0.0)), away));
}
