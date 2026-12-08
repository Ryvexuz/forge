// Vector2D GPU compute kernels using non-overlapping @group(0) bindings.

struct RasterParams {
    dims: vec4<u32>, // width, height, edge_count, fill_rule (0 = NonZero, 1 = EvenOdd)
}

@group(0) @binding(0) var<uniform> rparams: RasterParams;
@group(0) @binding(1) var<storage, read> edges: array<vec4<f32>>;
@group(0) @binding(2) var<storage, read_write> out_mask: array<f32>;

@compute @workgroup_size(16, 16)
fn raster_mask(@builtin(global_invocation_id) gid: vec3<u32>) {
    let w = rparams.dims.x;
    let h = rparams.dims.y;
    if (gid.x >= w || gid.y >= h) {
        return;
    }
    let w_f = f32(w);
    let px_f = f32(gid.x);
    let px_right = f32(gid.x + 1u);
    let y_top = f32(gid.y);
    let y_bot = f32(gid.y + 1u);
    let edge_count = rparams.dims.z;

    var acc: f32 = 0.0;
    for (var i: u32 = 0u; i < edge_count; i = i + 1u) {
        let e = edges[i];
        let y_min = min(e.y, e.w);
        let y_max = max(e.y, e.w);
        if (y_max <= y_top || y_min >= y_bot) {
            continue;
        }
        let dy_full = e.w - e.y;
        let dx_full = e.z - e.x;
        var t0: f32 = 0.0;
        if (e.y < y_top) {
            t0 = (y_top - e.y) / dy_full;
        } else if (e.y > y_bot) {
            t0 = (y_bot - e.y) / dy_full;
        }
        var t1: f32 = 1.0;
        if (e.w < y_top) {
            t1 = (y_top - e.y) / dy_full;
        } else if (e.w > y_bot) {
            t1 = (y_bot - e.y) / dy_full;
        }

        let sx0 = e.x + t0 * dx_full;
        let sy0 = clamp(e.y + t0 * dy_full, y_top, y_bot);
        let sx1 = e.x + t1 * dx_full;
        let sy1 = clamp(e.y + t1 * dy_full, y_top, y_bot);
        let sdy = sy1 - sy0;
        if (abs(sdy) <= 1e-12) {
            continue;
        }

        let x_min = min(sx0, sx1);
        let x_max = max(sx0, sx1);
        if (x_max <= 0.0 || x_max <= px_f) {
            acc = acc + sdy;
            continue;
        }
        if (x_min >= w_f || x_min >= px_right) {
            continue;
        }

        let sdx = sx1 - sx0;
        if (abs(sdx) <= 1e-9) {
            let mid = clamp(0.5 * (sx0 + sx1), 0.0, w_f - 1e-6);
            let col = floor(mid);
            if (col < px_f) {
                acc = acc + sdy;
            } else if (col == px_f) {
                acc = acc + sdy * (1.0 - (mid - px_f));
            }
            continue;
        }

        var lx: f32;
        var ly: f32;
        var rx: f32;
        var ry: f32;
        var dir_sign: f32;
        if (sx0 < sx1) {
            lx = sx0; ly = sy0; rx = sx1; ry = sy1; dir_sign = 1.0;
        } else {
            lx = sx1; ly = sy1; rx = sx0; ry = sy0; dir_sign = -1.0;
        }
        let slope_y_per_x = (ry - ly) / (rx - lx);

        if (lx < px_f) {
            let left_end = min(rx, px_f);
            acc = acc + (left_end - lx) * slope_y_per_x * dir_sign;
        }
        let px0 = max(max(lx, 0.0), px_f);
        let px1 = min(min(rx, w_f), px_right);
        if (px1 > px0) {
            let sub_dy = (px1 - px0) * slope_y_per_x * dir_sign;
            let mid_local = 0.5 * (px0 + px1) - px_f;
            acc = acc + sub_dy * (1.0 - mid_local);
        }
    }

    var cov: f32 = 0.0;
    if (rparams.dims.w == 0u) {
        cov = clamp(abs(acc), 0.0, 1.0);
    } else {
        let aw = abs(acc);
        let m = aw - 2.0 * floor(aw * 0.5);
        var v = m;
        if (m > 1.0) {
            v = 2.0 - m;
        }
        cov = clamp(v, 0.0, 1.0);
    }
    out_mask[gid.y * w + gid.x] = cov;
}

struct GpuStop {
    stop_info: vec4<f32>,  // x = offset
    color: vec4<f32>,      // r, g, b, a
}

struct BlendParams {
    dims: vec4<u32>,         // width, height, paint_kind (0=Solid,1=Lin,2=Rad), spread (0=Pad,1=Reflect,2=Repeat)
    flags: vec4<u32>,        // stop_count, has_clip, zero_len_or_bad, 0
    solid_color: vec4<f32>,  // r, g, b, a
    grad_a: vec4<f32>,       // opacity, x1, y1, x2
    grad_b: vec4<f32>,       // y2, cx, cy, r
    grad_c: vec4<f32>,       // fx_clamped, fy_clamped, fdx, fdy
    inv_row0: vec4<f32>,     // a, c, e, bg_r
    inv_row1: vec4<f32>,     // b, d, f, bg_g
    bg_ba: vec4<f32>,        // bg_b, bg_a, 0, 0
}

@group(0) @binding(3) var<uniform> bparams: BlendParams;
@group(0) @binding(4) var<storage, read> stops: array<GpuStop>;
@group(0) @binding(5) var<storage, read> mask_buf: array<f32>;
@group(0) @binding(6) var<storage, read> clip_buf: array<f32>;
@group(0) @binding(7) var<storage, read_write> fb: array<vec4<f32>>;

@compute @workgroup_size(16, 16)
fn clear_fb(@builtin(global_invocation_id) gid: vec3<u32>) {
    let w = bparams.dims.x;
    let h = bparams.dims.y;
    if (gid.x >= w || gid.y >= h) {
        return;
    }
    let ba = clamp(bparams.bg_ba.y, 0.0, 1.0);
    let br = clamp(bparams.inv_row0.w, 0.0, 1.0) * ba;
    let bg = clamp(bparams.inv_row1.w, 0.0, 1.0) * ba;
    let bb = clamp(bparams.bg_ba.x, 0.0, 1.0) * ba;
    fb[gid.y * w + gid.x] = vec4<f32>(br, bg, bb, ba);
}

fn apply_spread(t: f32, spread: u32) -> f32 {
    if (spread == 0u) {
        return clamp(t, 0.0, 1.0);
    } else if (spread == 2u) {
        return t - floor(t);
    } else {
        let m = t - 2.0 * floor(t * 0.5);
        if (m > 1.0) {
            return 2.0 - m;
        }
        return m;
    }
}

fn sample_stops(t: f32, count: u32) -> vec4<f32> {
    if (count == 0u) {
        return vec4<f32>(0.0, 0.0, 0.0, 0.0);
    }
    if (count == 1u || t <= stops[0].stop_info.x) {
        return stops[0].color;
    }
    let last_idx = count - 1u;
    if (t >= stops[last_idx].stop_info.x) {
        return stops[last_idx].color;
    }
    for (var i: u32 = 0u; i < last_idx; i = i + 1u) {
        let s0 = stops[i];
        let s1 = stops[i + 1u];
        if (t <= s1.stop_info.x) {
            let span = s1.stop_info.x - s0.stop_info.x;
            if (span <= 1e-12) {
                return s1.color;
            }
            let f = clamp((t - s0.stop_info.x) / span, 0.0, 1.0);
            return mix(s0.color, s1.color, f);
        }
    }
    return stops[last_idx].color;
}

@compute @workgroup_size(16, 16)
fn blend_layer(@builtin(global_invocation_id) gid: vec3<u32>) {
    let w = bparams.dims.x;
    let h = bparams.dims.y;
    if (gid.x >= w || gid.y >= h) {
        return;
    }
    let idx = gid.y * w + gid.x;
    var raw_cov = mask_buf[idx];
    if (bparams.flags.y != 0u) {
        raw_cov = raw_cov * clip_buf[idx];
    }
    let cov = clamp(raw_cov * bparams.grad_a.x, 0.0, 1.0);
    if (cov <= 0.0) {
        return;
    }

    var src = bparams.solid_color;
    let paint_kind = bparams.dims.z;
    if (paint_kind == 1u) {
        let count = bparams.flags.x;
        if (bparams.flags.z != 0u && count > 0u) {
            src = stops[count - 1u].color;
        } else {
            let sx = f32(gid.x) + 0.5;
            let sy = f32(gid.y) + 0.5;
            let px = bparams.inv_row0.x * sx + bparams.inv_row0.y * sy + bparams.inv_row0.z;
            let py = bparams.inv_row1.x * sx + bparams.inv_row1.y * sy + bparams.inv_row1.z;
            let dx = bparams.grad_a.w - bparams.grad_a.y;
            let dy = bparams.grad_b.x - bparams.grad_a.z;
            let len_sq = dx * dx + dy * dy;
            let t = ((px - bparams.grad_a.y) * dx + (py - bparams.grad_a.z) * dy) / len_sq;
            src = sample_stops(apply_spread(t, bparams.dims.w), count);
        }
    } else if (paint_kind == 2u) {
        let count = bparams.flags.x;
        if (bparams.flags.z != 0u && count > 0u) {
            src = stops[count - 1u].color;
        } else {
            let sx = f32(gid.x) + 0.5;
            let sy = f32(gid.y) + 0.5;
            let px = bparams.inv_row0.x * sx + bparams.inv_row0.y * sy + bparams.inv_row0.z;
            let py = bparams.inv_row1.x * sx + bparams.inv_row1.y * sy + bparams.inv_row1.z;
            let fx = bparams.grad_c.x;
            let fy = bparams.grad_c.y;
            let fdx = bparams.grad_c.z;
            let fdy = bparams.grad_c.w;
            let r = bparams.grad_b.w;
            let dx = px - fx;
            let dy = py - fy;
            if (abs(dx) <= 1e-12 && abs(dy) <= 1e-12) {
                src = sample_stops(apply_spread(0.0, bparams.dims.w), count);
            } else {
                let a = dx * dx + dy * dy;
                let b = 2.0 * (fdx * dx + fdy * dy);
                let c = fdx * fdx + fdy * fdy - r * r;
                let disc = max(b * b - 4.0 * a * c, 0.0);
                let u = (-b + sqrt(disc)) / (2.0 * a);
                var t: f32 = 1.0;
                if (u > 1e-12) {
                    t = 1.0 / u;
                }
                src = sample_stops(apply_spread(t, bparams.dims.w), count);
            }
        }
    }

    let alpha = clamp(src.a * cov, 0.0, 1.0);
    if (alpha <= 0.0) {
        return;
    }
    let inv = 1.0 - alpha;
    let d = fb[idx];
    fb[idx] = vec4<f32>(
        src.r * alpha + d.r * inv,
        src.g * alpha + d.g * inv,
        src.b * alpha + d.b * inv,
        alpha + d.a * inv,
    );
}

@group(0) @binding(8) var<uniform> qparams: vec4<u32>; // width, height, 0, 0
@group(0) @binding(9) var<storage, read> q_fb: array<vec4<f32>>;
@group(0) @binding(10) var<storage, read_write> q_out: array<u32>;

@compute @workgroup_size(16, 16)
fn quantize_rgba8(@builtin(global_invocation_id) gid: vec3<u32>) {
    let w = qparams.x;
    let h = qparams.y;
    if (gid.x >= w || gid.y >= h) {
        return;
    }
    let idx = gid.y * w + gid.x;
    let p = q_fb[idx];
    let r = u32(round(clamp(p.x, 0.0, 1.0) * 255.0));
    let g = u32(round(clamp(p.y, 0.0, 1.0) * 255.0));
    let b = u32(round(clamp(p.z, 0.0, 1.0) * 255.0));
    let a = u32(round(clamp(p.w, 0.0, 1.0) * 255.0));
    q_out[idx] = r | (g << 8u) | (b << 16u) | (a << 24u);
}

@group(0) @binding(11) var<storage, read> clip_parent_buf: array<f32>;
@group(0) @binding(12) var<storage, read_write> clip_child_buf: array<f32>;

@compute @workgroup_size(16, 16)
fn mul_clip_masks(@builtin(global_invocation_id) gid: vec3<u32>) {
    let w = qparams.x;
    let h = qparams.y;
    if (gid.x >= w || gid.y >= h) {
        return;
    }
    let idx = gid.y * w + gid.x;
    clip_child_buf[idx] = clamp(clip_child_buf[idx] * clip_parent_buf[idx], 0.0, 1.0);
}
