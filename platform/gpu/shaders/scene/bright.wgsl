// Light in one number: nine bits for each colour, and five for how bright all of them are.
fn pack_bright(light: vec3<f32>) -> u32 {
    let most = min(max(light.r, max(light.g, light.b)), 65000.0);
    if (!(most > 1e-4)) {
        return 0u;
    }
    let exponent = floor(log2(most)) + 1.0;
    let q = vec3<u32>(min(max(light, vec3<f32>(0.0)) * exp2(9.0 - exponent) + 0.5, vec3<f32>(511.0)));
    return q.x | (q.y << 9u) | (q.z << 18u) | (u32(exponent + 15.0) << 27u);
}

fn unpack_bright(bits: u32) -> vec3<f32> {
    let q = vec3<f32>(vec3<u32>(bits, bits >> 9u, bits >> 18u) & vec3<u32>(511u));
    return q * exp2(f32(bits >> 27u) - 24.0);
}
