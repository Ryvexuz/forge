// Light from nothing to endless as numbers below one, so that one bright sample does not outweigh all
// others, and brightness apart from colour.
fn compressed(c: vec3<f32>) -> vec3<f32> {
    let light = max(c, vec3<f32>(0.0));
    return light / (1.0 + max(light.r, max(light.g, light.b)));
}

fn expanded(c: vec3<f32>) -> vec3<f32> {
    let light = clamp(c, vec3<f32>(0.0), vec3<f32>(0.9975));
    return light / (1.0 - max(light.r, max(light.g, light.b)));
}

fn split(c: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(dot(c, vec3<f32>(0.25, 0.5, 0.25)), 0.5 * (c.r - c.b),
        dot(c, vec3<f32>(-0.25, 0.5, -0.25)));
}

fn joined(c: vec3<f32>) -> vec3<f32> {
    let rest = c.x - c.z;
    return vec3<f32>(rest + c.y, c.x + c.z, rest - c.y);
}

// What `split` gives, between 0 and 1.
fn boxed(c: vec3<f32>) -> vec3<f32> {
    return c * vec3<f32>(1.0, 0.5, 0.5) + vec3<f32>(0.0, 0.5, 0.5);
}

fn unboxed(c: vec3<f32>) -> vec3<f32> {
    return c * vec3<f32>(1.0, 2.0, 2.0) - vec3<f32>(0.0, 1.0, 1.0);
}
