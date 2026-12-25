// Bends the vertices of one part of a model: first its morph targets, then its skeleton.
struct Part {
    first: u32,         // vertex
    count: u32,
    targets: u32,
    deltas: u32,        // first number in `deltas`
    weights: u32,       // first weight of the targets, in fours after the bones
    skinned: u32,
};

@group(0) @binding(0) var<uniform> part: Part;
@group(0) @binding(1) var<storage, read> positions: array<f32>;
@group(0) @binding(2) var<storage, read> frames: array<vec2<u32>>;
@group(0) @binding(3) var<storage, read> skin: array<vec4<u32>>;    // two joints or weights each
@group(0) @binding(4) var<storage, read> deltas: array<f32>;
@group(0) @binding(5) var<storage, read> pose: array<vec4<f32>>;    // three rows per joint
@group(0) @binding(6) var<storage, read_write> out_positions: array<f32>;
@group(0) @binding(7) var<storage, read_write> out_frames: array<vec2<u32>>;

fn delta(at: u32) -> vec3<f32> {
    return vec3<f32>(deltas[at], deltas[at + 1u], deltas[at + 2u]);
}

@compute @workgroup_size(64)
fn cs_pose(@builtin(global_invocation_id) id: vec3<u32>) {
    if (id.x >= part.count) {
        return;
    }
    let v = part.first + id.x;
    var p = vec3<f32>(positions[v * 3u], positions[v * 3u + 1u], positions[v * 3u + 2u]);
    var n = unpack_direction(frames[v].x);
    var t = unpack_tangent(frames[v].y);
    for (var i = 0u; i < part.targets; i = i + 1u) {
        let weight = pose[part.weights + i / 4u][i % 4u];
        if (weight != 0.0) {
            let at = part.deltas + (i * part.count + id.x) * 9u;
            p = p + delta(at) * weight;
            n = n + delta(at + 3u) * weight;
            t = vec4<f32>(t.xyz + delta(at + 6u) * weight, t.w);
        }
    }
    if (part.skinned != 0u) {
        let bound = skin[v];
        let joints = vec4<u32>(bound.x & 0xffffu, bound.x >> 16u, bound.y & 0xffffu, bound.y >> 16u);
        let weights = vec4<f32>(unpack2x16unorm(bound.z), unpack2x16unorm(bound.w));
        var x = vec4<f32>(0.0);
        var y = vec4<f32>(0.0);
        var z = vec4<f32>(0.0);
        for (var i = 0; i < 4; i = i + 1) {
            let row = joints[i] * 3u;
            x = x + pose[row] * weights[i];
            y = y + pose[row + 1u] * weights[i];
            z = z + pose[row + 2u] * weights[i];
        }
        let whole = vec4<f32>(p, 1.0);
        p = vec3<f32>(dot(x, whole), dot(y, whole), dot(z, whole));
        let turn = sign(dot(x.xyz, cross(y.xyz, z.xyz)));
        n = turn * vec3<f32>(dot(cross(y.xyz, z.xyz), n), dot(cross(z.xyz, x.xyz), n),
            dot(cross(x.xyz, y.xyz), n));
        t = vec4<f32>(dot(x.xyz, t.xyz), dot(y.xyz, t.xyz), dot(z.xyz, t.xyz), t.w * turn);
    }
    out_positions[v * 3u] = p.x;
    out_positions[v * 3u + 1u] = p.y;
    out_positions[v * 3u + 2u] = p.z;
    out_frames[v] = vec2<u32>(pack_direction(n), pack_tangent(t));
}
