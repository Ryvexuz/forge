// What the pass before the scene has told of smooth surfaces, for one pixel in four, see model.wgsl and
// bounce/glance.rs: how the surface faces, how the material bends that, how far away it is, and how rough it is with how
// much of what it mirrors gets to the eye. All of them are nothing where there is no such surface.
@group(0) @binding(35) var glance_wishes: texture_2d<u32>;
@group(0) @binding(36) var glance_light: texture_2d<f32>;       // what each of them mirrors, and 1 where that is known

// Rougher surfaces have none.
const GLANCE_ROUGH: f32 = 0.4;

struct Wish {
    face: vec3<f32>,
    normal: vec3<f32>,
    away: f32,
    roughness: f32,
    once: f32,
};

fn wish_of(bits: vec4<u32>) -> Wish {
    let more = unpack2x16float(bits.w);
    return Wish(unpack_direction(bits.x), unpack_direction(bits.y), bitcast<f32>(bits.z), more.x, more.y);
}

fn is_glanced() -> bool {
    return textureDimensions(glance_wishes).x > 1u;
}

// What is known at a place of the picture for a surface like this, and in w how much of it. Pixels next to it that
// show something else, or the same bent another way, say little.
fn glanced(clip: vec4<f32>, normal: vec3<f32>, roughness: f32) -> vec4<f32> {
    let at = clip.xy * 0.5 - 0.5;
    let base = vec2<i32>(floor(at));
    let part = at - floor(at);
    let last = vec2<i32>(textureDimensions(glance_wishes)) - 1;
    var sum = vec4<f32>(0.0);
    for (var k = 0; k < 4; k = k + 1) {
        let step = vec2<i32>(k & 1, k >> 1u);
        let texel = clamp(base + step, vec2<i32>(0), last);
        let bits = textureLoad(glance_wishes, texel, 0);
        if (bits.z == 0u) {
            continue;
        }
        let light = textureLoad(glance_light, texel, 0);
        let near = mix(1.0 - part, part, vec2<f32>(step)) + 0.02;
        let off = abs(bitcast<f32>(bits.z) * clip.w - 1.0) * 40.0;
        let bend = max(dot(unpack_direction(bits.y), normal), 0.0);
        let bend4 = bend * bend * bend * bend;
        let rough = abs(unpack2x16float(bits.w).x - roughness) * 5.0;
        let weight = near.x * near.y * light.w * max(1.0 - off, 0.0) * bend4 * bend4 * max(1.0 - rough, 0.0);
        sum = sum + vec4<f32>(light.rgb, 1.0) * weight;
    }
    return vec4<f32>(sum.rgb / max(sum.w, 1e-6), smoothstep(0.0, 0.1, sum.w));
}
