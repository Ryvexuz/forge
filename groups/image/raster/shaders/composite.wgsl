struct LayerOp {
    mode_and_flags: vec4<u32>, // x = blend mode (0..11), y = adjust_bc (0/1), z = clear_or_unused, w = active_flag
    params: vec4<f32>,         // x = coverage, y = brightness, z = contrast, w = 0
}

struct BatchUniform {
    counts: vec4<u32>, // x = pixel_count, y = active_layers (1..=6), z = clear_fb (0/1), w = tile_offset_pixels
    ops: array<LayerOp, 6>,
}

@group(0) @binding(0) var<uniform> params: BatchUniform;
@group(0) @binding(1) var<storage, read_write> fb: array<vec4<f32>>;
@group(0) @binding(2) var<storage, read> src0: array<vec4<f32>>;
@group(0) @binding(3) var<storage, read> src1: array<vec4<f32>>;
@group(0) @binding(4) var<storage, read> src2: array<vec4<f32>>;
@group(0) @binding(5) var<storage, read> src3: array<vec4<f32>>;
@group(0) @binding(6) var<storage, read> src4: array<vec4<f32>>;
@group(0) @binding(7) var<storage, read> src5: array<vec4<f32>>;

fn apply_bc(px: vec4<f32>, brightness: f32, contrast: f32) -> vec4<f32> {
    let a = px.w;
    if (a == 0.0) {
        return px;
    }
    let straight = px.xyz / a;
    let adj = clamp((straight - vec3<f32>(0.5)) * contrast + vec3<f32>(0.5) + brightness, vec3<f32>(0.0), vec3<f32>(1.0));
    return vec4<f32>(clamp(adj * a, vec3<f32>(0.0), vec3<f32>(a)), a);
}

fn soft_light_ch(b: f32, s: f32) -> f32 {
    if (s <= 0.5) {
        return b - (1.0 - 2.0 * s) * b * (1.0 - b);
    }
    var d: f32;
    if (b <= 0.25) {
        d = ((16.0 * b - 12.0) * b + 4.0) * b;
    } else {
        d = sqrt(b);
    }
    return b + (2.0 * s - 1.0) * (d - b);
}

fn hard_light_ch(b: f32, s: f32) -> f32 {
    if (s <= 0.5) {
        return 2.0 * b * s;
    }
    return 1.0 - 2.0 * (1.0 - b) * (1.0 - s);
}

fn blend_ch(cb: f32, cs: f32, mode: u32) -> f32 {
    switch (mode) {
        case 1u: { return cb * cs; } // Multiply
        case 2u: { return cb + cs - cb * cs; } // Screen
        case 3u: { return hard_light_ch(cs, cb); } // Overlay
        case 4u: { return min(cb, cs); } // Darken
        case 5u: { return max(cb, cs); } // Lighten
        case 6u: { // ColorDodge
            if (cb == 0.0) { return 0.0; }
            if (cs == 1.0) { return 1.0; }
            return min(cb / (1.0 - cs), 1.0);
        }
        case 7u: { // ColorBurn
            if (cb == 1.0) { return 1.0; }
            if (cs == 0.0) { return 0.0; }
            let comp = 1.0 - cb;
            if (comp >= cs) { return 0.0; }
            return 1.0 - comp / cs;
        }
        case 8u: { return hard_light_ch(cb, cs); } // HardLight
        case 9u: { return soft_light_ch(cb, cs); } // SoftLight
        case 10u: { return abs(cb - cs); } // Difference
        case 11u: { return cb + cs - 2.0 * cb * cs; } // Exclusion
        default: { return cs; }
    }
}

fn composite_one(backdrop: vec4<f32>, raw_src: vec4<f32>, op: LayerOp) -> vec4<f32> {
    var source = raw_src;
    if (op.mode_and_flags.y != 0u) {
        source = apply_bc(source, op.params.y, op.params.z);
    }
    let coverage = op.params.x;
    let alpha = source.w * coverage;
    if (alpha == 0.0) {
        return backdrop;
    }
    let scaled = vec4<f32>(source.xyz * coverage, alpha);
    let mode = op.mode_and_flags.x;
    if (mode == 0u) {
        let out = scaled + backdrop * (1.0 - scaled.w);
        let a = clamp(out.w, 0.0, 1.0);
        return vec4<f32>(clamp(out.xyz, vec3<f32>(0.0), vec3<f32>(a)), a);
    }
    let ab = backdrop.w;
    if (ab == 0.0) {
        let a = clamp(scaled.w, 0.0, 1.0);
        return vec4<f32>(clamp(scaled.xyz, vec3<f32>(0.0), vec3<f32>(a)), a);
    }
    let inv_ab = 1.0 / ab;
    let inv_as = 1.0 / source.w;
    let cb0 = min(backdrop.x * inv_ab, 1.0);
    let cb1 = min(backdrop.y * inv_ab, 1.0);
    let cb2 = min(backdrop.z * inv_ab, 1.0);
    let cs0 = min(source.x * inv_as, 1.0);
    let cs1 = min(source.y * inv_as, 1.0);
    let cs2 = min(source.z * inv_as, 1.0);

    let r0 = scaled.x * (1.0 - ab) + backdrop.x * (1.0 - alpha) + alpha * ab * blend_ch(cb0, cs0, mode);
    let r1 = scaled.y * (1.0 - ab) + backdrop.y * (1.0 - alpha) + alpha * ab * blend_ch(cb1, cs1, mode);
    let r2 = scaled.z * (1.0 - ab) + backdrop.z * (1.0 - alpha) + alpha * ab * blend_ch(cb2, cs2, mode);
    let a = clamp(alpha + ab * (1.0 - alpha), 0.0, 1.0);
    return vec4<f32>(clamp(vec3<f32>(r0, r1, r2), vec3<f32>(0.0), vec3<f32>(a)), a);
}

@compute @workgroup_size(256)
fn composite_batch6(@builtin(global_invocation_id) gid: vec3<u32>) {
    let local_idx = gid.x;
    if (local_idx >= params.counts.x) {
        return;
    }
    let idx = params.counts.w + local_idx;
    let layer_count = params.counts.y;
    var acc = fb[idx];
    if (params.counts.z != 0u) {
        acc = vec4<f32>(0.0);
    }
    if (layer_count >= 1u) { acc = composite_one(acc, src0[idx], params.ops[0]); }
    if (layer_count >= 2u) { acc = composite_one(acc, src1[idx], params.ops[1]); }
    if (layer_count >= 3u) { acc = composite_one(acc, src2[idx], params.ops[2]); }
    if (layer_count >= 4u) { acc = composite_one(acc, src3[idx], params.ops[3]); }
    if (layer_count >= 5u) { acc = composite_one(acc, src4[idx], params.ops[4]); }
    if (layer_count >= 6u) { acc = composite_one(acc, src5[idx], params.ops[5]); }
    fb[idx] = acc;
}
