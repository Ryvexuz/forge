// What differs between a camera, whose rays meet in the eye, and a parallel view. Needs the globals
// as `g`.
fn is_parallel() -> bool {
    return g.lens.x > 0.5;
}

// Everything shows its own colour, without light.
fn is_flat() -> bool {
    return g.lens.w > 0.5;
}

// Distance along the view of a stored depth.
fn distance_of(depth: f32) -> f32 {
    if (is_parallel()) {
        return (1.0 - 2.0 * depth) * g.lens.z;
    }
    return g.up.w / max(depth, 1e-7);
}

fn toward_eye(pos: vec3<f32>) -> vec3<f32> {
    if (is_parallel()) {
        return -g.forward.xyz;
    }
    let ray = g.eye.xyz - pos;
    return ray / max(length(ray), 1e-4);
}

// How far away something looks. A parallel view shows everything as large as a camera shows what
// is this far from it.
fn looks_away(dist: f32) -> f32 {
    return select(dist, g.lens.y, is_parallel());
}

// How much wider than one metre away the view is at a distance.
fn widened(dist: f32) -> f32 {
    return select(dist, 1.0, is_parallel());
}

// The number of 16 bits that is closest. Some cards cut off what a texture of half floats cannot hold and others
// round it. Where they cut, the last bit of a distance of 20 metres moves what is stored by 1.6 centimetres.
fn halved(v: vec4<f32>) -> vec4<f32> {
    return bitcast<vec4<f32>>((bitcast<vec4<u32>>(v) + 0x1000u) & vec4<u32>(0xffffe000u));
}
