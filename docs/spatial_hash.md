# SpatialHash

3D uniform-grid spatial hash over `Aabb3`. Verified against brute force in `tests/spatial_hash.rs`.

Release benchmark (`examples/bench_spatial.rs`, 10,000 items, 500 queries):
- `naive=7.467ms`, `accel=0.103ms`, `speedup=72.22x`
