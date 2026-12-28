// The waves of what moves through water, on top of its own. wakes_run.wgsl makes them.
@group(2) @binding(3) var wakes: texture_2d_array<f32>;
@group(2) @binding(4) var wakes_before: texture_2d_array<f32>;
@group(2) @binding(5) var repeated: sampler;

// Half of the sides of the two squares, and of their cells. As in wakes.rs.
const WAKES_REACH: vec2<f32> = vec2<f32>(32.0, 128.0);
const WAKES_CELL: vec2<f32> = vec2<f32>(0.25, 1.0);

struct Wake {
    up: f32,
    slope: vec2<f32>,
    lost: vec3<f32>,    // as `Swell::lost`
    white: f32,
};

// Those that are shorter than a few times `fine` metres fade away.
fn wake_in(at: vec2<f32>, fine: f32, last: bool) -> Wake {
    var out = Wake(0.0, vec2<f32>(0.0), vec3<f32>(0.0), 0.0);
    if (water.stirred.x == 0.0) {
        return out;
    }
    let away = abs(at - select(water.wakes.xy, water.wakes.zw, last));
    let far = max(away.x, away.y);
    for (var i = 1; i >= 0; i = i - 1) {
        if (far >= WAKES_REACH[i]) {
            continue;
        }
        let uv = at / (2.0 * WAKES_REACH[i]);
        let level = log2(max(fine / WAKES_CELL[i], 1e-3));
        if (last) {
            out.up = out.up + textureSampleLevel(wakes_before, repeated, uv, i * 2, level).x;
            continue;
        }
        let here = textureSampleLevel(wakes, repeated, uv, i * 2, level);
        out.up = out.up + here.x;
        out.slope = out.slope + here.yz;
        // The finer one counts where it reaches.
        out.white = mix(out.white, here.w, 1.0 - smoothstep(0.6, 0.75, far / WAKES_REACH[i]));
        if (level > 0.0) {
            let squares = textureSampleLevel(wakes, repeated, uv, i * 2 + 1, level).xyz;
            out.lost = out.lost + max(squares - vec3<f32>(here.yz * here.yz, here.y * here.z), vec3<f32>(0.0, 0.0, -1.0));
        }
    }
    return out;
}
