# Our engine, Jolt, Box3D and Rapier on the same scenes

`scene.rs` defines each scene once. The harness of our engine
(`../../bodies/examples/parity_bodies.rs`) builds it directly, and
`../examples/parity_bench.rs` writes it out as text for the others. One
analyser there judges the poses of all engines, so penetration, joint error and
drift are measured the same way.

| Scene | Contents | Step | Simulated |
| --- | --- | --- | --- |
| column | 1,000 boxes in one column | 1/120 s | 60 s |
| pyramid | 1,015 boxes, one connected island | 1/60 s | 60 s |
| rain | 10,000 boxes into a walled yard | 1/60 s | 5 s |
| hulls | 1,000 mixed convex hulls on a bumpy triangle mesh | 1/60 s | 10 s |
| ragdolls | 100 ragdolls of 11 capsules and 10 limited joints | 1/60 s | 5 s |
| vehicle | one four-wheeled vehicle on a triangle mesh | 1/60 s | 10 s |

A run stops after 60 s of wall time and reports how many steps it reached.
Sleeping is off and damping is zero in all engines.

## The blown-wall pile

Ten walls of 1,000 pieces each, blown apart at once, as `destruction-kit` leaves
them. It is written to a file, which every harness reads in place of a named
scene:

    cargo run --release -p destruction-kit --example pile_scene -- pile.scene
    parity_bodies pile.scene <threads> 4 <poses-file>
    jolt_bench pile.scene <threads> 10 2 0.02 <poses-file>
    parity_bench judge pile.scene <poses-file>

The file sets when pieces fall asleep, as the game does. Six seconds in, a blow throws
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

## Rapier

`game-physics` ran on Rapier 0.36.1 until our own engine took its place. The
harness for it is `parity_bench` of the last version before that, which is
branch `linux/w36/start-2`; `compare.py` calls it `parity_rapier`.
Its `run <scene> <threads> 0 <poses-file>` keeps Rapier's own settings.

## Running

    cargo build --release -p game-physics --example parity_bench
    cargo build --release -p bodies --example parity_bodies
    cmake -S platform/game-physics/bench -B <build> -DCMAKE_BUILD_TYPE=Release -DJOLT_DIR=<jolt>
    cmake --build <build> -j 6

    parity_bench dump <scenes>
    parity_bodies <scene> <threads> 4 <poses-file>
    jolt_bench <scenes>/<scene>.scene <threads> 10 2 <slop> <poses-file>
    parity_bench judge <scene> <poses-file>

Ours and Box3D take 4 sub-steps. Jolt's 10 velocity and 2
position iterations and 0.02 m penetration slop are its defaults.

The column falls over in Rapier and Jolt: a single stack 1 km tall does not stand
with these settings. Its penetration and drift show how it fell, not how well
either engine stacks; the pyramid is the stacking comparison.

Ours gives the same bits on every processor and with any number of threads. Jolt
does only with `-DCROSS_PLATFORM_DETERMINISTIC=ON`, which was measured as well.
