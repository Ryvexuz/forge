// What a material made of nodes knows, and what it says. `compile` in the crate `materials` writes
// `graph_surface`, `graph_alpha`, `graph_offset` and `graph_cut`, which use only what is here, and
// graphs.rs puts them after this. graph_none.wgsl has them for materials that come with models.

// What pictures are read with, as in `g.shift.w`. A shadow has no use for that.
var<private> sharper: f32 = 0.0;
// And how much wider a pixel is where the size of its texture is known, as `g.past.y`. A shadow has no use for that.
var<private> wider: f32 = 1.0;
// What tells the thing from others like it, from 1 to 2048. Zero for one that is like the average.
var<private> thing: u32 = 0u;

// Out of what a placement has for the wind, see models.rs. Plants have a number of their own.
fn thing_of(plant: vec4<f32>) -> u32 {
    return select(u32(max(-plant.w, 0.0)), 1u + u32(fract(plant.z) * 2047.0), plant.w > 0.0);
}

// A point of a surface.
struct At {
    uv: vec2<f32>,
    uv2: vec2<f32>,
    color: vec4<f32>,       // of the points of the model, linear
    world: vec3<f32>,
    local: vec3<f32>,       // in the model, after its pose
    origin: vec3<f32>,      // where the model has its zero
    normal: vec3<f32>,      // toward the side that is seen
    tangent: vec4<f32>,
    view: vec3<f32>,        // toward the eye
    away: f32,              // metres to the eye
    seconds: f32,
    front: f32,             // 1 on the front and 0 on the back
};

// The outputs, in the order of `RESULTS` in kinds.rs.
struct Graph {
    color: vec3<f32>,
    alpha: f32,
    metallic: f32,
    roughness: f32,
    normal: vec3<f32>,
    glow: vec3<f32>,
    occlusion: f32,
};

// What the file of the model says.
struct Own {
    color: vec4<f32>,
    metal_rough: vec2<f32>,
    normal: vec3<f32>,
    glow: vec3<f32>,
    open: f32,
};

fn own_material(at: At) -> Own {
    let uv = vec4<f32>(at.uv, at.uv2);
    let normal_uv = map_at(finish.maps[2], uv);
    var normal = at.normal;
    if (has(RELIEF)) {
        var grid: Grid;
        if (has(TANGENTS)) {
            let turn = at.front * 2.0 - 1.0;
            grid = Grid(at.tangent.xyz * turn, cross(at.normal, at.tangent.xyz) * at.tangent.w);
        } else {
            grid = grid_from(at.world, normal_uv, at.normal);
        }
        normal = bent(at.normal, grid, textureSampleBias(normal_map, normal_way, normal_uv, sharper).rgb,
            finish.core.z);
    }
    let metal_rough = textureSampleBias(metal_rough_map, metal_rough_way, map_at(finish.maps[1], uv), sharper);
    return Own(
        finish.base * at.color * textureSampleBias(base_map, base_way, map_at(finish.maps[0], uv), sharper),
        vec2<f32>(finish.core.x * metal_rough.b, finish.core.y * metal_rough.g),
        normal,
        finish.emissive.rgb * textureSampleBias(emissive_map, emissive_way, map_at(finish.maps[4], uv), sharper).rgb,
        mix(1.0, textureSampleBias(occlusion_map, occlusion_way, map_at(finish.maps[3], uv), sharper).r,
            finish.core.w),
    );
}

// The normal that a texel of a normal map says, whichever way its coordinates were turned.
fn relief(at: At, uv: vec2<f32>, texel: vec3<f32>, strength: f32) -> vec3<f32> {
    return bent(at.normal, grid_from(at.world, uv, at.normal), texel, strength);
}

// The direction to the eye and how far away it is. A parallel view has both already.
fn seen_from(eye: vec4<f32>, world: vec3<f32>) -> vec4<f32> {
    let ray = eye.xyz - world;
    let far = max(length(ray), 1e-4);
    return select(vec4<f32>(ray / far, far), eye, eye.w > 0.0);
}

fn graph_eye() -> vec4<f32> {
    return select(vec4<f32>(g.eye.xyz, 0.0), vec4<f32>(-g.forward.xyz, max(g.lens.y, 1e-3)),
        g.lens.x > 0.5);
}

// How far a point of a model moves. The passes for colours, depth and shadows have to agree.
fn moved_by(uv: vec4<f32>, color: vec4<f32>, world: vec3<f32>, local: vec3<f32>, origin: vec3<f32>,
    normal: vec3<f32>, tangent: vec4<f32>, eye: vec4<f32>, seconds: f32) -> vec3<f32> {
    let seen = seen_from(eye, world);
    let way = graph_offset(At(uv.xy, uv.zw, color, world, local, origin, normal, tangent, seen.xyz,
        seen.w, seconds, 1.0));
    // No farther than the material says, which is what decides whether something is in view.
    let far = length(way);
    return way * (GRAPH_REACH / max(far, GRAPH_REACH));
}
