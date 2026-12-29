// The first of three steps that find how bright the picture is, as a whole and around each place in it, so
// that dark and bright scenes and dark and bright parts of one can all be seen. It works on what the scene
// pass has found, before exposure.
@group(0) @binding(0) var scene: texture_2d<f32>;
@group(0) @binding(1) var<storage, read_write> counts: array<atomic<u32>, 32>;
@group(0) @binding(2) var into: texture_storage_3d<rgba16float, write>;
@group(0) @binding(3) var<uniform> rule: Rule;
@group(0) @binding(4) var linear_clamp: sampler;

const SIDE: u32 = 8u;
const STEPS: u32 = 32u;
// The samples of a tile are `SIDE * EACH` along each side, and each is a mix of four pixels.
const EACH: u32 = 2u;

var<workgroup> found: array<atomic<u32>, 64>;   // for each step of brightness the weight and what adds up

// Which part of a tile a pixel of the group looks at.
@compute @workgroup_size(8, 8)
fn cs_tiles(@builtin(workgroup_id) tile: vec3<u32>, @builtin(local_invocation_id) at: vec3<u32>,
    @builtin(local_invocation_index) index: u32) {
    let tiles = vec2<f32>(textureDimensions(into).xy);
    for (var k = 0u; k < EACH * EACH; k = k + 1u) {
        let part = (vec2<f32>(at.xy * EACH + vec2<u32>(k % EACH, k / EACH)) + 0.5) / f32(SIDE * EACH);
        let texel = textureSampleLevel(scene, linear_clamp, (vec2<f32>(tile.xy) + part) / tiles, 0.0);
        if (texel.a < 0.5 * rule.covers) {
            continue;
        }
        let place = clamp(step_of(light_in(texel.rgb)) - 0.5, 0.0, f32(STEPS) - 1.001);
        let low = u32(place);
        let high = u32(round(fract(place) * 256.0));
        atomicAdd(&found[low * 2u], 256u - high);
        atomicAdd(&found[low * 2u + 1u], (256u - high) * u32(place * 64.0));
        atomicAdd(&found[low * 2u + 2u], high);
        atomicAdd(&found[low * 2u + 3u], high * u32(place * 64.0));
    }
    workgroupBarrier();
    if (index < STEPS) {
        let weight = atomicLoad(&found[index * 2u]);
        // Softened from step to step, as eyes_soften.wgsl does it from tile to tile.
        var soft = vec2<f32>(0.0);
        for (var z = max(i32(index) - 2, 0); z <= min(i32(index) + 2, i32(STEPS) - 1); z = z + 1) {
            let off = f32(z - i32(index));
            let held = vec2<f32>(f32(atomicLoad(&found[z * 2 + 1])) / 64.0, f32(atomicLoad(&found[z * 2])));
            soft = soft + held * exp(-0.35 * off * off);
        }
        let all = f32(SIDE * SIDE * EACH * EACH) * 256.0;
        textureStore(into, vec3<u32>(tile.xy, index), vec4<f32>(soft / all, 0.0, 0.0));
        // The middle of the picture counts for more.
        let off = (vec2<f32>(tile.xy) + 0.5) / tiles - 0.5;
        atomicAdd(&counts[index], u32(f32(weight) * (1.0 - 1.4 * dot(off, off)) / 256.0 + 0.5));
    }
}
