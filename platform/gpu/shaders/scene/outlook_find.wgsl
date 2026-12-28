// Finds what is around an outlook. Goes after trace.wgsl. bounce/outlook.rs has the same sizes.
struct Look {
    place: vec3<f32>,
    slot: u32,
    first: u32,     // of the squares of 8 x 8 texels that rays look at in this frame
    seed: u32,
    weight: f32,    // of what is found now against what is known
    ends: u32,      // 1 when these are the last of them
};

@group(1) @binding(6) var<storage, read> look: Look;

const LOOK_SIDE: u32 = 96u;
const TEXELS: u32 = 55296u;     // 6 * 96 * 96

// As in surroundings.wgsl.
fn face_way(at: vec2<f32>, face: u32) -> vec3<f32> {
    var dir: vec3<f32>;
    switch face {
        case 0u: { dir = vec3<f32>(1.0, -at.y, -at.x); }
        case 1u: { dir = vec3<f32>(-1.0, -at.y, at.x); }
        case 2u: { dir = vec3<f32>(at.x, 1.0, at.y); }
        case 3u: { dir = vec3<f32>(at.x, -1.0, -at.y); }
        case 4u: { dir = vec3<f32>(at.x, -at.y, 1.0); }
        default: { dir = vec3<f32>(-at.x, -at.y, -1.0); }
    }
    return normalize(dir);
}

@compute @workgroup_size(64)
fn cs_look(@builtin(workgroup_id) group: vec3<u32>, @builtin(local_invocation_index) i: u32) {
    let square = look.first + group.x;
    let across = LOOK_SIDE / 8u;
    let face = square / (across * across);
    let at = vec2<u32>(square % across, (square / across) % across) * 8u + vec2<u32>(i & 7u, i >> 3u);
    let texel = (face * LOOK_SIDE + at.y) * LOOK_SIDE + at.x;
    lane = i;
    dice = stirred(look.seed ^ (texel * 2654435769u));
    let spot = (vec2<f32>(at) + vec2<f32>(chance(), chance())) / f32(LOOK_SIDE) * 2.0 - 1.0;
    let light = light_along(look.place, face_way(spot, face), true);
    found[texel] = vec4<f32>(min(light.rgb, vec3<f32>(1000.0)), abs(light.w));
}

// How much light probes know of where each outlook stands. It changes long before all of them have looked again.
@compute @workgroup_size(64)
fn cs_sense(@builtin(local_invocation_index) i: u32) {
    var place = textureLoad(outlook_places, vec2<u32>(i, 0u), 0).xyz;
    if (look.ends == 1u && i == look.slot) {
        place = look.place;
    }
    var sum = vec4<f32>(0.0);
    for (var k = 0u; k < 6u; k = k + 1u) {
        var way = vec3<f32>(0.0);
        way[k >> 1u] = select(-1.0, 1.0, (k & 1u) == 1u);
        sum = sum + probed(place, way, way, vec3<f32>(0.0)).light;
    }
    found[TEXELS + i] = sum / 6.0;
}
