// How far away the furthest surface behind each column of the mist is. Air beyond that is not seen.
@group(0) @binding(0) var distances: texture_2d<f32>;
@group(0) @binding(1) var deep_out: texture_storage_2d<r32float, write>;

@compute @workgroup_size(8, 8)
fn cs_deep(@builtin(global_invocation_id) id: vec3<u32>) {
    let count = textureDimensions(deep_out);
    if (any(id.xy >= count)) {
        return;
    }
    let size = textureDimensions(distances);
    // Cells blend with those next to them, so half of each of those counts as well.
    let each = vec2<f32>(size) / vec2<f32>(count);
    let first = vec2<u32>(max((vec2<f32>(id.xy) - 0.5) * each, vec2<f32>(0.0)));
    let end = min(vec2<u32>(ceil((vec2<f32>(id.xy) + 1.5) * each)), size);
    var deep = 0.0;
    // Every other texel does, as what is thinner than two is hardly seen through mist.
    for (var y = first.y; y < end.y; y = y + 2u) {
        for (var x = first.x; x < end.x; x = x + 2u) {
            deep = max(deep, textureLoad(distances, vec2<u32>(x, y), 0).r);
        }
    }
    textureStore(deep_out, id.xy, vec4<f32>(deep, 0.0, 0.0, 0.0));
}
