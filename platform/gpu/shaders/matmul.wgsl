struct Params {
    dim: u32,
    _pad0: u32,
    _pad1: u32,
    _pad2: u32,
};

@group(0) @binding(0) var<uniform> params: Params;
@group(0) @binding(1) var<storage, read> mat_a: array<f32>;
@group(0) @binding(2) var<storage, read> mat_b: array<f32>;
@group(0) @binding(3) var<storage, read_write> mat_c: array<f32>;

@compute @workgroup_size(16, 16, 1)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let n = params.dim;
    let row = gid.y;
    let col = gid.x;
    if row >= n || col >= n {
        return;
    }
    var sum = 0.0;
    for (var k = 0u; k < n; k = k + 1u) {
        sum = sum + mat_a[row * n + k] * mat_b[k * n + col];
    }
    mat_c[row * n + col] = sum;
}
