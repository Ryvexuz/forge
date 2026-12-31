# crash-sim

The crash sim and racing core for Broadsword: node-and-beam bodies, cars on
tracks, AI drivers, a game shell and two-player lockstep races. Headless, std
only, deterministic: the same flags give byte-identical output. With no mode
flag it runs the starter scene: a cube of 8 nodes (1 kg each) joined by 28
spring-damper beams (12 edges, 12 face diagonals, 4 body diagonals) that drops
under gravity onto a ground plane at y = 0, bounces and settles.

## Run

```
cargo run --offline                       # 5 s, prints CSV to stdout
cargo run --offline -- --duration 2 --drop-height 3 --no-tilt
cargo test --offline
```

## Agent

`crash-sim agent` is a JSON-RPC 2.0 session on stdin and stdout (one object per line).
`crash-sim agent --mcp` is the same session as an MCP server. An agent can describe a
scenario, run it headless, read a CSV back, and compare a pulse with reference data.
The methods, limits, and the checks this does not replace are in [docs/AGENT.md](docs/AGENT.md).

## Modes

`src/main.rs` picks the mode from the flags, in this order (the first match wins):

1. **Tune**: chosen by a leading `tune` command; usage `crash-sim tune --body <file.bsn> --out <dir> [--tune <file>]... [--set <keyword>.<name>.<field>=<value>]... [--jobs <1..=16>] [--show <prefix>]... -- <run flags...>`; doc [runtime tuning](docs/TUNING.md).
2. **glTF directory**: chosen by a leading `gltf` command; usage `crash-sim gltf --out <dir> (--duration <s> ... | --replay <file.rpl> --body <file.bsn>)`; doc [glTF frames](docs/GLTF.md). Broadsword's `play_gltf_directory` reads that directory.
3. **Game shell**: chosen by `--shell`; usage `crash-sim --shell`; doc [shell protocol](docs/SHELL.md), checks 3.1 to 3.3 of [Stage 7 milestone 3](docs/STAGE7.md).
4. **Network peer (one of two machines)**: chosen by `--host <addr:port>` or `--join <addr:port>`, without `--input2`; usage `usage: crash-sim --body <car.bsn> --track <file> --grid-gap <m> --duration <s> (--host <addr:port> | --join <addr:port>) --input <file> --net-delay <ticks> --net-hash-every <ticks> --net-timeout <s> --net-connect-timeout <s> --net-seed <u64>`; docs [net messages](docs/NET.md), [Stage 7 milestone 4](docs/STAGE7.md).
5. **Two-car reference run, no network**: chosen by any of `--input2`, `--net-delay`, `--net-hash-every`; usage `usage: crash-sim --body <car.bsn> --track <file> --grid-gap <m> --duration <s> --input <file> --input2 <file> --net-delay <ticks> --net-hash-every <ticks>`; doc [Stage 7 milestone 4](docs/STAGE7.md).
6. **AI race**: chosen by `--ai <n>`; usage `usage: crash-sim --body <car.bsn> --track <file> --ai <n> --laps <N> --time-limit <s> --grid-gap <m> --ai-params <file> [--save-inputs <prefix>] [--substeps <n>]`; doc [Stage 7 milestone 2](docs/STAGE7.md).
7. **Single run**: chosen by everything else; usage: the cube by default, `--body <file.bsn>` ([format](docs/FORMAT.md)), `--input <file>` (a driver script), `--live`, `--track <file>` (a timed lap, [Stage 7 milestone 1](docs/STAGE7.md)), and report flags `--summary`, `--events`, `--settle-report`, `--crumple-report`, `--slope-report`, `--drive-report`, `--pulse-report` ([Stage 6](docs/STAGE6.md), [Stage 6 milestones 4 and 5](docs/STAGE6-M4-M5.md)).

## Docs and examples

- [docs/BENCH.md](docs/BENCH.md): Timing harness (`examples/bench.rs`).
- [docs/STAGE12.md](docs/STAGE12.md): End-to-end pipeline and the measured performance pass.
- [IDEAS.md](IDEAS.md): Gaps found while running that pipeline.
- [docs/DRIVE_FEEL.md](docs/DRIVE_FEEL.md): Why the car drives "like ice" (measure only).
- [docs/CAD-FOLD.md](docs/CAD-FOLD.md): Sheet-metal fold of the Stage 8 rail, and its folding load.
- [docs/FORMAT.md](docs/FORMAT.md): The `.bsn` format, versions 1, 2, 3 and 4.
- [docs/GLTF.md](docs/GLTF.md): glTF 2.0 frames for Broadsword graphics v2.
- [docs/M5-SOLVER.md](docs/M5-SOLVER.md): m5 design note: which higher-fidelity crash-zone solver.
- [docs/NET.md](docs/NET.md): Lockstep net messages (n20-25a).
- [docs/PERF_HOTSPOTS.md](docs/PERF_HOTSPOTS.md): Performance hot spots: the 3.6 run.
- [docs/PHYSICS.md](docs/PHYSICS.md): Crash sim physics.
- [docs/SHELL.md](docs/SHELL.md): The shell protocol (n20-26a).
- [docs/STAGE5.md](docs/STAGE5.md): Stage 5 mesh: skin coupling, face paint, sculpt strokes, and a procedural track ribbon.
- [docs/STAGE6-M4-M5.md](docs/STAGE6-M4-M5.md): Stage 6 done checks: milestones 4 and 5.
- [docs/STAGE6.md](docs/STAGE6.md): Stage 6 done checks: milestones 1 to 3.
- [docs/STAGE7.md](docs/STAGE7.md): Stage 7 done checks: milestones 1 to 3; milestones 4 and 5 point to their own tasks.
- [docs/TUNING.md](docs/TUNING.md): Runtime tuning (no rebuild).
- [docs/deform-reference.md](docs/deform-reference.md): Node 3.2: original synthetic deform references (S3).
- [docs/stage7-maths-pin.txt](docs/stage7-maths-pin.txt): Source expression pins, beginning with the AI heading-angle calculation.
- [examples/bench.rs](examples/bench.rs): Timing harness for the sim's hot paths; std only.
- [examples/crash_energy_a.rs](examples/crash_energy_a.rs): Test A only; no reference trace, body override, or model edits.
- [examples/drive_feel.rs](examples/drive_feel.rs): Drive-feel diagnosis (measure only).
- [examples/energy.rs](examples/energy.rs): Default simulation energy CSV: kinetic, potential, elastic and total.
- [examples/profile_step.rs](examples/profile_step.rs): Per-phase timing of the 3.6 run.
- [examples/sweep.rs](examples/sweep.rs): Drop-height sweep with default Config; CSV table on stdout.
- [examples/trajectory.rs](examples/trajectory.rs): Writes a trajectory for the renderer to stdout.
- [examples/wall_force_a.rs](examples/wall_force_a.rs): Report-only normal barrier force for the fixed wall scenario.

Flags: `--duration <s>` (5), `--dt <s>` output step (0.01), `--substeps <n>`
physics substeps per output step (10), `--drop-height <m>` height of the lowest
corner (2), `--gravity <m/s^2>` gravitational acceleration, for example 1.62 for the Moon (9.81), `--no-tilt` (default start has a 5 degree tilt about x and z),
`--summary` print one line instead of the CSV:
`first_contact_s=<s>,peak_strain=<x>,final_center_y=<m>` (time of the
first physics substep at which any node is at or below the ground, 4 decimals,
or `none`; largest `max_beam_strain`; last `center_y`). It combines
with the other flags; errors still print nothing on stdout and exit non-zero.

## Output columns

`t,min_y,center_y,max_beam_strain`, one row per output step.

- `t`: time, seconds
- `min_y`: height of the lowest node, metres
- `center_y`: centre-of-mass height, metres
- `max_beam_strain`: largest |length - rest| / rest over all beams (unitless)

The physics constants (stiffness, damping, restitution, friction) are public items of the crate root, for example `crash_sim::BEAM_STIFFNESS`, with the reasoning in each doc comment.

## Behaviour notes

- The run aborts with a message on stderr and exit code 1 if a node goes
  non-finite or max strain passes 50%. Rows already computed are still printed.
- A physics step `h = dt / substeps` is refused up front in two cases: above the
  stiffness-only bound (about 3.8 ms, `max_stable_step()`; exactly equal is accepted,
  the test is `>`), or at or above the damped stability limit of the stiffest mode
  (`stable_step_limit()`, about 4.1 ms with the current constants; exactly equal is
  refused, the test is `>=`). With the current constants the first trips first. See
  `docs/PHYSICS.md`.
- The step count is `round(duration / dt)`, so with a `--dt` that does not divide
  the duration the last row can end up to dt/2 away from it (`--dt 0.006` ends at 4.998).
- Ground friction on the default solver is a linear drag on horizontal speed (starter
  simplification, not Coulomb friction). A barrier stops an approaching node instead of
  bouncing it; the drag along the barrier is the same linear drag.

## Plateau solver

`--solver plateau` steps the same nodes and beams with a compressed beam that keeps its force. Beam
forces are the same spring-damper as the symplectic Euler solver, applied per beam. Compression flows at a
constant force `k * yield * rest0` (`rest' = length + yield * rest0`), with each beam's own yield. A rest of
`length / (1 - yield)` would make the force fall as the beam shortens, and that spike grew when the step
was halved. Planes stop nodes with Coulomb friction, coefficient 0.5, and nothing bounces. The default
with no `--solver` flag is still symplectic Euler, and that CSV is unchanged.

Until December 2026 [Rapier](https://rapier.rs) stepped the nodes and stopped them, and the solver was called
`rapier`. The beam law is the same. Everything is `f64` now.

No coefficient was fitted to the crash pulses. The Rio file was not used to choose the
force law.

On the repo's NHTSA cars (Accent 7504 as test A, Rio 7751 as test B), release runs at
gravity 0 for 0.2 s:

| | step | delta-v | static crush | peak deceleration |
|---|---|---|---|---|
| A, 2012 Hyundai Accent | 0.1 ms | +6.0% (17.17 vs 16.20 m/s) | +12.6% (0.395 vs 0.351 m) | +7.9% (542 vs 503 m/s²) |
| A, same car | 0.05 ms | +6.1% | +12.7% | +7.4% (540 m/s²) |
| A with Rapier | 0.1 ms | +6.1% | +12.5% | +7.7% |
| B, 2012 Kia Rio | 0.1 ms | +6.6% (17.20 vs 16.15 m/s) | −10.3% (0.392 vs 0.437 m) | +17.9% (591 vs 501 m/s²) |
| B, same car | 0.05 ms | +6.6% | −10.3% | +17.8% (590 m/s²) |
| B with Rapier | 0.1 ms | +6.6% | −10.3% | +17.9% |

Delta-v and static crush are inside 20% on both cars, at both steps. Halving the step
changes those errors by about 0.1 percentage point, and the peak by 2 m/s² on A and 1 m/s² on B. The
frozen Stage 6 margins are tighter than 20% on delta-v (6%), peak (18%) and OLC (0.15), so the
report still prints `pulse: FAIL`: A on delta-v and OLC, B on delta-v. Duration is inside its frozen
margin on both cars. `tests/plateau.rs` remeasures
A and B at the 0.1 ms step and checks the compressive force on a single beam.

## Mesh editing

A car file's nodes are a rectangular lattice. `mesh::car_body` builds the outer skin of
that lattice as a closed quad mesh. `mesh::Editor` selects faces, moves them, extrudes
them along their outward normals and paints them. Each edit undoes and redoes.
`write_mesh` saves a plain skin as `bsm 1`. A painted face is `bsm 2` (`material` name
and RGB, then the material name on each `face` line). A `bsm 1` file still loads, and
every face becomes the plain grey `default` material. `tests/mesh.rs` extrudes the nose
of `car_basic.bsn` and of both NHTSA cars by 0.25 m, checks the skin stays closed, saves
it, and undoes back to the original bytes.

`skin::compile` is the other direction. Mesh edges become beams the body does not already
have, an edited vertex moves the chassis node it is, and a vertex the edit added is a new
node. Mass is either copied from that chassis node or lumped from face area times thickness
times density. The solver steps that body, so its plane contact acts on the skin's nodes.
`Coupled::pose` copies the solved positions back onto the skin. That is not the editor's
follow pose: an extruded nose is its own node, and the wall and the beam move it by a
different amount than the chassis node it was pulled from. Repainting a face does not
change the mass or the beams. A procedural track and sculpting are outlined in
[docs/STAGE5.md](docs/STAGE5.md) and are not in this change.

## CAD parts

`cad` builds solids with [truck](https://github.com/ricosjp/truck) 0.6 (Apache-2.0).
A plate is three sweeps of its thickness, height and length. A cylinder is a full
revolution and one sweep. Doubling the plate thickness doubles the tessellated volume.
The solid writes an ISO-10303-21 STEP file that `ruststep` parses, and a binary STL
that reads back to the same bounds. The same plate, with steel mass from its volume
(7850 kg/m³), is a node-beam box thrown at a wall: at 5 m/s the 4 mm plate (1.507 kg)
shortens by 3.3 mm and the 8 mm plate (3.014 kg) shortens by 4.6 mm. The beam stiffness
is `2.5e8 * thickness`, not a steel finite-element model. OpenCascade is LGPL, so it
is not linked.

A crash rail is a 2D sketch solved by [ezpz](https://docs.rs/ezpz) 0.2 (MIT): fix,
horizontal, vertical, distance, a wall offset, and an arc radius, then extruded. The
section is the 60 mm × 50 mm × 1.8 mm rectangle, 300 mm long, with 5 mm corner fillets,
used as a front-rail column in the IRJET front-load-beam studies (2018 and 2022). A zero
fillet is the sharp rectangle. The steel is ArcelorMittal DP590, galvanized, ASTM
longitudinal typical yield 365 MPa and tensile 620 MPa (datasheet, September 2016).
Young's modulus is 210 GPa. Four corner longerons split the filleted section:
stiffness `E A / (4 L)` = 64.815 MN/m each, yield strain `365 / 210000` = 0.001738,
so `crash_bsn` plateaus at the squash load `sigma A` = 135.185 kN. The folding load
is separate, in [docs/CAD-FOLD.md](docs/CAD-FOLD.md): the symmetric mode with κ, at
the 365 MPa yield, is 48.266 kN (about 48.3 kN). The 492.5 MPa average of yield and
tensile strength would be about 65.1 kN, and the 1983 formula without κ about 35.2 kN.
Those two are bounds. The crash plateau stays 48.3 kN. At 15 m/s into a wall the
longerons yield.

## Replay and video

A replay stores every node's position at each output step (`rpl 1` text, round-trips).
A camera is chosen when the replay is played, so two cameras of one recording do not
have to agree. A point at (1, 0, 0) seen from (0, 0, 5) lands right of centre; the
same point seen from (5, 0, 0) lands on the optical axis. The default cube, recorded
for 0.04 s, drops 8.044 mm and the `rpl` text loads back to the same bytes.
`encode_mp4` sends the RGB frames to FFmpeg's `libx264`. A 64×64 view of that point,
four frames at 10 fps, is an H.264 MP4 of 1710 bytes; decoding it still shows the
point. CI installs FFmpeg on the Windows runner. An image editor, a timeline and
generated sound are not in this change.

## glTF frames for graphics v2

`crash-sim gltf` writes one glTF 2.0 file per output step, plus `manifest.txt`
in the `gltf-replay 1` grammar. Broadsword's directory player reads that
directory and stops at the `frames` count. The command steps the same `Sim` as a
CSV run and only reads positions afterwards, so the solver output is unchanged.
Limits and the file layout are in [docs/GLTF.md](docs/GLTF.md).

```
cargo run --offline -- gltf --out out --duration 0.04
cargo run --offline -- gltf --body scenarios/box.bsn --out out --duration 0.02 --dt 0.01 --substeps 10 --gravity 0
cargo run --offline -- gltf --body scenarios/cube.bsn --replay crash.rpl --out out
```

## Tearing and cutting

A body can opt in to three failure rules, documented in
[docs/physics/fracture.md](docs/physics/fracture.md). A material `fail_force` severs a beam
when the elastic axial force passes it. A `weld` line is a spot weld that tears in
tension. A `cut` line is a blade capsule that severs a beam when the beam's kinetic
energy along the cut can pay the fracture energy. Files that set none of these,
including both NHTSA cars, run as before. No threshold was fitted to Accent or Rio.
The blade does not push, welds have no shear, and nothing here is a validated crash test.

A `voronoi` line, still opt-in and still version 4, waits for one of those failures inside a named group and then cuts the convex hull of that group's nodes into 3D Voronoi cells. The clip is in this crate. The chunks are rigid bodies in our own engine, `platform/bodies`, with the cell's volume, mass, and inertia. The write-up is [docs/physics/voronoi.md](docs/physics/voronoi.md). A file without the line does not enter that pass.

## Pulse comparison

`analysis` reads a published channel and applies the Stage 6 window: CFC 60 for the
shape, CFC 180 for the integral, from t = 0 for 0.15 s. On the files in `validation/`:

| | delta-v | peak | peak time | duration | OLC |
|---|---|---|---|---|---|
| A, Accent 7504 | 16.1958 m/s | 502.6 m/s² | 0.0314 s | 0.0748 s | 347.8 m/s² |
| B, Rio 7751 | 16.1451 m/s | 501.2 m/s² | 0.0311 s | 0.0795 s | 321.4 m/s² |

Accent minus Rio, relative to Rio: delta-v +0.31%, peak +0.28%, duration −5.9%, OLC +8.2%.
These are the reference numbers the pulse report already scores against.

## Studio

`studio` opens a `.bsn` project and runs it. The project panel is the path and the
node and beam counts. The log is one line per output step. The viewport is a camera
render of the current nodes. The command-line tools and the game shell still run
with no studio session. Opening `scenarios/cube.bsn` (8 nodes, 28 beams) and running 5 steps takes `min_y`
from 1.999460 m at 0.01 s to 1.987492 m at 0.05 s. A camera at (0, 2.5, 6) looking
at (0, 2.5, 0) draws the body into a 64×64 frame.
Agent status, a mesh panel and a phone view are not in this change.

## Full pipeline

`crash-sim pipeline` and `pipeline::run` extrude the nose and compile that skin with
`skin::compile`, then step that body in a studio session and film those nodes.
[docs/STAGE12.md](docs/STAGE12.md) has the command, the phase times, and what the
performance pass did and did not change. On
`scenarios/validation_wall.bsn`, gravity 0, 5 steps of 1 ms with 10 substeps,
extrude 0.05 m: the body grows from 48 nodes to 56. Nose node 48 starts at
2.153000 m, the edited length, and the step takes it to 2.118293 m. The first
frame is the render of those 56 nodes, and dropping the 8 nose nodes changes the
picture. The stage 4 rasterizer is not in this repo; the picture is the viewport.

## Derby

`derby` is a second game on the same car solver: four cars in a walled arena, no
track and no laps. The player follows an input script and three cars use the
pure-pursuit driver aimed at the nearest other car. A car's score is its
front-to-rear shortening plus 0.0001 per yielded beam. It is out at 0.5 m of
shortening, or after 5 s under 0.5 m/s once it has been in a contact. An out car
is no longer driven (throttle, brake and steer are zero; a full brake while the
cars are still in contact is a sweep the contact solver refuses). The winner is
the lowest score among the cars still in. A 3 s scripted round does not reach
either knockout, so nobody is out, and car 3 wins with score 0.009779, 9006
contacts and 11180.144 kg m/s of normal impulse. The same script to 15 s brakes
the player from 8 s. The player is out by the stop rule, crush stays near 0.20 m,
and car 3 still wins, with score 0.078992. That car's line records the time and
`rule=stop`. Windows and Linux disagree by one yielded beam and a few hundred
contacts after the first retried substep; the 15 s check is that outcome, not
one platform's text. `--live`
prints an `obs` line each step and reads `throttle brake steer`. Holding the
brake on that stream for the same 3 s makes car 0 the winner, with 0 contacts
and the player still at x = -10 m. `cargo run` still means `crash-sim`.

## Sprint

`sprint` is a race you drive against the AI on a track. You start on pole. Each
AI car is one grid gap further back and follows the centreline with the same
pure-pursuit driver as the AI race. Every 0.02 s you take a script line, or a
`--live` line of `throttle brake steer` after an `obs` line. At the flag the
winner is the car furthest past the start line. On the oval, full throttle for
8 s puts the player 87.682 m past the line and the first AI at 66.080 m, with no
car-to-car contact. Full lock the other way for 6 s leaves the player short of
the line and the first AI wins, 38.298 m past it.

## Heat

`heat` is that race run to a finish line. A lap counts when the car crosses the
start line forward after every checkpoint and stayed on the track. The first car
to complete the laps wins at that crossing. If the time limit arrives first, the
car furthest past the line wins, and the contact count is part of the result.
Driving straight off the oval for 40 s does not count a lap. The AI does, at
31.403 s, with no contact. Holding the brake for 6 s does not reach the line.
The AI run into the player: 36400 contacts on Linux and 37281 on Windows,
and the pole car is still ahead.

## Pass

`pass` starts you behind the AI. You win only by being strictly ahead on the
centreline and still on the track. An off-track shortcut does not count.
Full throttle straight into the car ahead does not pass. A small steer from 4 s
to 6.5 s does: at 10 s you are at 106.523 m and the AI at 105.344 m, both on
the track, after 54527 contacts. Holding the brake leaves you 28 m short of the
line and the AI 46 m past it, with no contact.
