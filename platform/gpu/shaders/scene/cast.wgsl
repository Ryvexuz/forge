// Where a place lies on a shadow map. The matrix yields texture coordinates, which these passes render to. What
// stands before the near end of a map of the sun is flattened onto it rather than cut open. What is nearer to a
// lamp than the map begins is a part of the lamp and throws no shadow, see `Tile::near` in light.rs.
fn on_map(light: mat4x4<f32>, world: vec3<f32>) -> vec4<f32> {
    let at = light * vec4<f32>(world, 1.0);
    let lamp = any(vec3<f32>(light[0].w, light[1].w, light[2].w) != vec3<f32>(0.0));
    return vec4<f32>(at.x * 2.0 - at.w, at.w - at.y * 2.0, select(max(at.z, 0.0), at.z, lamp), at.w);
}
