@group(0) @binding(0) var<uniform> g: Globals;
@group(0) @binding(1) var distances: texture_2d<f32>;

const TAPS: i32 = 12;
const RADIUS: f32 = 1.1;    // metres

fn limit() -> vec2<i32> {
    return vec2<i32>(textureDimensions(distances)) - 1;
}

// View-space position: right, up, and distance along the view.
fn position(pixel: vec2<i32>) -> vec3<f32> {
    let at = clamp(pixel, vec2<i32>(0), limit());
    let z = textureLoad(distances, at, 0).r;
    let ndc = (vec2<f32>(at) + 0.5) / vec2<f32>(limit() + 1) * 2.0 - 1.0;
    let wide = vec2<f32>(length(g.right.xyz), -length(g.up.xyz)) * widened(z);
    return vec3<f32>(ndc * wide, z);
}

// The way to the next pixel, from the one or the other side. Seen from the flatter one both lie on the
// same surface. Past the border of the picture there is none.
fn way_along(pixel: vec2<i32>, p: vec3<f32>, step: vec2<i32>) -> vec3<f32> {
    let a = position(pixel + step) - p;
    let b = p - position(pixel - step);
    let first = any(pixel - step < vec2<i32>(0));
    let last = any(pixel + step > limit());
    return select(b, a, !last && (first || abs(a.z) < abs(b.z)));
}

// Ambient occlusion from the depth of the scene at half size (McGuire et al. 2011). Red is the
// open share of the hemisphere, green the distance it belongs to.
@fragment
fn fs_occlusion(in: Quad) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(in.clip.xy);
    let p = position(pixel);
    let far = looks_away(p.z);
    if (far > 150.0) {
        return vec4<f32>(1.0, p.z, 0.0, 1.0);
    }
    let dx = way_along(pixel, p, vec2<i32>(1, 0));
    let dy = way_along(pixel, p, vec2<i32>(0, 1));
    var n = normalize(cross(dx, dy));
    n = n * select(1.0, -1.0, dot(n, select(p, vec3<f32>(0.0, 0.0, 1.0), is_parallel())) > 0.0);

    // Sixteen rotations in a tile of four by four. The blur averages exactly one tile.
    let cell = vec2<i32>(in.clip.xy) & vec2<i32>(3);
    let turn = f32((cell.x * 5 + cell.y * 3 + (cell.x ^ cell.y) * 6) & 15) / 16.0;
    let reach = min(0.5 * RADIUS / (widened(p.z) * g.right.w), 0.12 * f32(limit().y + 1));
    var shut = 0.0;
    for (var i = 0; i < TAPS; i = i + 1) {
        let r = (f32(i) + 0.3 + 0.7 * fract(turn * 7.0)) / f32(TAPS);
        let angle = (r * 5.0 + turn) * 6.2832;
        let step = vec2<f32>(cos(angle), sin(angle)) * (r * reach + 0.75);
        let v = position(pixel + vec2<i32>(step)) - p;
        let vv = dot(v, v);
        let near = max(1.0 - vv / (RADIUS * RADIUS), 0.0);
        shut = shut + near * near * max(dot(v, n) - 0.004 * far - 0.01, 0.0) / (sqrt(vv) + 0.05);
    }
    let open = clamp(1.0 - shut * 2.6 / f32(TAPS), 0.0, 1.0);
    return vec4<f32>(open, p.z, 0.0, 1.0);
}
