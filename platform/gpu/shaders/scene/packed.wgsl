// Directions of model vertices: octahedral, two numbers of 16 bits. The lowest bit of a tangent
// says which way its bitangent points.
fn unpack_direction(bits: u32) -> vec3<f32> {
    let e = unpack2x16snorm(bits);
    var n = vec3<f32>(e.x, 1.0 - abs(e.x) - abs(e.y), e.y);
    let t = max(-n.y, 0.0);
    n.x = n.x - select(-t, t, n.x >= 0.0);
    n.z = n.z - select(-t, t, n.z >= 0.0);
    return normalize(n);
}

fn pack_direction(v: vec3<f32>) -> u32 {
    let e = v / max(abs(v.x) + abs(v.y) + abs(v.z), 1e-20);
    let folded = (1.0 - abs(e.zx)) * select(vec2<f32>(-1.0), vec2<f32>(1.0), e.xz >= vec2<f32>(0.0));
    return pack2x16snorm(select(e.xz, folded, e.y < 0.0));
}

fn unpack_tangent(bits: u32) -> vec4<f32> {
    return vec4<f32>(unpack_direction(bits), select(1.0, -1.0, (bits & 1u) == 1u));
}

fn pack_tangent(v: vec4<f32>) -> u32 {
    return (pack_direction(v.xyz) & ~1u) | select(0u, 1u, v.w < 0.0);
}
