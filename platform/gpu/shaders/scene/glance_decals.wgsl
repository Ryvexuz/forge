// Finds where decals make things so smooth that they mirror, such as puddles, for one pixel in four. It goes by the
// depth of the picture and not by what is there, so they may lie on anything.

// How the stored depth changes by a step. It is the same everywhere on a flat surface, and at an edge one of the two
// sides belongs to something else.
fn slope_along(at: vec2<i32>, step: vec2<i32>, here: f32) -> f32 {
    let last = vec2<i32>(textureDimensions(nearest_stored)) - 1;
    let next = textureLoad(nearest_stored, min(at + step, last), 0).r - here;
    let before = here - textureLoad(nearest_stored, max(at - step, vec2<i32>(0)), 0).r;
    if (any(at + step > last)) {
        return before;
    }
    if (any(at - step < vec2<i32>(0))) {
        return next;
    }
    return select(before, next, abs(next) < abs(before));
}

fn place_at(at: vec2<i32>, stored: f32) -> vec3<f32> {
    return wished_at(vec2<u32>(at), textureDimensions(nearest_stored), distance_of(max(stored, 1e-9)));
}

@fragment
fn fs_decals(in: Quad) -> @location(0) vec4<u32> {
    let at = vec2<i32>(in.clip.xy);
    let nearest = textureLoad(nearest_stored, at, 0).r;
    let slope = vec2<f32>(slope_along(at, vec2<i32>(1, 0), nearest), slope_along(at, vec2<i32>(0, 1), nearest));
    // That was the nearest of four pixels, and this is the middle of them.
    let stored = nearest - 0.25 * (abs(slope.x) + abs(slope.y));
    let pos = place_at(at, stored);
    let dx = place_at(at + vec2<i32>(1, 0), stored + slope.x) - pos;
    let dy = place_at(at + vec2<i32>(0, 1), stored + slope.y) - pos;
    let view = toward_eye(pos);
    let across = cross(dx, dy);
    let face = across * sign(dot(across, view)) * inverseSqrt(max(dot(across, across), 1e-30));
    // What lies below is as good as not known, and shows only where the decal hardly does.
    var m = Marked(vec3<f32>(0.5), 0.0, 1.0, face, vec3<f32>(0.0));
    if (nearest > 0.0) {
        mark(&m, pos, dx, dy, face, 255u);
    }
    let nx = dpdx(m.normal);
    let ny = dpdy(m.normal);
    let spread = min(0.25 * (dot(nx, nx) + dot(ny, ny)), 0.18);
    let rough = clamp(m.roughness, 0.0, 1.0);
    let roughness = sqrt(max(sqrt(clamp(rough * rough * rough * rough + spread, 0.0, 1.0)), 1e-4));
    let table = split_at(roughness, clamp(dot(m.normal, view), 1e-3, 1.0)).xy;
    let f0 = mix(0.04, max(m.base.r, max(m.base.g, m.base.b)), clamp(m.metalness, 0.0, 1.0));
    let once = f0 * table.x + table.y;
    if (nearest <= 0.0 || roughness > GLANCE_ROUGH || once < 0.015) {
        discard;
    }
    return vec4<u32>(pack_direction(face), pack_direction(m.normal), bitcast<u32>(distance_of(stored)),
        pack2x16float(vec2<f32>(roughness, once)));
}
