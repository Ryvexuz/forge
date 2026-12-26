// The shape of a blade of grass. Every pass has to get the same positions. Needs the globals as `g`.

// How far it leans at the tip, by itself and in the wind of that moment.
fn blade_lean(root: vec3<f32>, shape: vec4<f32>, seconds: f32) -> vec3<f32> {
    let yaw = shape.x * 6.2832;
    let gust = sin(seconds * 1.7 + root.x * 0.35 + root.z * 0.22)
        + 0.5 * sin(seconds * 3.9 + root.x * 1.3 - root.z * 0.9);
    return vec3<f32>(-sin(yaw), 0.0, cos(yaw)) * (shape.z * 2.0 - 1.0) * 0.6
        + vec3<f32>(g.air.y, 0.0, g.air.z) * ((0.1 * gust + 0.05) * shape.y);
}

// One of the five vertices of a tapering blade. `grow` is less than one where the meadow ends.
fn blade_at(root: vec3<f32>, shape: vec4<f32>, height: f32, index: u32, grow: f32, lean: vec3<f32>)
    -> vec3<f32> {
    let along = f32(index / 2u) * 0.5;
    let edge = select(1.0, -1.0, (index & 1u) == 0u) * (1.0 - along);
    let yaw = shape.x * 6.2832;
    let across = vec3<f32>(cos(yaw), 0.0, sin(yaw));
    let dist = looks_away(distance(g.eye.xyz, root));
    // Never much thinner than a pixel, so far blades do not sparkle.
    let width = max(0.012 + 0.022 * min(height, 1.0), widened(dist) * g.right.w * 0.55)
        * step(0.001, grow);
    let bend = along * along;
    return root + across * edge * width
        + vec3<f32>(lean.x * bend, along - 0.25 * bend * dot(lean, lean), lean.z * bend)
        * (height * grow);
}
