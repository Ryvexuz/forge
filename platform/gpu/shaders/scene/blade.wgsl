// The shape of a blade of grass. Every pass has to get the same positions. Needs the globals as `g`.

// How far it leans at the tip, by itself and in the wind of that moment.
fn blade_lean(root: vec3<f32>, shape: vec4<f32>, seconds: f32) -> vec3<f32> {
    let yaw = shape.x * 6.2832;
    let gust = sin(seconds * 1.7 + root.x * 0.35 + root.z * 0.22)
        + 0.5 * sin(seconds * 3.9 + root.x * 1.3 - root.z * 0.9);
    return vec3<f32>(-sin(yaw), 0.0, cos(yaw)) * (shape.z * 2.0 - 1.0) * 0.6
        + vec3<f32>(g.air.y, 0.0, g.air.z) * ((0.1 * gust + 0.05) * shape.y);
}

// Half as wide as it is at the root.
fn blade_width(height: f32) -> f32 {
    return 0.012 + 0.022 * min(height, 1.0);
}

// Half of the pixels that a blade is wide at least, so that far ones do not sparkle. grass.rs has the same
// numbers from here on.
const BOLD: f32 = 0.75;

// Where a blade ends to be seen. Each has its own reach, so a meadow thins with distance instead of ending.
// Those that have to be drawn wider than they are get fewer by as much, so that they cover the same (Cook et al.
// 2007). A few more stay, as those that are about to go are shorter.
fn blade_end(luck: f32, size: vec2<f32>, dist: f32) -> f32 {
    let early = 1.0 - luck;
    let whole = dist * 1.16 * blade_width(size.y) / (BOLD * widened(dist) * g.right.w);
    return min(size.x * (0.38 + 0.62 * luck),
        min(whole / max(early, 1e-4), 1.6129 * whole / (early + whole / (0.62 * size.x))));
}

// Five vertices make a blade that bends, and the three after them one that is straight.
fn blade_corner(vertex: u32) -> u32 {
    let n = vertex - 5u;
    return select(n * n, vertex, vertex < 5u);
}

// One of the five vertices of a tapering blade. `grow` is less than one where the meadow ends.
fn blade_at(root: vec3<f32>, shape: vec4<f32>, height: f32, index: u32, grow: f32, lean: vec3<f32>)
    -> vec3<f32> {
    let along = f32(index / 2u) * 0.5;
    let edge = select(1.0, -1.0, (index & 1u) == 0u) * (1.0 - along);
    let yaw = shape.x * 6.2832;
    let across = vec3<f32>(cos(yaw), 0.0, sin(yaw));
    let dist = looks_away(distance(g.eye.xyz, root));
    let width = max(blade_width(height), widened(dist) * g.right.w * BOLD) * step(0.001, grow);
    return blade_middle(root, along, height, grow, lean) + across * edge * width;
}

// The line that it is on both sides of.
fn blade_middle(root: vec3<f32>, along: f32, height: f32, grow: f32, lean: vec3<f32>) -> vec3<f32> {
    let bend = along * along;
    return root + vec3<f32>(lean.x * bend, along - 0.25 * bend * dot(lean, lean), lean.z * bend)
        * (height * grow);
}

// Light in 32 bits, nine for each colour and five for the exponent that they share.
fn pack_light(color: vec3<f32>) -> u32 {
    let c = clamp(color, vec3<f32>(0.0), vec3<f32>(60000.0));
    let top = max(max(c.r, c.g), max(c.b, 1e-4));
    let e = clamp(i32(floor(log2(top))) + 1, -14, 16);
    let m = min(vec3<u32>(ldexp(c, vec3<i32>(9 - e)) + 0.5), vec3<u32>(511u));
    return m.r | (m.g << 9u) | (m.b << 18u) | (u32(e + 15) << 27u);
}

fn unpack_light(bits: u32) -> vec3<f32> {
    let m = vec3<u32>(bits, bits >> 9u, bits >> 18u) & vec3<u32>(511u);
    return ldexp(vec3<f32>(m), vec3<i32>(i32(bits >> 27u) - 24));
}
