// The next smaller picture of what wakes_run.wgsl made. It repeats, too.
@group(0) @binding(0) var larger: texture_2d_array<f32>;
@group(0) @binding(1) var smaller: texture_storage_2d_array<rgba16float, write>;

@compute @workgroup_size(8, 8)
fn cs_halve(@builtin(global_invocation_id) id: vec3<u32>) {
    let at = vec2<i32>(id.xy);
    var sum = vec4<f32>(0.0);
    for (var i = 0; i < 4; i = i + 1) {
        sum = sum + textureLoad(larger, at * 2 + vec2<i32>(i & 1, i >> 1u), id.z, 0);
    }
    textureStore(smaller, at, id.z, sum * 0.25);
}
