// Hardware Ray Query Batch Service (closest-hit & any-hit via VK_KHR_ray_query).

enable wgpu_ray_query;

struct BatchParams {
    ray_count: u32,
    instance_count: u32,
    _pad0: u32,
    _pad1: u32,
};

struct RayQueryInput {
    origin: vec3<f32>,
    t_min: f32,
    dir: vec3<f32>,
    t_max: f32,
};

struct RayQueryHit {
    t: f32,
    u: f32,
    v: f32,
    primitive_index: u32,
    instance_index: u32,
    front_face: u32,
    hit: u32,
    _pad: u32,
};

@group(0) @binding(0) var<uniform> params: BatchParams;
@group(0) @binding(1) var tlas: acceleration_structure;
@group(0) @binding(2) var<storage, read> rays: array<RayQueryInput>;
@group(0) @binding(3) var<storage, read_write> hits: array<RayQueryHit>;
@group(0) @binding(4) var<storage, read_write> any_hits: array<u32>;

@compute @workgroup_size(64, 1, 1)
fn batch_closest_hit(@builtin(global_invocation_id) gid: vec3<u32>) {
    let idx = gid.x;
    if (idx >= params.ray_count) {
        return;
    }
    let r = rays[idx];
    var rq: ray_query;
    rayQueryInitialize(&rq, tlas, RayDesc(RAY_FLAG_NONE, 0xFFu, r.t_min, r.t_max, r.origin, r.dir));
    while (rayQueryProceed(&rq)) {}
    let isect = rayQueryGetCommittedIntersection(&rq);

    var out: RayQueryHit;
    if (isect.kind == RAY_QUERY_INTERSECTION_NONE) {
        out.t = r.t_max;
        out.u = 0.0;
        out.v = 0.0;
        out.primitive_index = 0u;
        out.instance_index = 0u;
        out.front_face = 0u;
        out.hit = 0u;
        out._pad = 0u;
    } else {
        out.t = isect.t;
        out.u = isect.barycentrics.x;
        out.v = isect.barycentrics.y;
        out.primitive_index = isect.primitive_index;
        out.instance_index = isect.instance_custom_data;
        out.front_face = select(0u, 1u, isect.front_face);
        out.hit = 1u;
        out._pad = 0u;
    }
    hits[idx] = out;
}

@compute @workgroup_size(64, 1, 1)
fn batch_any_hit(@builtin(global_invocation_id) gid: vec3<u32>) {
    let idx = gid.x;
    if (idx >= params.ray_count) {
        return;
    }
    let r = rays[idx];
    var rq: ray_query;
    rayQueryInitialize(
        &rq,
        tlas,
        RayDesc(RAY_FLAG_TERMINATE_ON_FIRST_HIT, 0xFFu, r.t_min, r.t_max, r.origin, r.dir),
    );
    while (rayQueryProceed(&rq)) {}
    let isect = rayQueryGetCommittedIntersection(&rq);
    any_hits[idx] = select(0u, 1u, isect.kind != RAY_QUERY_INTERSECTION_NONE);
}
