// Follows rays with the units that a card has for that, through trees that it has built itself, see bounce/units.rs.
// Goes after trace.wgsl.

@group(1) @binding(1) var trees: acceleration_structure;

// Triangles that are there as a whole come first in a shape and are its first geometry, if it has two.
fn triangle_of(geometry: u32, instance: u32, second: u32, i: u32) -> u32 {
    return select(things[instance].root, second, geometry == 1u) + i;
}

// What a query does with infinities and NaNs is undefined. A compiler may assume that there are none, so it is their
// bits that count.
fn is_sound(v: vec3<f32>) -> bool {
    let exponent = vec3<u32>(0x7f800000u);
    return all((bitcast<vec3<u32>>(v) & exponent) != exponent);
}

// The first triangle along a ray, or with `any` one of them.
fn nearest(start: vec3<f32>, dir: vec3<f32>, limit: f32, any: bool) -> Hit {
    let nothing = Hit(limit, 0u, 0xffffffffu);
    if (hunt.things == 0u || !is_sound(start) || !is_sound(dir)) {
        return nothing;
    }
    var query: ray_query;
    let flags = select(RAY_FLAG_NONE, RAY_FLAG_TERMINATE_ON_FIRST_HIT, any);
    rayQueryInitialize(&query, trees, RayDesc(flags, 0xffu, 0.0, limit, start, dir));
    while (rayQueryProceed(&query)) {
        // Only what is there in part asks.
        let met = rayQueryGetCandidateIntersection(&query);
        let i = triangle_of(met.geometry_index, met.instance_index, met.instance_custom_data, met.primitive_index);
        if (is_there(i, triangles[i].color >> 24u, met.barycentrics.x, met.barycentrics.y)) {
            rayQueryConfirmIntersection(&query);
        }
    }
    let hit = rayQueryGetCommittedIntersection(&query);
    if (hit.kind == RAY_QUERY_INTERSECTION_NONE) {
        return nothing;
    }
    return Hit(hit.t, hit.instance_index,
        triangle_of(hit.geometry_index, hit.instance_index, hit.instance_custom_data, hit.primitive_index));
}
