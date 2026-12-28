// Mixes what rays have found around an outlook into what it knows, and softens that. bounce/outlook.rs has the
// same sizes.
struct Look {
    place: vec3<f32>,
    slot: u32,
    first: u32,
    seed: u32,
    weight: f32,
    kind: u32,
};

@group(0) @binding(0) var<storage, read> look: Look;
@group(0) @binding(1) var<storage, read_write> found: array<vec4<f32>>;  // the texels, and then for each outlook the light where it
                                                                    // stands: now, and when it was looked at
@group(0) @binding(2) var before: texture_2d_array<f32>;
@group(0) @binding(3) var faces: texture_storage_2d_array<rgba16float, write>;
@group(0) @binding(4) var places: texture_storage_2d<rgba32float, write>;

const ENDS: u32 = 1u;
const LOOK_SIDE: u32 = 96u;
const TEXELS: u32 = 55296u;
const ALL: u32 = 64u;

// How much brighter it has become there. Probes are never quite at rest, and that does not count.
fn brighter(slot: u32) -> vec3<f32> {
    let now = found[TEXELS + slot];
    let then = found[TEXELS + ALL + slot];
    if (min(now.w, then.w) < 0.9) {
        return vec3<f32>(1.0);
    }
    let more = clamp((now.rgb + 1e-4) / (then.rgb + 1e-4), vec3<f32>(0.0), vec3<f32>(4.0)) - 1.0;
    return 1.0 + more * smoothstep(vec3<f32>(0.08), vec3<f32>(0.25), abs(more));
}

// Outlooks show what they know as bright as it is by now.
@compute @workgroup_size(64)
fn cs_tell(@builtin(local_invocation_index) i: u32) {
    if ((look.kind & ENDS) != 0u && i == look.slot) {
        found[TEXELS + ALL + i] = found[TEXELS + i];
        textureStore(places, vec2<u32>(i, 0u), vec4<f32>(look.place, 1.0));
    }
    textureStore(places, vec2<u32>(i, 2u), vec4<f32>(brighter(i), 1.0));
}

@compute @workgroup_size(8, 8, 1)
fn cs_put(@builtin(global_invocation_id) id: vec3<u32>) {
    var now = found[(id.z * LOOK_SIDE + id.y) * LOOK_SIDE + id.x];
    if (look.weight < 1.0) {
        let known = textureLoad(before, id.xy, look.slot * 6u + id.z, 0);
        now = mix(vec4<f32>(known.rgb * brighter(look.slot), known.w), now, look.weight);
    }
    textureStore(faces, id.xy, id.z, now);
}

// Each level has half the side of the one before.
@compute @workgroup_size(8, 8, 1)
fn cs_soften(@builtin(global_invocation_id) id: vec3<u32>) {
    if (any(id.xy >= textureDimensions(faces))) {
        return;
    }
    let at = id.xy * 2u;
    let sum = textureLoad(before, at, id.z, 0) + textureLoad(before, at + vec2<u32>(1u, 0u), id.z, 0)
        + textureLoad(before, at + vec2<u32>(0u, 1u), id.z, 0) + textureLoad(before, at + vec2<u32>(1u, 1u), id.z, 0);
    textureStore(faces, id.xy, id.z, sum * 0.25);
}
