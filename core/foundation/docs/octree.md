# Octree

3D AABB octree (`MAX_LEAF_ITEMS = 16`, `MAX_DEPTH = 10`) with overflow tracking for items outside world bounds. Verified against brute force in `tests/octree.rs`.

Release benchmark (`examples/bench_octree.rs`, 10,000 items, 500 queries):
- `naive=9.454ms`, `accel=0.356ms`, `speedup=26.59x`
