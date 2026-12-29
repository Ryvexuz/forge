@group(0) @binding(0) var into: texture_storage_3d<rgba16float, write>;
@group(0) @binding(1) var grid: texture_3d<f32>;

// Softens what each tile has found, so that it changes evenly from tile to tile.
@compute @workgroup_size(4, 4, 4)
fn cs_soften(@builtin(global_invocation_id) id: vec3<u32>) {
    let count = vec3<i32>(textureDimensions(into));
    let at = vec3<i32>(id);
    if (any(at >= count)) {
        return;
    }
    // The steps of brightness are so already.
    var sum = vec4<f32>(0.0);
    for (var y = -2; y <= 2; y = y + 1) {
        for (var x = -2; x <= 2; x = x + 1) {
            let held = clamp(at.xy + vec2<i32>(x, y), vec2<i32>(0), count.xy - 1);
            sum = sum + textureLoad(grid, vec3<i32>(held, at.z), 0) * exp(-0.35 * f32(x * x + y * y));
        }
    }
    textureStore(into, id, sum);
}
