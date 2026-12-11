// Copyright 2026 Splatterface Games / Jetha.
// SPDX-License-Identifier: Apache-2.0
// Portable FP32 NeDO network pipeline (B = 1 vertex per power-of-two 128-thread workgroup,
// WebGPU / Vulkan / DX12 / DX12-WARP DXC & FXC compatible, zero optional features).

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
const NEDO_TINY: f32 = 1.1754944e-38;
const NEDO_LN_EPS: f32 = 1.0e-5;
const NEDO_MIN_LOG_SCALE: f32 = -20.0;

const OFF_W1: u32 = 0u;
const OFF_W2: u32 = 1536u;
const OFF_WP: u32 = 10752u;
const OFF_W3: u32 = 19968u;
const OFF_W4: u32 = 56832u;
const OFF_WD1: u32 = 93696u;
const OFF_WD2: u32 = 102912u;
const OFF_WS1: u32 = 104448u;
const OFF_WS2: u32 = 113664u;

const OFF_B1: u32 = 0u;
const OFF_B2: u32 = 96u;
const OFF_N1_G: u32 = 192u;
const OFF_N1_B: u32 = 288u;
const OFF_BP: u32 = 384u;
const OFF_N2_G: u32 = 480u;
const OFF_N2_B: u32 = 576u;
const OFF_B3: u32 = 672u;
const OFF_B4: u32 = 1056u;
const OFF_OUT_G: u32 = 1152u;
const OFF_OUT_B: u32 = 1248u;
const OFF_BD1: u32 = 1344u;
const OFF_BD2: u32 = 1440u;
const OFF_BS1: u32 = 1456u;
const OFF_BS2: u32 = 1552u;

const META_PEAK: u32 = 0u;
const META_SUMSQ: u32 = 64u;
const META_FREE: u32 = 128u;
const META_LOG_SCALE: u32 = 192u;

// Flat workgroup shared memory layout (256 floats = 1 KiB):
//   [0..16):    smem_in (9 features)
//   [16..112):  smem_a (96 channels)
//   [112..208): smem_mid (96 channels)
//   [208..224): smem_r0 (16 reduction slots)
//   [224]:      smem_stat (scalar mean / inv-std)
const SM_IN: u32 = 0u;
const SM_A: u32 = 16u;
const SM_MID: u32 = 112u;
const SM_R0: u32 = 208u;
const SM_STAT: u32 = 224u;

@group(0) @binding(0) var<uniform> params: NedoParams;
@group(0) @binding(1) var<storage, read> w_f32: array<f32>;
@group(0) @binding(2) var<storage, read> w_vec: array<f32>;
@group(0) @binding(3) var<storage, read> graph: array<u32>;
@group(0) @binding(4) var<storage, read_write> vecs: array<vec4<f32>>;
@group(0) @binding(5) var<storage, read_write> hv_f32: array<f32>;
@group(0) @binding(6) var<storage, read_write> nedo_meta: array<f32>;
@group(0) @binding(7) var<storage, read_write> pool: array<atomic<u32>>;

var<workgroup> smem: array<f32, 256>;

fn safe_tanh(x: f32) -> f32 {
    let cx = clamp(x, -20.0, 20.0);
    let e = exp(-2.0 * abs(cx));
    let t = (1.0 - e) / (1.0 + e);
    return select(-t, t, cx >= 0.0);
}
fn soft_clip(v: f32) -> f32 { return 10.0 * safe_tanh(v * 0.1); }
fn silu1(x: f32) -> f32 { return x / (1.0 + exp(-clamp(x, -80.0, 80.0))); }
fn erf_f32(x: f32) -> f32 {
    let s = select(-1.0, 1.0, x >= 0.0);
    let ax = abs(x);
    let t = 1.0 / (1.0 + 0.3275911 * ax);
    let poly = ((((1.061405429 * t - 1.453152027) * t + 1.421413741) * t - 0.284496736) * t + 0.254829592) * t;
    return s * (1.0 - poly * exp(-ax * ax));
}
fn gelu1(x: f32) -> f32 { return 0.5 * x * (1.0 + erf_f32(x * 0.70710678)); }

@compute @workgroup_size(128)
fn nedo_encode(
    @builtin(workgroup_id) wid: vec3<u32>,
    @builtin(local_invocation_index) tid: u32,
) {
    let v = wid.x + wid.y * params.dispatch_x;
    let n = params.n_verts;
    let valid = v < n;

    if (valid && tid == 0u) {
        var g_peak = 0.0;
        let np = params.n_parts;
        for (var p = 0u; p < np; p++) { g_peak = max(g_peak, nedo_meta[META_PEAK + p]); }
        var sum_sq = 0.0;
        var sum_free = 0.0;
        for (var p = 0u; p < np; p++) {
            let pk = nedo_meta[META_PEAK + p];
            let ratio = select(0.0, pk / g_peak, g_peak > 0.0);
            sum_sq = sum_sq + nedo_meta[META_SUMSQ + p] * ratio * ratio;
            sum_free = sum_free + nedo_meta[META_FREE + p];
        }
        let denom = max(3.0 * sum_free, 1.0);
        let rms = max(g_peak * sqrt(max(sum_sq / denom, NEDO_TINY)), NEDO_TINY);
        let ls = vec3<f32>(nedo_meta[META_LOG_SCALE], nedo_meta[META_LOG_SCALE + 1u], nedo_meta[META_LOG_SCALE + 2u]);
        let stp = max(exp(ls), vec3<f32>(NEDO_TINY));

        var sgn = vec3<f32>(1.0);
        if (params._pad != 0u) {
            let oct = params._pad - 1u;
            sgn = vec3<f32>(
                select(1.0, -1.0, (oct & 1u) != 0u),
                select(1.0, -1.0, (oct & 2u) != 0u),
                select(1.0, -1.0, (oct & 4u) != 0u),
            );
        }
        let raw4 = vecs[n + v];
        let is_free = raw4.w > 0.5;
        let raw = raw4.xyz * sgn;
        let lg = select(vec3<f32>(0.0), vecs[2u * n + v].xyz * sgn, is_free);
        let lu = select(vec3<f32>(0.0), vecs[3u * n + v].xyz * sgn, is_free);
        smem[SM_IN + 0u] = soft_clip(raw.x / rms);
        smem[SM_IN + 1u] = soft_clip(raw.y / rms);
        smem[SM_IN + 2u] = soft_clip(raw.z / rms);
        smem[SM_IN + 3u] = soft_clip(lg.x / rms);
        smem[SM_IN + 4u] = soft_clip(lg.y / rms);
        smem[SM_IN + 5u] = soft_clip(lg.z / rms);
        smem[SM_IN + 6u] = soft_clip(lu.x / stp.x);
        smem[SM_IN + 7u] = soft_clip(lu.y / stp.y);
        smem[SM_IN + 8u] = soft_clip(lu.z / stp.z);
    }
    workgroupBarrier();

    if (valid && tid < NEDO_W) {
        var z = w_vec[OFF_B1 + tid];
        for (var k = 0u; k < 9u; k++) {
            z = fma(smem[SM_IN + k], w_f32[OFF_W1 + k * NEDO_W + tid], z);
        }
        smem[SM_MID + tid] = silu1(z);
    }
    workgroupBarrier();

    let w = params.width;
    var h0 = 0.0;
    if (valid && tid < NEDO_W) {
        h0 = w_vec[OFF_B2 + tid];
        for (var k = 0u; k < w; k++) {
            h0 = fma(smem[SM_MID + k], w_f32[OFF_W2 + k * NEDO_W + tid], h0);
        }
        smem[SM_A + tid] = h0;
    }
    workgroupBarrier();

    if (tid < 16u) {
        var sum = 0.0;
        for (var k = tid; k < 96u; k += 16u) { sum = sum + smem[SM_A + k]; }
        smem[SM_R0 + tid] = sum;
    }
    workgroupBarrier();
    if (tid == 0u) {
        var tot = 0.0;
        for (var k = 0u; k < 16u; k++) { tot = tot + smem[SM_R0 + k]; }
        smem[SM_STAT] = tot * (1.0 / 96.0);
    }
    workgroupBarrier();
    let d0 = h0 - smem[SM_STAT];
    if (valid && tid < NEDO_W) { smem[SM_A + tid] = d0 * d0; }
    workgroupBarrier();
    if (tid < 16u) {
        var sum = 0.0;
        for (var k = tid; k < 96u; k += 16u) { sum = sum + smem[SM_A + k]; }
        smem[SM_R0 + tid] = sum;
    }
    workgroupBarrier();
    if (tid == 0u) {
        var vtot = 0.0;
        for (var k = 0u; k < 16u; k++) { vtot = vtot + smem[SM_R0 + k]; }
        smem[SM_STAT] = inverseSqrt(vtot * (1.0 / 96.0) + NEDO_LN_EPS);
    }
    workgroupBarrier();
    if (valid && tid < NEDO_W) {
        let vn = d0 * smem[SM_STAT] * w_vec[OFF_N1_G + tid] + w_vec[OFF_N1_B + tid];
        hv_f32[v * NEDO_W + tid] = h0;
        hv_f32[params.v_off_f16 + v * NEDO_W + tid] = vn;
    }
}

@compute @workgroup_size(128)
fn nedo_update_graph(
    @builtin(workgroup_id) wid: vec3<u32>,
    @builtin(local_invocation_index) tid: u32,
) {
    let v = wid.x + wid.y * params.dispatch_x;
    let n = params.n_verts;
    let valid = v < n;
    let v_off = params.v_off_f16;
    let n2_off = 2u * v_off;
    let nbr_off = params.graph_nbr_off;

    var h0 = 0.0;
    if (valid && tid < NEDO_W) {
        h0 = hv_f32[v * NEDO_W + tid];
        let s0 = graph[v];
        let s1 = graph[v + 1u];
        let deg = max(s1 - s0, 1u);
        var acc = 0.0;
        for (var e = s0; e < s1; e++) {
            acc = acc + hv_f32[v_off + graph[nbr_off + e] * NEDO_W + tid];
        }
        smem[SM_MID + tid] = acc / f32(deg);
    }
    workgroupBarrier();

    let w = params.width;
    var h1 = 0.0;
    if (valid && tid < NEDO_W) {
        h1 = h0 + w_vec[OFF_BP + tid];
        for (var k = 0u; k < w; k++) {
            h1 = fma(smem[SM_MID + k], w_f32[OFF_WP + k * NEDO_W + tid], h1);
        }
        smem[SM_A + tid] = h1;
    }
    workgroupBarrier();

    if (tid < 16u) {
        var sum = 0.0;
        for (var k = tid; k < 96u; k += 16u) { sum = sum + smem[SM_A + k]; }
        smem[SM_R0 + tid] = sum;
    }
    workgroupBarrier();
    if (tid == 0u) {
        var tot = 0.0;
        for (var k = 0u; k < 16u; k++) { tot = tot + smem[SM_R0 + k]; }
        smem[SM_STAT] = tot * (1.0 / 96.0);
    }
    workgroupBarrier();
    let d1 = h1 - smem[SM_STAT];
    if (valid && tid < NEDO_W) { smem[SM_A + tid] = d1 * d1; }
    workgroupBarrier();
    if (tid < 16u) {
        var sum = 0.0;
        for (var k = tid; k < 96u; k += 16u) { sum = sum + smem[SM_A + k]; }
        smem[SM_R0 + tid] = sum;
    }
    workgroupBarrier();
    if (tid == 0u) {
        var vtot = 0.0;
        for (var k = 0u; k < 16u; k++) { vtot = vtot + smem[SM_R0 + k]; }
        smem[SM_STAT] = inverseSqrt(vtot * (1.0 / 96.0) + NEDO_LN_EPS);
    }
    workgroupBarrier();
    if (valid && tid < NEDO_W) {
        let n2 = d1 * smem[SM_STAT] * w_vec[OFF_N2_G + tid] + w_vec[OFF_N2_B + tid];
        hv_f32[v * NEDO_W + tid] = h1;
        hv_f32[n2_off + v * NEDO_W + tid] = n2;
    }
}

@compute @workgroup_size(128)
fn nedo_update_mlp(
    @builtin(workgroup_id) wid: vec3<u32>,
    @builtin(local_invocation_index) tid: u32,
) {
    let v = wid.x + wid.y * params.dispatch_x;
    let n = params.n_verts;
    let valid = v < n;
    let v_off = params.v_off_f16;
    let n2_off = 2u * v_off;

    let w = params.width;
    let n_chunks = w / 24u;
    var h2 = 0.0;
    if (valid && tid < NEDO_W) {
        h2 = hv_f32[v * NEDO_W + tid] + w_vec[OFF_B4 + tid];
        smem[SM_A + tid] = hv_f32[n2_off + v * NEDO_W + tid];
    }
    workgroupBarrier();

    for (var q = 0u; q < n_chunks; q++) {
        if (valid && tid < NEDO_W) {
            let out_ch = q * NEDO_W + tid;
            var m = w_vec[OFF_B3 + out_ch];
            for (var k = 0u; k < w; k++) {
                m = fma(smem[SM_A + k], w_f32[OFF_W3 + k * 384u + out_ch], m);
            }
            smem[SM_MID + tid] = gelu1(m);
        }
        workgroupBarrier();
        if (valid && tid < NEDO_W) {
            let w4_q = OFF_W4 + q * NEDO_W * NEDO_W;
            for (var k = 0u; k < w; k++) {
                h2 = fma(smem[SM_MID + k], w_f32[w4_q + k * NEDO_W + tid], h2);
            }
        }
        workgroupBarrier();
    }
    if (valid && tid < NEDO_W) {
        hv_f32[v_off + v * NEDO_W + tid] = h2;
    }
}

@compute @workgroup_size(128)
fn nedo_update_head(
    @builtin(workgroup_id) wid: vec3<u32>,
    @builtin(local_invocation_index) tid: u32,
) {
    let v = wid.x + wid.y * params.dispatch_x;
    let n = params.n_verts;
    let valid = v < n;
    let v_off = params.v_off_f16;

    var h2 = 0.0;
    if (valid && tid < NEDO_W) {
        h2 = hv_f32[v_off + v * NEDO_W + tid];
        smem[SM_A + tid] = h2;
    }
    workgroupBarrier();

    if (tid < 16u) {
        var sum = 0.0;
        for (var k = tid; k < 96u; k += 16u) { sum = sum + smem[SM_A + k]; }
        smem[SM_R0 + tid] = sum;
    }
    workgroupBarrier();
    if (tid == 0u) {
        var tot = 0.0;
        for (var k = 0u; k < 16u; k++) { tot = tot + smem[SM_R0 + k]; }
        smem[SM_STAT] = tot * (1.0 / 96.0);
    }
    workgroupBarrier();
    let d2 = h2 - smem[SM_STAT];
    if (valid && tid < NEDO_W) { smem[SM_A + tid] = d2 * d2; }
    workgroupBarrier();
    if (tid < 16u) {
        var sum = 0.0;
        for (var k = tid; k < 96u; k += 16u) { sum = sum + smem[SM_A + k]; }
        smem[SM_R0 + tid] = sum;
    }
    workgroupBarrier();
    if (tid == 0u) {
        var vtot = 0.0;
        for (var k = 0u; k < 16u; k++) { vtot = vtot + smem[SM_R0 + k]; }
        smem[SM_STAT] = inverseSqrt(vtot * (1.0 / 96.0) + NEDO_LN_EPS);
    }
    workgroupBarrier();
    if (valid && tid < NEDO_W) {
        let ov = d2 * smem[SM_STAT] * w_vec[OFF_OUT_G + tid] + w_vec[OFF_OUT_B + tid];
        let bucket = v & (NEDO_POOL_BUCKETS - 1u);
        let qv = i32(round(clamp(ov, -256.0, 256.0) * params.pool_scale));
        atomicAdd(&pool[bucket * NEDO_W + tid], bitcast<u32>(qv));
        smem[SM_MID + tid] = ov;
    }
    workgroupBarrier();

    let w = params.width;
    if (valid && tid < NEDO_W) {
        var dh = w_vec[OFF_BD1 + tid];
        for (var k = 0u; k < w; k++) {
            dh = fma(smem[SM_MID + k], w_f32[OFF_WD1 + k * NEDO_W + tid], dh);
        }
        smem[SM_A + tid] = silu1(dh);
    }
    workgroupBarrier();

    if (valid && tid < 3u) {
        var out = w_vec[OFF_BD2 + tid];
        for (var k = 0u; k < w; k++) {
            out = fma(smem[SM_A + k], w_f32[OFF_WD2 + k * 16u + tid], out);
        }
        smem[SM_R0 + tid] = safe_tanh(out);
    }
    workgroupBarrier();
    if (valid && tid == 0u) {
        var d = vec3<f32>(smem[SM_R0], smem[SM_R0 + 1u], smem[SM_R0 + 2u]);
        if (params._pad == 0u) {
            vecs[4u * n + v] = vec4<f32>(d, 0.0);
        } else {
            let oct = params._pad - 1u;
            let sgn = vec3<f32>(
                select(1.0, -1.0, (oct & 1u) != 0u),
                select(1.0, -1.0, (oct & 2u) != 0u),
                select(1.0, -1.0, (oct & 4u) != 0u),
            );
            d = d * sgn * 0.125;
            if (oct == 0u) {
                vecs[4u * n + v] = vec4<f32>(d, 0.0);
            } else {
                vecs[4u * n + v] = vec4<f32>(vecs[4u * n + v].xyz + d, 0.0);
            }
        }
    }
}

@compute @workgroup_size(128)
fn nedo_scale_step(@builtin(local_invocation_index) tid: u32) {
    if (tid < NEDO_W) {
        var acc = 0.0;
        for (var b = 0u; b < NEDO_POOL_BUCKETS; b++) {
            acc = acc + f32(bitcast<i32>(atomicLoad(&pool[b * NEDO_W + tid])));
            if (params._pad != 0u) {
                let _prev = atomicExchange(&pool[b * NEDO_W + tid], 0u);
            }
        }
        let denom = max(f32(params.n_verts), 1.0) * params.pool_scale;
        smem[SM_A + tid] = acc / denom;
    }
    workgroupBarrier();

    let w = params.width;
    if (tid < NEDO_W) {
        var h = w_vec[OFF_BS1 + tid];
        for (var k = 0u; k < w; k++) { h = fma(smem[SM_A + k], w_f32[OFF_WS1 + k * NEDO_W + tid], h); }
        smem[SM_MID + tid] = silu1(h);
    }
    workgroupBarrier();

    if (tid < 3u) {
        var s = w_vec[OFF_BS2 + tid];
        for (var k = 0u; k < w; k++) { s = fma(smem[SM_MID + k], w_f32[OFF_WS2 + k * 16u + tid], s); }
        let ctrl = 2.0 * safe_tanh(s * 0.5) - 1.0;
        if (params._pad == 0u) {
            nedo_meta[META_LOG_SCALE + tid] = clamp(nedo_meta[META_LOG_SCALE + tid] + ctrl, NEDO_MIN_LOG_SCALE, params.max_log_scale);
        } else {
            smem[SM_A + tid] = ctrl;
        }
    }
    workgroupBarrier();
    if (params._pad != 0u && tid == 0u) {
        let c_iso = (smem[SM_A] + smem[SM_A + 1u] + smem[SM_A + 2u]) * (1.0 / 3.0) * 0.125;
        let oct = params._pad - 1u;
        let acc_c = select(nedo_meta[195u] + c_iso, c_iso, oct == 0u);
        if (oct == 7u) {
            nedo_meta[META_LOG_SCALE] = clamp(nedo_meta[META_LOG_SCALE] + acc_c, NEDO_MIN_LOG_SCALE, params.max_log_scale);
            nedo_meta[META_LOG_SCALE + 1u] = clamp(nedo_meta[META_LOG_SCALE + 1u] + acc_c, NEDO_MIN_LOG_SCALE, params.max_log_scale);
            nedo_meta[META_LOG_SCALE + 2u] = clamp(nedo_meta[META_LOG_SCALE + 2u] + acc_c, NEDO_MIN_LOG_SCALE, params.max_log_scale);
            nedo_meta[195u] = 0.0;
        } else {
            nedo_meta[195u] = acc_c;
        }
    }
}
