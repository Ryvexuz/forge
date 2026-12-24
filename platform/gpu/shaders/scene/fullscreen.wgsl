struct Quad {
    @builtin(position) clip: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

// One triangle that covers the target.
@vertex
fn vs_full(@builtin(vertex_index) index: u32) -> Quad {
    let uv = vec2<f32>(f32((index << 1u) & 2u), f32(index & 2u));
    var out: Quad;
    out.clip = vec4<f32>(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, 0.0, 1.0);
    out.uv = uv;
    return out;
}
