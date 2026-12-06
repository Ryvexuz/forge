@group(0) @binding(0) var<storage, read> input_data: array<u32>;
@group(0) @binding(1) var<storage, read_write> output_data: array<u32>;
@group(0) @binding(2) var<storage, read_write> histogram: array<atomic<u32>, 16>;

// Workgroup size 256; each workgroup computes inclusive Blelloch-style local scan
// on 256 elements and accumulates 4-bit bucket histogram atomically.
var<workgroup> scratch: array<u32, 256>;

@compute @workgroup_size(256)
fn main(
    @builtin(global_invocation_id) gid: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let idx = gid.x;
    let l = lid.x;
    let val = input_data[idx];
    scratch[l] = val;
    workgroupBarrier();

    var offset = 1u;
    loop {
        if offset >= 256u {
            break;
        }
        var addend = 0u;
        if l >= offset {
            addend = scratch[l - offset];
        }
        workgroupBarrier();
        scratch[l] = scratch[l] + addend;
        workgroupBarrier();
        offset = offset * 2u;
    }

    output_data[idx] = scratch[l];
    let bucket = val & 15u;
    atomicAdd(&histogram[bucket], 1u);
}
