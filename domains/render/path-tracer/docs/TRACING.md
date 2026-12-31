# How rays find what they hit

Film pictures are traced with our own tree (`src/tree.rs`, made in `src/tree_build.rs`). Until December 2026
Intel's Embree 4.5.0 did this. The slow and simple `src/bvh.rs` stays as the judge of both:
`tests/tracing.rs`, `tests/tracing_input.rs` and `tests/mixed_geometry.rs` hold the tree to it.

## Two ways to make a tree

- **Quickly:** everything is sorted into small cells once and nothing is cut.
- **With care:** the best of all splits is looked for each time, and large triangles may be cut in pieces.

`Use::pays_care` chooses. A tree is made with care if at least four rays are expected for each triangle, hair
or copy in it: below that, the rays save less time than the care costs. What bends (`Use::Bends`) and hair are
always made quickly; what bends is then refitted for each frame.

## Where it is slower than Embree: making the tree with care

The aim was at most 1.2 times Embree's time for a quick tree and 2 times for one with care. The quick one
reaches that but in the hall on one thread (1.3 times). The one with care takes 1.5 to 3.1 times as long as
Embree's. It stays because nobody waits for a tree alone: the tree and the rays of a picture of 1920x1080
together take less time than with Embree in every scene, with 1, 4 and 64 samples, on one and on six threads.

Ryzen 7 7445HS, 31 December 2026, best of 3 to 9 rounds in turns, `examples/tracing.rs`. Trees in ms, pictures
in seconds: the tree, and the rays of a picture reckoned from how fast first, shadow and scattered rays were.
Embree is the library Forge shipped, which goes up to AVX2 as ours does.

| Scene | Threads | Tree: Embree | with care | quickly | 1 sample: Embree | ours | 4 samples: Embree | ours | 64 samples: Embree | ours |
|---|---|---|---|---|---|---|---|---|---|---|
| room | 6 | 12 | 22 | 13 | 0.48 | 0.35 | 1.89 | 1.34 | 30.08 | 21.17 |
| room | 1 | 42 | 61 | 36 | 2.23 | 1.61 | 8.78 | 6.25 | 140 | 99.02 |
| hall | 6 | 24 | 60 | 26 | 1.35 | 1.03 | 5.32 | 3.96 | 84.75 | 62.44 |
| hall | 1 | 71 | 221 | 92 | 6.26 | 4.85 | 24.83 | 18.74 | 396 | 297 |
| street | 6 | 543 | 1039 | 411 | 3.30 | 3.05 | 11.59 | 9.07 | 177 | 130 |
| street | 1 | 922 | 2360 | 1106 | 11.78 | 10.56 | 44.35 | 35.17 | 696 | 527 |
| copies | 6 | 15 | 33 | 17 | 0.80 | 0.72 | 3.14 | 2.79 | 49.99 | 44.12 |
| copies | 1 | 18 | 32 | 17 | 3.63 | 3.22 | 14.47 | 12.78 | 231 | 204 |
| slivers | 6 | 11 | 29 | 12 | 78.06 | 32.90 | 312 | 132 | 4995 | 2104 |
| slivers | 1 | 35 | 81 | 34 | 246 | 106 | 983 | 423 | 15732 | 6770 |
| hair | 6 | 32 | – | 28 | 1.36 | 0.78 | 5.34 | 3.05 | 84.94 | 48.31 |
| hair | 1 | 145 | – | 93 | 6.73 | 3.82 | 26.47 | 14.98 | 421 | 238 |

Intel's own build of Embree, which uses AVX-512 on this processor, changes little: in the same sums ours is
1.08 to 2.14 times as fast against it, and 1.08 to 2.37 times against the one above. In the scene of slivers
all rays are slow, since each meets thousands of long thin triangles.

To measure again: `FORGE_FILM_EMBREE=<folder with libembree4.so> tracing SCENE`. Embree is no part of Forge
any more, so the folder has to be named.
