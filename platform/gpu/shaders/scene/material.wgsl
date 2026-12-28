// One material of a model. `PackedMaterial` in models.rs has the same layout.
struct Map {
    u: vec4<f32>,       // scale, turn and move of the coordinates; w: 1 for the second set
    v: vec4<f32>,
};

struct Finish {
    base: vec4<f32>,
    emissive: vec4<f32>,    // w: alpha below which a cut-out ends
    core: vec4<f32>,        // metalness, roughness, relief, strength of baked occlusion
    specular: vec4<f32>,    // colour at normal incidence before the factor; w: factor
    through: vec4<f32>,     // light absorbed per metre; w: share that passes through
    body: vec4<f32>,        // thickness, index of refraction, 1 when uv.zw are the ends of flat sides
    coat: vec4<f32>,        // strength, roughness, relief
    sheen: vec4<f32>,       // w: roughness
    grain: vec4<f32>,       // strength, cosine and sine of its turn, 1 with a map
    film: vec4<f32>,        // strength, index of refraction, least and most nanometres
    leaf: vec4<f32>,        // colour of light that comes out of the other side; w: share
    stand: vec4<f32>,       // makes a place in the part metres above the lowest point of the model
    maps: array<Map, 19>,
};

fn map_at(finish: Map, uv: vec4<f32>) -> vec2<f32> {
    let at = vec3<f32>(select(uv.xy, uv.zw, finish.u.w > 0.5), 1.0);
    return vec2<f32>(dot(finish.u.xyz, at), dot(finish.v.xyz, at));
}
