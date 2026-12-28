// Where the surface of water was in the last picture. See moved.wgsl.
@group(0) @binding(0) var<uniform> g: Globals;

fn moved_on(at: vec3<f32>, fine: f32) -> MovedOut {
    return moved(risen(at, fine, false), risen(at, fine, true));
}

@vertex
fn vs_wide(@builtin(vertex_index) index: u32) -> MovedOut {
    let point = wide_at(index);
    return moved_on(point.xyz, point.w);
}

@vertex
fn vs_river(in: RiverIn) -> MovedOut {
    return moved_on(in.at, in.fine);
}
