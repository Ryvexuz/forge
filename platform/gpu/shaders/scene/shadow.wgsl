struct Caster {
    light: mat4x4<f32>,
    air: vec4<f32>,
    eye: vec4<f32>,
    cut: vec4<f32>,         // the least depth that something has: 0, or less where what is too near is not there
};

@group(0) @binding(0) var<uniform> caster: Caster;

// Covers one map with nothing, where others in the same texture have to stay.
@vertex
fn vs_wipe(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    return vec4<f32>(f32(i & 1u) * 4.0 - 1.0, f32(i >> 1u) * 4.0 - 1.0, 1.0, 1.0);
}

@vertex
fn vs_shadow(
    @location(0) pos: vec3<f32>,
    @location(4) row_x: vec4<f32>,
    @location(5) row_y: vec4<f32>,
    @location(6) row_z: vec4<f32>,
) -> @builtin(position) vec4<f32> {
    let p = vec4<f32>(pos, 1.0);
    let world = vec3<f32>(dot(row_x, p), dot(row_y, p), dot(row_z, p));
    let at = caster.light * vec4<f32>(world, 1.0);
    // The matrix yields texture coordinates, which this pass renders to. Casters that stand
    // before the map's near end are flattened onto it rather than cut open. Around a lamp that is inside of
    // something they are left out.
    return vec4<f32>(at.x * 2.0 - at.w, at.w - at.y * 2.0, max(at.z, caster.cut.x), at.w);
}
