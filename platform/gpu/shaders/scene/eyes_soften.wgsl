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
    var sum = vec4<f32>(0.0);
    for (var z = -2; z <= 2; z = z + 1) {
        for (var y = -2; y <= 2; y = y + 1) {
            for (var x = -2; x <= 2; x = x + 1) {
                let off = vec3<f32>(vec3<i32>(x, y, z));
                let place = at + vec3<i32>(x, y, z);
                if (place.z < 0 || place.z >= count.z) {
                    continue;
                }
                let held = clamp(place, vec3<i32>(0), count - 1);
                sum = sum + textureLoad(grid, held, 0) * exp(-0.35 * dot(off, off));
            }
        }
    }
    textureStore(into, id, sum);
}
