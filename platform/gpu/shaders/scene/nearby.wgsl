// Bounced light at what the picture shows, for one pixel in four. Asking the probes takes longer than
// anything else about it, and what they say hardly changes from pixel to pixel.
@group(1) @binding(0) var distances: texture_2d<f32>;
// Light on a surface that faces no way in particular, and how much of it probes know.
@group(1) @binding(1) var light_out: texture_storage_2d<rgba16float, write>;
// How much more or less a surface gets for facing each axis, as a share. In w how far away it is.
@group(1) @binding(2) var lean_out: texture_storage_2d<rgba16float, write>;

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
fn way_along(pixel: vec2<i32>, p: vec4<f32>, step: vec2<i32>, limit: vec2<i32>) -> vec3<f32> {
    let a = place(pixel + step, limit) - p;
    let b = p - place(pixel - step, limit);
    let first = any(pixel - step < vec2<i32>(0));
    let last = any(pixel + step > limit);
    return select(b.xyz, a.xyz, !last && (first || abs(a.w) < abs(b.w)));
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
    let lean = found.lean / max(length(found.lean), 1.0);
    textureStore(light_out, pixel, vec4<f32>(found.light.rgb / max(1.0 + dot(lean, face), 0.1), found.light.w));
    textureStore(lean_out, pixel, vec4<f32>(lean, p.w));
}
