// Portable WGSL physics + block-Newton safeguard + DAT planar clamping kernels
// sharing `vecs_buf` and `meta_buf` directly with `GpuNedoKernel`.
// WebGPU baseline safe: <= 6 bindings, no f16, no subgroup ops, no float atomics.

struct SoftBodyUniforms {
    w0: vec4<u32>, // n_verts, batch_off, batch_cnt, flags (1=ground, 2=safeguard, 4=dat_clamp)
    w1: vec4<u32>, // bitcast(dt), bitcast(inv_dt2), bitcast(ground_y), bitcast(contact_k)
    w2: vec4<u32>, // bitcast(gx), bitcast(gy), bitcast(gz), bitcast(damping)
    w3: vec4<u32>, // bitcast(max_log_scale), tri_off, tet_off, hinge_off
    w4: vec4<u32>, // sphere_off, n_spheres, bitcast(friction), bitcast(max_step_fallback)
}

@group(0) @binding(0) var<uniform> sb: SoftBodyUniforms;
// Layout of `state` (`6 * N` vec4<f32>):
//   [0*N]: pos.xyz, inv_mass     [1*N]: x_pred.xyz, is_free
//   [2*N]: x_prev.xyz, 0         [3*N]: vel.xyz, 0
//   [4*N]: hess_diag.x, 0,0,0    [5*N]: pin_target.xyz, pin_k
@group(0) @binding(1) var<storage, read_write> state: array<vec4<f32>>;
@group(0) @binding(2) var<storage, read_write> nedo_vecs: array<vec4<f32>>;
@group(0) @binding(3) var<storage, read> nedo_meta: array<f32>;
@group(0) @binding(4) var<storage, read> geom_elem: array<vec4<f32>>;
@group(0) @binding(5) var<storage, read> batch_indices: array<u32>;

fn f_dt() -> f32 { return bitcast<f32>(sb.w1.x); }
fn f_inv_dt2() -> f32 { return bitcast<f32>(sb.w1.y); }
fn f_ground_y() -> f32 { return bitcast<f32>(sb.w1.z); }
fn f_contact_k() -> f32 { return bitcast<f32>(sb.w1.w); }
fn f_grav() -> vec3<f32> {
    return vec3<f32>(bitcast<f32>(sb.w2.x), bitcast<f32>(sb.w2.y), bitcast<f32>(sb.w2.z));
}
fn f_damping() -> f32 { return bitcast<f32>(sb.w2.w); }
fn f_max_log_scale() -> f32 { return bitcast<f32>(sb.w3.x); }
fn f_friction() -> f32 { return bitcast<f32>(sb.w4.z); }
fn f_max_step_fallback() -> f32 { return bitcast<f32>(sb.w4.w); }

@compute @workgroup_size(64)
fn sb_predict_substep(@builtin(global_invocation_id) gid: vec3<u32>, @builtin(num_workgroups) nwg: vec3<u32>) {
    let i = gid.x + gid.y * nwg.x * 64u;
    let n = sb.w0.x;
    if (i >= n) { return; }

    let p4 = state[i];
    let inv_m = p4.w;
    let x = p4.xyz;
    let v = state[3u * n + i].xyz;
    state[2u * n + i] = vec4<f32>(x, 0.0);
    if (inv_m > 0.0) {
        let dt = f_dt();
        let xp = x + v * dt + f_grav() * (dt * dt);
        state[n + i] = vec4<f32>(xp, 1.0);
        state[i] = vec4<f32>(xp, inv_m);
    } else {
        let pin4 = state[5u * n + i];
        let xp = select(x, pin4.xyz, pin4.w > 0.0);
        state[n + i] = vec4<f32>(xp, 0.0);
        state[i] = vec4<f32>(xp, 0.0);
    }
    nedo_vecs[2u * n + i] = vec4<f32>(0.0);
    nedo_vecs[3u * n + i] = vec4<f32>(0.0);
}

@compute @workgroup_size(64)
fn sb_begin_iter(@builtin(global_invocation_id) gid: vec3<u32>, @builtin(num_workgroups) nwg: vec3<u32>) {
    let i = gid.x + gid.y * nwg.x * 64u;
    let n = sb.w0.x;
    if (i >= n) { return; }

    let p4 = state[i];
    let inv_m = p4.w;
    if (inv_m <= 0.0) {
        nedo_vecs[i] = vec4<f32>(0.0, 0.0, 0.0, 0.0);
        state[4u * n + i] = vec4<f32>(1.0, 0.0, 0.0, 0.0);
        return;
    }

    let x = p4.xyz;
    let xp = state[n + i].xyz;
    let mass = 1.0 / inv_m;
    let coeff = mass * f_inv_dt2();
    var g = coeff * (x - xp);
    var h = coeff;

    let pin4 = state[5u * n + i];
    if (pin4.w > 0.0) {
        g = g + pin4.w * (x - pin4.xyz);
        h = h + pin4.w;
    }

    if ((sb.w0.w & 1u) != 0u) {
        let gy = f_ground_y();
        if (x.y < gy) {
            let ck = f_contact_k();
            g.y = g.y + ck * (x.y - gy);
            h = h + ck;
        }
    }

    let n_sph = sb.w4.y;
    let sph_off = sb.w4.x;
    let ck = f_contact_k();
    for (var s = 0u; s < n_sph; s++) {
        let sp = geom_elem[sph_off + s];
        let diff = x - sp.xyz;
        let dist = length(diff);
        if (dist < sp.w) {
            let nrm = select(vec3<f32>(0.0, 1.0, 0.0), diff / dist, dist > 1.0e-7);
            let pen = sp.w - dist;
            g = g - nrm * (ck * pen);
            h = h + ck;
        }
    }

    nedo_vecs[i] = vec4<f32>(g, 1.0);
    state[4u * n + i] = vec4<f32>(h, 0.0, 0.0, 0.0);
}

@compute @workgroup_size(64)
fn sb_tri_batch(@builtin(global_invocation_id) gid: vec3<u32>, @builtin(num_workgroups) nwg: vec3<u32>) {
    let idx = gid.x + gid.y * nwg.x * 64u;
    if (idx >= sb.w0.z) { return; }
    let n = sb.w0.x;
    let e = batch_indices[sb.w0.y + idx];
    let base = sb.w3.y + e * 3u;
    let v012 = geom_elem[base];
    let dm_inv = geom_elem[base + 1u]; // [a00, a01, a10, a11]
    let mat = geom_elem[base + 2u];    // [k_warp, k_weft, k_shear, thickness]

    let i0 = bitcast<u32>(v012.x);
    let i1 = bitcast<u32>(v012.y);
    let i2 = bitcast<u32>(v012.z);
    let area = v012.w;

    let x0 = state[i0].xyz;
    let x1 = state[i1].xyz;
    let x2 = state[i2].xyz;
    let e1 = x1 - x0;
    let e2 = x2 - x0;

    // Deformation gradient F (3x2) = [e1, e2] * Dm^{-1}
    let f0 = e1 * dm_inv.x + e2 * dm_inv.z;
    let f1 = e1 * dm_inv.y + e2 * dm_inv.w;

    // Orthotropic Saint-Venant / C2D membrane with Choi-Ko buckling clamp (clamp compressive strain)
    let e_uu = max(0.5 * (dot(f0, f0) - 1.0), 0.0);
    let e_vv = max(0.5 * (dot(f1, f1) - 1.0), 0.0);
    let e_uv = dot(f0, f1);

    let s0 = f0 * (mat.x * e_uu) + f1 * (mat.z * e_uv);
    let s1 = f1 * (mat.y * e_vv) + f0 * (mat.z * e_uv);
    let w_a = area * mat.w;

    let g1 = w_a * (s0 * dm_inv.x + s1 * dm_inv.y);
    let g2 = w_a * (s0 * dm_inv.z + s1 * dm_inv.w);
    let g0 = -(g1 + g2);

    let dm_sq1 = dm_inv.x * dm_inv.x + dm_inv.y * dm_inv.y;
    let dm_sq2 = dm_inv.z * dm_inv.z + dm_inv.w * dm_inv.w;
    let f_sq = dot(f0, f0) + dot(f1, f1);
    let k_iso = max(mat.x, max(mat.y, mat.z)) * max(1.0, 1.0 + 3.0 * (e_uu + e_vv) + f_sq);
    let h1 = w_a * k_iso * dm_sq1;
    let h2 = w_a * k_iso * dm_sq2;
    let h0 = h1 + h2;

    if (state[i0].w > 0.0) {
        nedo_vecs[i0] = vec4<f32>(nedo_vecs[i0].xyz + g0, 1.0);
        state[4u * n + i0].x += h0;
    }
    if (state[i1].w > 0.0) {
        nedo_vecs[i1] = vec4<f32>(nedo_vecs[i1].xyz + g1, 1.0);
        state[4u * n + i1].x += h1;
    }
    if (state[i2].w > 0.0) {
        nedo_vecs[i2] = vec4<f32>(nedo_vecs[i2].xyz + g2, 1.0);
        state[4u * n + i2].x += h2;
    }
}

@compute @workgroup_size(64)
fn sb_tet_batch(@builtin(global_invocation_id) gid: vec3<u32>, @builtin(num_workgroups) nwg: vec3<u32>) {
    let idx = gid.x + gid.y * nwg.x * 64u;
    if (idx >= sb.w0.z) { return; }
    let n = sb.w0.x;
    let e = batch_indices[sb.w0.y + idx];
    let base = sb.w3.z + e * 4u;
    let ids = geom_elem[base];
    let r0 = geom_elem[base + 1u]; // inv_dm row 0, vol0
    let r1 = geom_elem[base + 2u]; // inv_dm row 1, mu
    let r2 = geom_elem[base + 3u]; // inv_dm row 2, lam

    let i0 = bitcast<u32>(ids.x);
    let i1 = bitcast<u32>(ids.y);
    let i2 = bitcast<u32>(ids.z);
    let i3 = bitcast<u32>(ids.w);
    let vol0 = r0.w;
    let mu = r1.w;
    let lam = r2.w;
    let alpha_nh = 1.0 + mu / max(lam, 1.0e-9);

    let x0 = state[i0].xyz;
    let d1 = state[i1].xyz - x0;
    let d2 = state[i2].xyz - x0;
    let d3 = state[i3].xyz - x0;

    // Columns of F = Ds * inv_dm
    let fc0 = d1 * r0.x + d2 * r1.x + d3 * r2.x;
    let fc1 = d1 * r0.y + d2 * r1.y + d3 * r2.y;
    let fc2 = d1 * r0.z + d2 * r1.z + d3 * r2.z;

    let cof0 = cross(fc1, fc2);
    let cof1 = cross(fc2, fc0);
    let cof2 = cross(fc0, fc1);
    let j = dot(fc0, cof0);
    let scale_j = lam * (j - alpha_nh);

    let pc0 = mu * fc0 + scale_j * cof0;
    let pc1 = mu * fc1 + scale_j * cof1;
    let pc2 = mu * fc2 + scale_j * cof2;

    // H = vol0 * P * inv_dm^T
    let g1 = vol0 * (pc0 * r0.x + pc1 * r0.y + pc2 * r0.z);
    let g2 = vol0 * (pc0 * r1.x + pc1 * r1.y + pc2 * r1.z);
    let g3 = vol0 * (pc0 * r2.x + pc1 * r2.y + pc2 * r2.z);
    let g0 = -(g1 + g2 + g3);

    let ic = dot(fc0, fc0) + dot(fc1, fc1) + dot(fc2, fc2);
    let k_tet = vol0 * (mu + lam * max(1.0, ic + abs(j - alpha_nh) * sqrt(max(ic, 1.0))));
    let h1 = k_tet * dot(r0.xyz, r0.xyz);
    let h2 = k_tet * dot(r1.xyz, r1.xyz);
    let h3 = k_tet * dot(r2.xyz, r2.xyz);
    let h0 = h1 + h2 + h3;

    if (state[i0].w > 0.0) {
        nedo_vecs[i0] = vec4<f32>(nedo_vecs[i0].xyz + g0, 1.0);
        state[4u * n + i0].x += h0;
    }
    if (state[i1].w > 0.0) {
        nedo_vecs[i1] = vec4<f32>(nedo_vecs[i1].xyz + g1, 1.0);
        state[4u * n + i1].x += h1;
    }
    if (state[i2].w > 0.0) {
        nedo_vecs[i2] = vec4<f32>(nedo_vecs[i2].xyz + g2, 1.0);
        state[4u * n + i2].x += h2;
    }
    if (state[i3].w > 0.0) {
        nedo_vecs[i3] = vec4<f32>(nedo_vecs[i3].xyz + g3, 1.0);
        state[4u * n + i3].x += h3;
    }
}

@compute @workgroup_size(64)
fn sb_hinge_batch(@builtin(global_invocation_id) gid: vec3<u32>, @builtin(num_workgroups) nwg: vec3<u32>) {
    let idx = gid.x + gid.y * nwg.x * 64u;
    if (idx >= sb.w0.z) { return; }
    let n = sb.w0.x;
    let e = batch_indices[sb.w0.y + idx];
    let base = sb.w3.w + e * 2u;
    let ids = geom_elem[base];
    let hp = geom_elem[base + 1u]; // [rest_angle, k_bend, edge_len, 0]

    let v0 = bitcast<u32>(ids.x);
    let v1 = bitcast<u32>(ids.y);
    let v2 = bitcast<u32>(ids.z);
    let v3 = bitcast<u32>(ids.w);
    let rest_ang = hp.x;
    let kb = hp.y;

    let p0 = state[v0].xyz;
    let p1 = state[v1].xyz;
    let p2 = state[v2].xyz;
    let p3 = state[v3].xyz;

    let e_vec = p1 - p0;
    let elen = length(e_vec);
    if (elen <= 1.0e-7) { return; }
    let e_hat = e_vec / elen;

    let n1_raw = cross(e_vec, p2 - p0);
    let n2_raw = cross(p3 - p0, e_vec);
    let a1 = length(n1_raw);
    let a2 = length(n2_raw);
    if (a1 <= 1.0e-8 || a2 <= 1.0e-8) { return; }

    let n1 = n1_raw / a1;
    let n2 = n2_raw / a2;
    let cos_t = clamp(dot(n1, n2), -1.0, 1.0);
    let sin_t = dot(e_hat, cross(n1, n2));
    let theta = atan2(sin_t, cos_t);
    var d_theta = theta - rest_ang;
    if (d_theta > 3.14159265) { d_theta -= 6.2831853; }
    if (d_theta < -3.14159265) { d_theta += 6.2831853; }

    let coeff = kb * d_theta * elen;
    let inv_a1 = 1.0 / a1;
    let inv_a2 = 1.0 / a2;
    let g2 = -coeff * (elen * inv_a1) * n1;
    let g3 = -coeff * (elen * inv_a2) * n2;
    let u2 = dot(p2 - p0, e_hat) / elen;
    let u3 = dot(p3 - p0, e_hat) / elen;
    let g0 = -((1.0 - u2) * g2 + (1.0 - u3) * g3);
    let g1 = -(u2 * g2 + u3 * g3);

    let hb = kb * (elen * elen) * (inv_a1 + inv_a2);

    if (state[v0].w > 0.0) {
        nedo_vecs[v0] = vec4<f32>(nedo_vecs[v0].xyz + g0, 1.0);
        state[4u * n + v0].x += hb;
    }
    if (state[v1].w > 0.0) {
        nedo_vecs[v1] = vec4<f32>(nedo_vecs[v1].xyz + g1, 1.0);
        state[4u * n + v1].x += hb;
    }
    if (state[v2].w > 0.0) {
        nedo_vecs[v2] = vec4<f32>(nedo_vecs[v2].xyz + g2, 1.0);
        state[4u * n + v2].x += hb;
    }
    if (state[v3].w > 0.0) {
        nedo_vecs[v3] = vec4<f32>(nedo_vecs[v3].xyz + g3, 1.0);
        state[4u * n + v3].x += hb;
    }
}

@compute @workgroup_size(64)
fn sb_apply_safeguarded_step(@builtin(global_invocation_id) gid: vec3<u32>, @builtin(num_workgroups) nwg: vec3<u32>) {
    let i = gid.x + gid.y * nwg.x * 64u;
    let n = sb.w0.x;
    if (i >= n) { return; }

    let raw = nedo_vecs[n + i];
    if (raw.w <= 0.5 || state[i].w <= 0.0) {
        nedo_vecs[2u * n + i] = vec4<f32>(0.0);
        nedo_vecs[3u * n + i] = vec4<f32>(0.0);
        return;
    }

    let ls = clamp(
        vec3<f32>(nedo_meta[192u], nedo_meta[193u], nedo_meta[194u]),
        vec3<f32>(-20.0),
        vec3<f32>(f_max_log_scale()),
    );
    var upd = exp(ls) * nedo_vecs[4u * n + i].xyz;
    let g = raw.xyz;

    // Scalar isotropic diagonal Hessian trust-region & descent safeguard (`h_ii`)
    if ((sb.w0.w & 2u) != 0u) {
        let h_ii = max(state[4u * n + i].x, 1.0e-6);
        let dx_newt = -g / h_ii;
        let newt_norm = length(dx_newt);
        let trust = min(newt_norm, f_max_step_fallback());
        let upd_norm = length(upd);
        if (upd_norm > trust && upd_norm > 1.0e-9) {
            upd = upd * (trust / upd_norm);
        }
        if (dot(upd, g) > 0.0) {
            let cap = min(0.5, f_max_step_fallback() / max(newt_norm, 1.0e-9));
            upd = dx_newt * cap;
        }
    }

    let x_old = state[i].xyz;
    var x_new = x_old + upd;

    if ((sb.w0.w & 4u) != 0u) {
        if ((sb.w0.w & 1u) != 0u) {
            let gy = f_ground_y();
            if (x_new.y < gy) {
                x_new.y = gy;
            }
        }
        let n_sph = sb.w4.y;
        let sph_off = sb.w4.x;
        for (var s = 0u; s < n_sph; s++) {
            let sp = geom_elem[sph_off + s];
            let diff = x_new - sp.xyz;
            let dist = length(diff);
            if (dist < sp.w) {
                let nrm = select(vec3<f32>(0.0, 1.0, 0.0), diff / dist, dist > 1.0e-7);
                x_new = sp.xyz + nrm * sp.w;
            }
        }
    }

    state[i] = vec4<f32>(x_new, state[i].w);
    nedo_vecs[2u * n + i] = raw;
    nedo_vecs[3u * n + i] = vec4<f32>(x_new - x_old, 0.0);
}

@compute @workgroup_size(64)
fn sb_finish_substep(@builtin(global_invocation_id) gid: vec3<u32>, @builtin(num_workgroups) nwg: vec3<u32>) {
    let i = gid.x + gid.y * nwg.x * 64u;
    let n = sb.w0.x;
    if (i >= n) { return; }

    if (state[i].w <= 0.0) {
        state[3u * n + i] = vec4<f32>(0.0);
        return;
    }
    let dt = f_dt();
    var x = state[i].xyz;
    let x_prev = state[2u * n + i].xyz;
    var v = ((x - x_prev) / dt) * f_damping();

    if ((sb.w0.w & 4u) != 0u && (sb.w0.w & 1u) != 0u) {
        let gy = f_ground_y();
        if (x.y <= gy + 1.0e-5) {
            x.y = gy;
            state[i] = vec4<f32>(x, state[i].w);
            if (v.y < 0.0) { v.y = 0.0; }
            let fric = f_friction();
            v.x *= fric;
            v.z *= fric;
        }
    }
    state[3u * n + i] = vec4<f32>(v, 0.0);
}
