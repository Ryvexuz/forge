# gpu

Node `1.2` GPU abstraction (`groups/shell/gpu`, `wgpu`):
- Multi-backend adapter selection (`vulkan`, `dx12`, `gl`)
- Buffer upload/readback, compute shader dispatch (`prefix_sum.wgsl`, `matmul.wgsl`), and render pipeline (`triangles.wgsl`)
- Pure std CPU references (`reference`) and dual-backend parity harness (`examples/parity.rs`)
