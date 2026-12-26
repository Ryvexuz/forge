// How much brighter a picture is shown than its light is. What adds up is kept as light, so it does not
// trail when this changes, but how different two of them look depends on it.
fn exposure() -> f32 {
    return max(g.post.x * select(1.0, exp2(eyes.x), g.eyes.x > 0.5), 1e-6);
}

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

// Two numbers from 0 to 1 in one of 16 bits, the first in steps of 1/31.
fn both(a: f32, b: f32) -> f32 {
    return floor(a * 31.0) + 0.96 * clamp(b, 0.0, 1.0);
}

fn both_of(v: f32) -> vec2<f32> {
    return vec2<f32>(floor(v) / 31.0, fract(v) / 0.96);
}
