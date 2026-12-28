// Where a pixel of the pass for smooth surfaces is.
fn wished_at(pixel: vec2<u32>, size: vec2<u32>, away: f32) -> vec3<f32> {
    let at = (vec2<f32>(pixel) + 0.5) / vec2<f32>(size);
    let ndc = (at - 0.5) * vec2<f32>(2.0, -2.0) - g.shift.xy;
    let wide = widened(away);
    return g.eye.xyz + g.forward.xyz * away + g.right.xyz * (ndc.x * wide) + g.up.xyz * (ndc.y * wide);
}
