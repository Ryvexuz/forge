# Node 3.15 — Compositor & Color Grading Contract

1. Strict `std`-only crate under `projects/forge/groups/media/compositor` (ADR 0004 compliant).
2. Config validated fail-closed (`comp315_*` positive finite values and byte limits).
3. Chroma keyer computes soft foreground matte + spill-suppressed linear RGBA within `key_matte_tol`.
4. Color wheels (`lift`, `gamma`, `gain`, `saturation`, `exposure`) operate in linear space within `grade_tol` (`1e-5`) of scalar reference.
5. Sub-pixel NCC planar patch tracker recovers 2D translation trajectories across frames within `track_tol_px` (`<= 0.25 px`).
6. Compositor node DAG (`Source`, `ChromaKey`, `ColorGrade`, `TransformOver`, `Over`) detects cycles fail-closed, tracks dirty subgraphs, and produces stored-deflate PNGs passing independent CRC/Adler decode.
