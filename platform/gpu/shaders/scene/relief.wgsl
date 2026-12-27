// How normal maps bend the light on a surface.

// Tangent and bitangent, the latter up along the picture.
struct Grid {
    t: vec3<f32>,
    b: vec3<f32>,
};

// From how position and coordinates change across the screen, for models without tangents.
fn grid_from(world: vec3<f32>, uv: vec2<f32>, n: vec3<f32>) -> Grid {
    let px = dpdx(world);
    let py = dpdy(world);
    let ux = dpdx(uv);
    let uy = dpdy(uv);
    let across = cross(py, n);
    let down = cross(n, px);
    let t = across * ux.x + down * uy.x;
    let b = across * ux.y + down * uy.y;
    let turn = select(-1.0, 1.0, dot(cross(px, py), n) > 0.0);
    let scale = turn * inverseSqrt(max(max(dot(t, t), dot(b, b)), 1e-30));
    return Grid(t * scale, b * -scale);
}

fn bent(n: vec3<f32>, grid: Grid, texel: vec3<f32>, relief: f32) -> vec3<f32> {
    // 128 of 255 stands for zero.
    var e = (texel * 255.0 - 128.0) / 127.0;
    // Compressed normal maps have two numbers, and the third one makes the length 1. Those that were
    // compressed as colors in between may have a little of a third one. None looks into the surface.
    if (e.z <= 0.0) {
        e.z = sqrt(max(1.0 - dot(e.xy, e.xy), 0.0));
    }
    return normalize(grid.t * (e.x * relief) + grid.b * (e.y * relief) + n * max(e.z, 1e-3));
}
