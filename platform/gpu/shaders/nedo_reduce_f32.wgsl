// Copyright 2026 Splatterface Games / Jetha.
// SPDX-License-Identifier: Apache-2.0
// Portable FP32 NeDO gradient RMS reduction + pool clear (@workgroup_size(64)).
// Separated from @workgroup_size(128) network shaders so DX12 WARP FXC executes
// with zero workgroup-size aliasing and uses standard atomic<u32> two's-complement storage.

struct NedoParams {
    n_verts: u32,
    n_parts: u32,
    v_off_f16: u32,
    graph_nbr_off: u32,
    pool_scale: f32,
    initial_log_scale: f32,
    max_log_scale: f32,
    _pad: u32,
    width: u32,
    dispatch_x: u32,
    _r1: u32,
    _r2: u32,
}

const NEDO_W: u32 = 96u;
const NEDO_POOL_BUCKETS: u32 = 16u;

const META_PEAK: u32 = 0u;
const META_SUMSQ: u32 = 64u;
const META_FREE: u32 = 128u;

@group(0) @binding(0) var<uniform> params: NedoParams;
@group(0) @binding(1) var<storage, read> w_f32: array<f32>;
@group(0) @binding(2) var<storage, read> w_vec: array<f32>;
@group(0) @binding(3) var<storage, read> graph: array<u32>;
@group(0) @binding(4) var<storage, read_write> vecs: array<vec4<f32>>;
@group(0) @binding(5) var<storage, read_write> hv_f32: array<f32>;
@group(0) @binding(6) var<storage, read_write> nedo_meta: array<f32>;
@group(0) @binding(7) var<storage, read_write> pool: array<atomic<u32>>;

var<workgroup> r_pk: array<f32, 64>;
var<workgroup> r_sq: array<f32, 64>;
var<workgroup> r_fr: array<f32, 64>;

@compute @workgroup_size(64)
fn nedo_reduce(@builtin(workgroup_id) wid: vec3<u32>, @builtin(local_invocation_index) li: u32) {
    let pid = wid.x;
    let n = params.n_verts;
    let stride = params.n_parts * 64u;
    if (pid == 0u) {
        let plen = NEDO_POOL_BUCKETS * NEDO_W;
        for (var idx = li; idx < plen; idx += 64u) { let _prev = atomicExchange(&pool[idx], 0u); }
    }
    var peak = 0.0;
    var free_cnt = 0.0;
    for (var i = pid * 64u + li; i < n; i += stride) {
        let g = vecs[i];
        let is_free = g.w > 0.5;
        let raw = select(vec3<f32>(0.0), clamp(g.xyz, vec3<f32>(-1.0e18), vec3<f32>(1.0e18)), is_free);
        vecs[n + i] = vec4<f32>(raw, select(0.0, 1.0, is_free));
        if (is_free) {
            let a = abs(raw);
            peak = max(peak, max(a.x, max(a.y, a.z)));
            free_cnt = free_cnt + 1.0;
        }
    }
    r_pk[li] = peak;
    r_fr[li] = free_cnt;
    workgroupBarrier();
    if (li < 8u) {
        var mp = 0.0; var sf = 0.0;
        let base = li * 8u;
        for (var k = 0u; k < 8u; k++) { mp = max(mp, r_pk[base + k]); sf = sf + r_fr[base + k]; }
        r_pk[li] = mp; r_fr[li] = sf;
    }
    workgroupBarrier();
    if (li == 0u) {
        var mp = 0.0; var sf = 0.0;
        for (var k = 0u; k < 8u; k++) { mp = max(mp, r_pk[k]); sf = sf + r_fr[k]; }
        r_pk[0] = mp; r_fr[0] = sf;
    }
    workgroupBarrier();
    let wg_peak = r_pk[0];
    let inv_peak = select(1.0, 1.0 / wg_peak, wg_peak > 0.0);
    var sq = 0.0;
    for (var i = pid * 64u + li; i < n; i += stride) {
        let r = vecs[n + i];
        if (r.w > 0.5) {
            let s = r.xyz * inv_peak;
            sq = sq + dot(s, s);
        }
    }
    r_sq[li] = sq;
    workgroupBarrier();
    if (li < 8u) {
        var acc = 0.0;
        let base = li * 8u;
        for (var k = 0u; k < 8u; k++) { acc = acc + r_sq[base + k]; }
        r_sq[li] = acc;
    }
    workgroupBarrier();
    if (li == 0u) {
        var acc = 0.0;
        for (var k = 0u; k < 8u; k++) { acc = acc + r_sq[k]; }
        nedo_meta[META_PEAK + pid] = wg_peak;
        nedo_meta[META_SUMSQ + pid] = acc;
        nedo_meta[META_FREE + pid] = r_fr[0];
    }
}
