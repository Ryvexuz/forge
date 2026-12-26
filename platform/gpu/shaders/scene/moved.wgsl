// Where things that move by themselves were in the last picture. All else stands still, and past.wgsl
// finds that from its depth.
@group(0) @binding(0) var<uniform> g: Globals;

fn placed(pos: vec3<f32>, x: vec4<f32>, y: vec4<f32>, z: vec4<f32>, plant: vec4<f32>, seconds: f32)
    -> vec3<f32> {
    let p = vec4<f32>(pos, 1.0);
    return swayed(vec3<f32>(dot(x, p), dot(y, p), dot(z, p)), vec3<f32>(x.w, y.w, z.w), plant,
        vec3<f32>(seconds, g.air.yz));
}

@vertex
fn vs_moved(
    @location(0) pos: vec3<f32>,
    @location(1) pos_before: vec3<f32>,
    @location(4) row_x: vec4<f32>,
    @location(5) row_y: vec4<f32>,
    @location(6) row_z: vec4<f32>,
    @location(8) plant: vec4<f32>,
    @location(9) before_x: vec4<f32>,
    @location(10) before_y: vec4<f32>,
    @location(11) before_z: vec4<f32>,
) -> MovedOut {
    return moved(placed(pos, row_x, row_y, row_z, plant, g.eye.w),
        placed(pos_before, before_x, before_y, before_z, plant, g.past.x));
}

@vertex
fn vs_blade(
    @builtin(vertex_index) index: u32,
    @location(0) root: vec3<f32>,
    @location(1) shape: vec4<f32>,
    @location(3) size: vec2<f32>,       // reach and height
) -> MovedOut {
    let dist = looks_away(distance(g.eye.xyz, root));
    // As in scene.wgsl.
    let reach = size.x * (0.38 + 0.62 * shape.w);
    if (dist > reach) {
        var none: MovedOut;
        none.clip = vec4<f32>(0.0, 0.0, -1.0, 1.0);
        return none;
    }
    let grow = smoothstep(reach, reach * 0.72, dist);
    return moved(blade_at(root, shape, size.y, index, grow, blade_lean(root, shape, g.eye.w)),
        blade_at(root, shape, size.y, index, grow, blade_lean(root, shape, g.past.x)));
}
