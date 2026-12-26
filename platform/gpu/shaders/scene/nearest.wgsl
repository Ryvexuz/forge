// The stored depth of what is nearest to the eye for one pixel in four, and in 2 x 2 texels of each level for the
// next, for the walks in mirrors.wgsl. The larger, the nearer. One group finds a tile of
// all levels, so none has to wait for the one before (as AMD's single pass downsampler).
@group(0) @binding(0) var distances: texture_2d<f32>;
@group(0) @binding(1) var level_0: texture_storage_2d<r32float, write>;
@group(0) @binding(2) var level_1: texture_storage_2d<r32float, write>;
@group(0) @binding(3) var level_2: texture_storage_2d<r32float, write>;
@group(0) @binding(4) var level_3: texture_storage_2d<r32float, write>;
@group(0) @binding(5) var level_4: texture_storage_2d<r32float, write>;
@group(0) @binding(6) var level_5: texture_storage_2d<r32float, write>;
@group(0) @binding(7) var<uniform> g: Globals;

const SIDE: u32 = 16u;
var<workgroup> found: array<f32, 256>;

// The stored depth of a distance. Nothing lies beyond the edges.
fn stored_at(texel: vec2<i32>) -> f32 {
    var out = 0.0;
    if (all(texel < vec2<i32>(textureDimensions(distances)))) {
        out = g.up.w / textureLoad(distances, texel, 0).r;
    }
    textureStore(level_0, texel, vec4<f32>(out, 0.0, 0.0, 1.0));
    return out;
}

// What is nearest in four parts of the tile, for those that `at` begins.
fn joined(at: vec2<u32>, part: u32) -> vec4<f32> {
    let i = at.y * SIDE + at.x;
    let near = max(max(found[i], found[i + part]), max(found[i + part * SIDE], found[i + part * (SIDE + 1u)]));
    found[i] = near;
    return vec4<f32>(near, 0.0, 0.0, 1.0);
}

@compute @workgroup_size(16, 16)
fn cs_nearest(@builtin(global_invocation_id) id: vec3<u32>, @builtin(local_invocation_id) here: vec3<u32>) {
    let texel = vec2<i32>(id.xy) * 2;
    let a = max(stored_at(texel), stored_at(texel + vec2<i32>(1, 0)));
    let near = max(a, max(stored_at(texel + vec2<i32>(0, 1)), stored_at(texel + 1)));
    let at = here.xy;
    found[at.y * SIDE + at.x] = near;
    textureStore(level_1, id.xy, vec4<f32>(near, 0.0, 0.0, 1.0));
    workgroupBarrier();
    if (all(at % 2u == vec2<u32>(0u))) {
        textureStore(level_2, id.xy / 2u, joined(at, 1u));
    }
    workgroupBarrier();
    if (all(at % 4u == vec2<u32>(0u))) {
        textureStore(level_3, id.xy / 4u, joined(at, 2u));
    }
    workgroupBarrier();
    if (all(at % 8u == vec2<u32>(0u))) {
        textureStore(level_4, id.xy / 8u, joined(at, 4u));
    }
    workgroupBarrier();
    if (all(at == vec2<u32>(0u))) {
        textureStore(level_5, id.xy / 16u, joined(at, 8u));
    }
}
