// What a material made of nodes knows, and what it says. `compile` in the crate `materials` writes
// `graph_surface`, `graph_alpha`, `graph_offset` and `graph_cut`, which use only what is here, and
// graphs.rs puts them after this. graph_none.wgsl has them for materials that come with models.

// What pictures are read with, as in `g.shift.w`. A shadow has no use for that.
var<private> sharper: f32 = 0.0;
// What tells the thing from others like it, from 1 to 2048. Zero for one that is like the average.
var<private> thing: u32 = 0u;
// How much of its depth a surface may have, the way to the sun, and how much of its light gets to where the view
// ends in a surface with depth. Only the picture itself says so, everything else sees surfaces flat.
var<private> depths: f32 = 0.0;
var<private> sunward: vec3<f32> = vec3<f32>(0.0);
var<private> sunlit: f32 = 1.0;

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

// The second set of texture coordinates of the model, if it has one.
fn second_uv(at: At) -> vec2<f32> {
    return select(at.uv2, vec2<f32>(0.0), finish.body.z > 0.5);
}

// Metres to the next edge of a flat side, metres to the next corner that dirt gets stuck in, and
// metres above the lowest point of the model. edges.rs says what the coordinates are.
fn edges_at(at: At) -> vec3<f32> {
    let stands = any(finish.stand != vec4<f32>(0.0));
    let high = select(at.world.y - at.origin.y, dot(finish.stand, vec4<f32>(at.local, 1.0)), stands);
    if (finish.body.z < 0.5) {
        return vec3<f32>(1e3, 1e3, high);
    }
    let corners = round(at.uv2 * 0.25);
    let place = at.uv2 - 4.0 * corners;
    // How much of the coordinates a metre is.
    let dx = dpdx(at.world);
    let dy = dpdy(at.world);
    let across = cross(dy, at.normal);
    let along = cross(at.normal, dx);
    let size = max(abs(dot(dx, across)), 1e-20);
    let ways_x = dpdx(at.uv2);
    let ways_y = dpdy(at.uv2);
    let fast = vec2<f32>(length(across * ways_x.x + along * ways_y.x),
        length(across * ways_x.y + along * ways_y.y)) / size;
    // Low and high ends of both coordinates.
    let far = max(vec4<f32>(1.0 + place, 1.0 - place), vec4<f32>(0.0)) / max(fast.xyxy, vec4<f32>(1e-3));
    let bits = vec2<u32>(max(corners, vec2<f32>(0.0)));
    let filled = vec4<bool>((bits.x & 1u) != 0u, (bits.y & 1u) != 0u, (bits.x & 2u) != 0u, (bits.y & 2u) != 0u);
    let edge = select(far, vec4<f32>(1e3), filled);
    let corner = select(vec4<f32>(1e3), far, filled);
    return vec3<f32>(min(min(edge.x, edge.y), min(edge.z, edge.w)),
        min(min(corner.x, corner.y), min(corner.z, corner.w)), high);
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
