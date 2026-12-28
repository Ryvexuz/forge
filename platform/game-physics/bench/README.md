# Rapier and Jolt on the same scenes

`scene.rs` defines each scene once. The Rapier harness
(`../examples/parity_bench.rs`) builds it directly and writes it out as text for
the Jolt harness (`jolt_bench.cpp`). One Rust analyser judges both engines'
poses, so penetration, joint error and drift are measured the same way.

| Scene | Contents | Step | Simulated |
| --- | --- | --- | --- |
| column | 1,000 boxes in one column | 1/120 s | 60 s |
| pyramid | 1,015 boxes, one connected island | 1/60 s | 60 s |
| rain | 10,000 boxes into a walled yard | 1/60 s | 5 s |
| hulls | 1,000 mixed convex hulls on a bumpy triangle mesh | 1/60 s | 10 s |
| ragdolls | 100 ragdolls of 11 capsules and 10 limited joints | 1/60 s | 5 s |
| vehicle | one four-wheeled vehicle on a triangle mesh | 1/60 s | 10 s |

A run stops after 60 s of wall time and reports how many steps it reached.
Sleeping is off and damping is zero in both engines.

## The blown-wall pile

Ten walls of 1,000 pieces each, blown apart at once, as `destruction-kit` leaves
them. It is written to a file, which both harnesses read in place of a named
scene:

    cargo run --release -p destruction-kit --example pile_scene -- pile.scene
    parity_bench run pile.scene <threads> 0 <poses-file>
    jolt_bench pile.scene <threads> 10 2 0.02 <poses-file>
    parity_bench judge pile.scene <poses-file>

The file sets what the game sets: Rapier's length unit and when pieces fall
asleep (Jolt gets the same sleep speed and time). Six seconds in, a blow throws
what lies in the middle. A `phases` line gives mean, 99th-percentile and worst
step in ms while the walls settle, in the two seconds from the blow, and in the
last second at rest.

## Jolt

Not part of the repository or of any build of it. Version 5.7.0, MIT licence,
commit `cf16769bb0ede9c45d57d06068ff0689e9702f5c`, from
`https://github.com/jrouwe/JoltPhysics/archive/cf16769bb0ede9c45d57d06068ff0689e9702f5c.tar.gz`,
sha256 `4a6b3fed152fd0fa3d9a855f0e8ed06e74ecd5fa1021ae2e1fc3249c30d769bd`.
Leave out its `Assets` folder, which the benchmark does not use.

## Box3D

A third column, on the same scenes. Not part of the repository either. MIT, commit
`804557eb957ae77454c33f09b34a23bd4ffb0708` of `https://github.com/erincatto/box3d` (still alpha).
Configure with `-DBOX3D_DIR=<box3d>` and run it with 4 sub-steps, its default:

    box3d_bench <scenes>/<scene>.scene <threads> 4 <poses-file>

It has no ray-cast vehicle, so it leaves out that scene.

## The game's own scenes

`scene_bench <scene> <threads>` (`destruction-kit`) runs walls blown into piles, ragdolls, cars,
walkers and rolling balls through `game-physics`, and prints every step's time and a fingerprint
of where things ended up.

## Running

    cargo build --release -p game-physics --example parity_bench
    cmake -S platform/game-physics/bench -B <build> -DCMAKE_BUILD_TYPE=Release -DJOLT_DIR=<jolt>
    cmake --build <build> -j 6

    parity_bench dump <scenes>
    parity_bench run <scene> <threads> <solver-iterations> <poses-file>
    jolt_bench <scenes>/<scene>.scene <threads> 10 2 <slop> <poses-file>
    parity_bench judge <scene> <poses-file>

`<solver-iterations>` 0 keeps Rapier's defaults. Jolt's 10 velocity and 2
position iterations and 0.02 m penetration slop are its defaults.

The column falls over in both engines: a single stack 1 km tall does not stand
with these settings. Its penetration and drift show how it fell, not how well
either engine stacks; the pyramid is the stacking comparison.

Variants measured: `--features rapier3d/simd8` with
`RUSTFLAGS="-C target-feature=+avx2,+fma"` (needs AVX2, and cannot be combined
with cross-platform determinism),
`--features cross-platform-determinism`, and Jolt with
`-DCROSS_PLATFORM_DETERMINISTIC=ON`.
