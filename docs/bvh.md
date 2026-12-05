# BVH

Triangle Bounding Volume Hierarchy with `closest_hit` and `any_hit` ray traversal. Verified against brute force in `tests/bvh.rs`.

Release benchmark (`examples/bench_bvh.rs`, 10,000 triangles, 200 rays):
- `closest_hit`: `naive=14.772ms`, `accel=0.449ms`, `speedup=32.89x`
- `any_hit`: `naive=14.772ms`, `accel=0.207ms`, `speedup=71.19x`
