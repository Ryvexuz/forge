@group(0) @binding(0) var<uniform> g: Globals;
@group(0) @binding(1) var depth: texture_depth_multisampled_2d;

const TAPS: i32 = 12;
const RADIUS: f32 = 1.1;    // metres

fn limit() -> vec2<i32> {
    return vec2<i32>(textureDimensions(depth)) - 1;
}

// View-space position: right, up, and distance along the view.
fn position(pixel: vec2<i32>) -> vec3<f32> {
    let at = clamp(pixel, vec2<i32>(0), limit());
    let z = g.up.w / max(textureLoad(depth, at, 0), 1e-7);
    let ndc = (vec2<f32>(at) + 0.5) / vec2<f32>(limit() + 1) * 2.0 - 1.0;
    return vec3<f32>(ndc.x * length(g.right.xyz), -ndc.y * length(g.up.xyz), 1.0) * z;
}

fn nearer(a: vec3<f32>, b: vec3<f32>) -> vec3<f32> {
    return select(b, a, abs(a.z) < abs(b.z));
}

// Ambient occlusion from the depth of the scene at half size (McGuire et al. 2011). Red is the
// open share of the hemisphere, green the distance it belongs to.
@fragment
fn fs_occlusion(in: Quad) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(in.clip.xy) * 2 + 1;
    let p = position(pixel);
    if (p.z > 150.0) {
        return vec4<f32>(1.0, p.z, 0.0, 1.0);
    }
    // The flatter of the two neighbours on each axis lies on the same surface.
    let dx = nearer(position(pixel + vec2<i32>(1, 0)) - p, p - position(pixel - vec2<i32>(1, 0)));
    let dy = nearer(position(pixel + vec2<i32>(0, 1)) - p, p - position(pixel - vec2<i32>(0, 1)));
    var n = normalize(cross(dx, dy));
    n = n * select(1.0, -1.0, dot(n, p) > 0.0);

    // Sixteen rotations in a tile of four by four. The blur averages exactly one tile.
    let cell = vec2<i32>(in.clip.xy) & vec2<i32>(3);
    let turn = f32((cell.x * 5 + cell.y * 3 + (cell.x ^ cell.y) * 6) & 15) / 16.0;
    let reach = min(RADIUS / (p.z * g.right.w), 0.12 * f32(limit().y + 1));
    var shut = 0.0;
    for (var i = 0; i < TAPS; i = i + 1) {
        let r = (f32(i) + 0.3 + 0.7 * fract(turn * 7.0)) / f32(TAPS);
        let angle = (r * 5.0 + turn) * 6.2832;
        let step = vec2<f32>(cos(angle), sin(angle)) * (r * reach + 1.5);
        let v = position(pixel + vec2<i32>(step)) - p;
        let vv = dot(v, v);
        let near = max(1.0 - vv / (RADIUS * RADIUS), 0.0);
        shut = shut + near * near * max(dot(v, n) - 0.004 * p.z - 0.01, 0.0) / (sqrt(vv) + 0.05);
    }
    let open = clamp(1.0 - shut * 2.6 / f32(TAPS), 0.0, 1.0);
    return vec4<f32>(open, p.z, 0.0, 1.0);
}
