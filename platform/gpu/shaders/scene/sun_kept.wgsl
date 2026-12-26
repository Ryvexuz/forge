// Moves what a shadow map holds by whole texels, and to another range of depth.
struct Shift {
    texels: vec2<i32>,
    scale: f32,
    offset: f32,
    size: i32,
};

@group(0) @binding(0) var<uniform> shift: Shift;
@group(0) @binding(1) var before: texture_depth_2d;

@fragment
fn fs_keep(@builtin(position) at: vec4<f32>) -> @builtin(frag_depth) f32 {
    let old = vec2<i32>(at.xy) + shift.texels;
    if (any(old < vec2<i32>(0)) || any(old >= vec2<i32>(shift.size))) {
        return 1.0;
    }
    let depth = textureLoad(before, old, 0);
    // Where nothing is, nothing is in any range.
    return select(clamp(depth * shift.scale + shift.offset, 0.0, 1.0), 1.0, depth >= 1.0);
}
