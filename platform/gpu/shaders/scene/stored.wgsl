// Rounds light to what the compact format can hold, up or down at random in proportion. The format cuts the rest off,
// so without this skies and plain walls would band and every pass would lose about half a step. Mantissas have 6 bits,
// and 5 for blue. Below 1 / 16384, as in moonlight, steps no longer get smaller with the light.
fn stored(color: vec3<f32>, at: vec2<f32>) -> vec3<f32> {
    if (g.forward.w < 0.5) {
        return color;
    }
    let light = clamp(color, vec3<f32>(0.0), vec3<f32>(60000.0));
    let noise = fract(52.9829189 * fract(dot(floor(at) + g.shift.z, vec2<f32>(0.06711056, 0.00583715))));
    let step = vec3<u32>(1u << 17u, 1u << 17u, 1u << 18u);
    let up = bitcast<vec3<u32>>(light) + vec3<u32>(noise * vec3<f32>(step));
    let fine = vec3<f32>(1048576.0, 1048576.0, 524288.0);
    return select(bitcast<vec3<f32>>(up & ~(step - vec3<u32>(1u))), floor(light * fine + noise) / fine,
        light < vec3<f32>(6.1035156e-5));
}
