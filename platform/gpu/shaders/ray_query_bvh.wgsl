// Portable Compute BVH2 Batch Ray Query Service (2-level BLAS + TLAS instances).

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

struct GpuBvhNode {
    aabb_min: vec3<f32>,
    right_or_first: u32,
    aabb_max: vec3<f32>,
    tri_count: u32,
};

struct CompactTri {
    p0: vec3<f32>,
    orig_index: u32,
    e1: vec3<f32>,
    _pad0: u32,
    e2: vec3<f32>,
    _pad1: u32,
};

struct ComputeTlasInstance {
    inv_row0: vec4<f32>,
    inv_row1: vec4<f32>,
    inv_row2: vec4<f32>,
    aabb_min: vec3<f32>,
    blas_node_offset: u32,
    aabb_max: vec3<f32>,
    blas_tri_offset: u32,
    custom_index: u32,
    mask: u32,
    _pad0: u32,
    _pad1: u32,
};

@group(0) @binding(0) var<uniform> params: BatchParams;
@group(0) @binding(1) var<storage, read> instances: array<ComputeTlasInstance>;
@group(0) @binding(2) var<storage, read> bvh_nodes: array<GpuBvhNode>;
@group(0) @binding(3) var<storage, read> tris: array<CompactTri>;
@group(0) @binding(4) var<storage, read> rays: array<RayQueryInput>;
@group(0) @binding(5) var<storage, read_write> hits: array<RayQueryHit>;
@group(0) @binding(6) var<storage, read_write> any_hits: array<u32>;

fn safe_inv_dir(dir: vec3<f32>) -> vec3<f32> {
    let sx = select(dir.x, 1e-9, abs(dir.x) < 1e-9);
    let sy = select(dir.y, 1e-9, abs(dir.y) < 1e-9);
    let sz = select(dir.z, 1e-9, abs(dir.z) < 1e-9);
    return vec3<f32>(1.0 / sx, 1.0 / sy, 1.0 / sz);
}

fn intersect_aabb(orig: vec3<f32>, inv_dir: vec3<f32>, bmin: vec3<f32>, bmax: vec3<f32>, t_min: f32, t_max: f32) -> f32 {
    let t0 = (bmin - orig) * inv_dir;
    let t1 = (bmax - orig) * inv_dir;
    let ts = min(t0, t1);
    let tb = max(t0, t1);
    let t_enter = max(max(ts.x, ts.y), max(ts.z, t_min));
    let t_exit = min(min(tb.x, tb.y), min(tb.z, t_max));
    return select(-1.0, t_enter, t_enter <= t_exit);
}

fn xform_point(inst: ComputeTlasInstance, p: vec3<f32>) -> vec3<f32> {
    let p4 = vec4<f32>(p, 1.0);
    return vec3<f32>(dot(inst.inv_row0, p4), dot(inst.inv_row1, p4), dot(inst.inv_row2, p4));
}

fn xform_dir(inst: ComputeTlasInstance, d: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(
        dot(inst.inv_row0.xyz, d),
        dot(inst.inv_row1.xyz, d),
        dot(inst.inv_row2.xyz, d),
    );
}

@compute @workgroup_size(64, 1, 1)
fn batch_closest_hit(@builtin(global_invocation_id) gid: vec3<u32>) {
    let idx = gid.x;
    if (idx >= params.ray_count) {
        return;
    }
    let r = rays[idx];
    let inv_world_dir = safe_inv_dir(r.dir);

    var best: RayQueryHit;
    best.t = r.t_max;
    best.u = 0.0;
    best.v = 0.0;
    best.primitive_index = 0u;
    best.instance_index = 0u;
    best.front_face = 0u;
    best.hit = 0u;
    best._pad = 0u;

    let n_inst = params.instance_count;
    for (var ii: u32 = 0u; ii < n_inst; ii = ii + 1u) {
        let inst = instances[ii];
        if ((inst.mask & 0xFFu) == 0u) {
            continue;
        }
        if (intersect_aabb(r.origin, inv_world_dir, inst.aabb_min, inst.aabb_max, r.t_min, best.t) < 0.0) {
            continue;
        }
        let loc_orig = xform_point(inst, r.origin);
        let loc_dir = xform_dir(inst, r.dir);
        let inv_loc_dir = safe_inv_dir(loc_dir);
        let node_base = inst.blas_node_offset;
        let tri_base = inst.blas_tri_offset;

        if (intersect_aabb(loc_orig, inv_loc_dir, bvh_nodes[node_base].aabb_min, bvh_nodes[node_base].aabb_max, r.t_min, best.t) < 0.0) {
            continue;
        }

        var stack: array<u32, 64>;
        var sp: i32 = 1;
        stack[0] = 0u;

        while (sp > 0) {
            sp = sp - 1;
            let local_idx = stack[sp];
            let node = bvh_nodes[node_base + local_idx];
            if (node.tri_count > 0u) {
                let first = node.right_or_first;
                for (var ti: u32 = 0u; ti < node.tri_count; ti = ti + 1u) {
                    let tri = tris[tri_base + first + ti];
                    let pvec = cross(loc_dir, tri.e2);
                    let det = dot(tri.e1, pvec);
                    if (abs(det) < 1e-8) { continue; }
                    let inv_det = 1.0 / det;
                    let tvec = loc_orig - tri.p0;
                    let u = dot(tvec, pvec) * inv_det;
                    if (u < 0.0 || u > 1.0) { continue; }
                    let qvec = cross(tvec, tri.e1);
                    let v = dot(loc_dir, qvec) * inv_det;
                    if (v < 0.0 || u + v > 1.0) { continue; }
                    let t = dot(tri.e2, qvec) * inv_det;
                    if (t >= r.t_min && t < best.t) {
                        best.t = t;
                        best.u = u;
                        best.v = v;
                        best.primitive_index = tri.orig_index;
                        best.instance_index = inst.custom_index;
                        best.front_face = select(0u, 1u, det > 0.0);
                        best.hit = 1u;
                    }
                }
            } else {
                let l_idx = local_idx + 1u;
                let r_idx = node.right_or_first;
                let tl = intersect_aabb(loc_orig, inv_loc_dir, bvh_nodes[node_base + l_idx].aabb_min, bvh_nodes[node_base + l_idx].aabb_max, r.t_min, best.t);
                let tr = intersect_aabb(loc_orig, inv_loc_dir, bvh_nodes[node_base + r_idx].aabb_min, bvh_nodes[node_base + r_idx].aabb_max, r.t_min, best.t);
                if (tl >= 0.0 && tr >= 0.0) {
                    if (tl <= tr) {
                        if (sp < 64) { stack[sp] = r_idx; sp = sp + 1; }
                        if (sp < 64) { stack[sp] = l_idx; sp = sp + 1; }
                    } else {
                        if (sp < 64) { stack[sp] = l_idx; sp = sp + 1; }
                        if (sp < 64) { stack[sp] = r_idx; sp = sp + 1; }
                    }
                } else if (tl >= 0.0) {
                    if (sp < 64) { stack[sp] = l_idx; sp = sp + 1; }
                } else if (tr >= 0.0) {
                    if (sp < 64) { stack[sp] = r_idx; sp = sp + 1; }
                }
            }
        }
    }
    hits[idx] = best;
}

@compute @workgroup_size(64, 1, 1)
fn batch_any_hit(@builtin(global_invocation_id) gid: vec3<u32>) {
    let idx = gid.x;
    if (idx >= params.ray_count) {
        return;
    }
    let r = rays[idx];
    let inv_world_dir = safe_inv_dir(r.dir);
    let n_inst = params.instance_count;
    var found = 0u;

    for (var ii: u32 = 0u; ii < n_inst; ii = ii + 1u) {
        let inst = instances[ii];
        if ((inst.mask & 0xFFu) == 0u) {
            continue;
        }
        if (intersect_aabb(r.origin, inv_world_dir, inst.aabb_min, inst.aabb_max, r.t_min, r.t_max) < 0.0) {
            continue;
        }
        let loc_orig = xform_point(inst, r.origin);
        let loc_dir = xform_dir(inst, r.dir);
        let inv_loc_dir = safe_inv_dir(loc_dir);
        let node_base = inst.blas_node_offset;
        let tri_base = inst.blas_tri_offset;

        if (intersect_aabb(loc_orig, inv_loc_dir, bvh_nodes[node_base].aabb_min, bvh_nodes[node_base].aabb_max, r.t_min, r.t_max) < 0.0) {
            continue;
        }

        var stack: array<u32, 64>;
        var sp: i32 = 1;
        stack[0] = 0u;

        while (sp > 0) {
            sp = sp - 1;
            let local_idx = stack[sp];
            let node = bvh_nodes[node_base + local_idx];
            if (node.tri_count > 0u) {
                let first = node.right_or_first;
                for (var ti: u32 = 0u; ti < node.tri_count; ti = ti + 1u) {
                    let tri = tris[tri_base + first + ti];
                    let pvec = cross(loc_dir, tri.e2);
                    let det = dot(tri.e1, pvec);
                    if (abs(det) < 1e-8) { continue; }
                    let inv_det = 1.0 / det;
                    let tvec = loc_orig - tri.p0;
                    let u = dot(tvec, pvec) * inv_det;
                    if (u < 0.0 || u > 1.0) { continue; }
                    let qvec = cross(tvec, tri.e1);
                    let v = dot(loc_dir, qvec) * inv_det;
                    if (v < 0.0 || u + v > 1.0) { continue; }
                    let t = dot(tri.e2, qvec) * inv_det;
                    if (t >= r.t_min && t <= r.t_max) {
                        found = 1u;
                        break;
                    }
                }
                if (found != 0u) { break; }
            } else {
                let l_idx = local_idx + 1u;
                let r_idx = node.right_or_first;
                if (intersect_aabb(loc_orig, inv_loc_dir, bvh_nodes[node_base + l_idx].aabb_min, bvh_nodes[node_base + l_idx].aabb_max, r.t_min, r.t_max) >= 0.0 && sp < 64) {
                    stack[sp] = l_idx;
                    sp = sp + 1;
                }
                if (intersect_aabb(loc_orig, inv_loc_dir, bvh_nodes[node_base + r_idx].aabb_min, bvh_nodes[node_base + r_idx].aabb_max, r.t_min, r.t_max) >= 0.0 && sp < 64) {
                    stack[sp] = r_idx;
                    sp = sp + 1;
                }
            }
        }
        if (found != 0u) { break; }
    }
    any_hits[idx] = found;
}
