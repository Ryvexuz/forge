// The shape of a blade of grass, as grass.wgsl hands them on: where its root is; which way it faces, how far
// the wind bends it, how far it leans, how much of the sun it gets; its height and half its width in metres; and
// how many rows of vertices it has over the root. Every pass has to get the same positions. Needs the globals
// as `g`.

// Rows of vertices over the root, the last of which is the tip.
override blade_rows: f32 = 4.0;
// Half the width of a blade at least, in pixels.
const LEAST: f32 = 0.55;

// How far it leans at the tip, by itself and in the wind of that moment.
fn blade_lean(root: vec3<f32>, shape: vec4<f32>, seconds: f32) -> vec3<f32> {
    let yaw = shape.x * 6.2832;
    let gust = sin(seconds * 1.7 + root.x * 0.35 + root.z * 0.22)
        + 0.5 * sin(seconds * 3.9 + root.x * 1.3 - root.z * 0.9);
    return vec3<f32>(-sin(yaw), 0.0, cos(yaw)) * (shape.z * 2.0 - 1.0)
        + vec3<f32>(g.air.y, 0.0, g.air.z) * ((0.1 * gust + 0.05) * shape.y);
}

fn blade_across(shape: vec4<f32>) -> vec3<f32> {
    let yaw = shape.x * 6.2832;
    return vec3<f32>(cos(yaw), 0.0, sin(yaw));
}

// How far up a vertex is, and which side of the blade it is on. The last one is the tip.
fn blade_vertex(index: u32, rows: f32) -> vec2<f32> {
    let along = f32(index / 2u) / rows;
    // Fewer rows cut off more of the shape. They cover as much with this.
    let whole = select(select(select(1.0, 1.025, rows < 7.0), 1.15, rows < 4.0), 2.12, rows < 2.0);
    let wide = whole * (0.65 + 0.7 * along) * (1.0 - along * along * along);
    return vec2<f32>(along, select(1.0, -1.0, (index & 1u) == 0u) * wide);
}

fn blade_at(root: vec3<f32>, shape: vec4<f32>, size: vec2<f32>, vertex: vec2<f32>, lean: vec3<f32>)
    -> vec3<f32> {
    let across = blade_across(shape);
    // Never much thinner than a pixel, so that far blades and those seen from the side do not sparkle.
    let least = widened(looks_away(distance(g.eye.xyz, root))) * g.right.w * LEAST;
    let side = normalize(g.right.xyz);
    let faces = dot(across, side);
    let wide = across * size.y
        + side * (select(-1.0, 1.0, faces >= 0.0) * max(least - abs(faces) * size.y, 0.0));
    let bend = vertex.x * vertex.x;
    return root + wide * vertex.y
        + vec3<f32>(lean.x * bend, vertex.x - 0.25 * bend * dot(lean, lean), lean.z * bend) * size.x;
}
