# The rigid-body engine

Forge's own. It replaces Rapier behind `game-physics` once it does everything Rapier does there, at
least as well, by the same tests. The aim: 10,000 loose pieces in real time on a six-core laptop,
stacks that stand, nothing that falls through, the same bits on every processor and for any number
of threads.

## The best of each

| Part | Taken from | Why |
|---|---|---|
| Soft-step solver, substeps, push and relax, constraint graph with colours, contacts solved eight at a time | Box3D | three times as fast as the others on piles, and the calmest stacks |
| Contacts that are kept while things barely move | Box3D | most of a pile needs no collision detection, and only this makes stacks stand: with points and normals made anew in each step a column of twenty cubes buckles in ten seconds, in Box3D too |
| Hull against hull with one point set per pair, axis remembered from the last step | Box3D | |
| Edges inside surfaces known when a mesh is built, things rest a hair above them | Box3D, Jolt | no kicks when sliding over ground |
| Quick rejection of far pairs, compact bodies and contacts | Jolt | a third of Rapier's memory |
| Swing and twist limits, motors that go to a pose | Jolt | ragdolls that hold a pose |
| Same bits everywhere, always on instead of an option | Rapier's idea | replays and network play between different computers; costs nothing without fused multiply-add |
| One body asleep by itself in a heap that moves | ours | a heap that something stirs costs what is stirred, see below |
| Load on each contact, seams between tiles of ground, water, tyres, characters | ours, in `game-physics` | they stay and get this underneath |

Code follows Box3D (MIT, © Erin Catto) in many places, and Jolt (MIT, © Jorrit Rouwe) and Parry
(Apache-2.0, © Dimforge) in some. A file that follows one says so in its first lines, and the notices
are in `THIRD_PARTY_NOTICES.md`.

## A step

One team of threads (`team.rs`) goes through the whole step together. They are started once, wait for
each stage without going to sleep, and take blocks of it with one counter. So a stage of a few
microseconds is still worth sharing, and nothing in a step may use the `Pool` itself.

1. **Pairs**: colliders whose fat boxes left their place in the tree look for new neighbours. New
   pairs become contacts, with room made once for as many as were found.
2. **Collide**: each awake contact is kept if its bodies barely moved against each other, and worked
   out anew otherwise: after five centimetres, or after one if both are slow and have sides, as they may
   soon lie down with what they know then. Pairs whose boxes parted go. The next trees are built
   beside this by whoever comes first. Contacts that begin or end to touch enter or leave the constraint graph and
   join islands, in the order of their index.
3. **Solve**: awake bodies' velocities go into dense `State`s. For each substep: gravity and damping,
   warm start, push (corrects overlap), move, relax (takes the correction's speed away again).
   Then bounces, and impulses go back to the contacts.
4. **Finish**: new poses. Whatever moved far for its size is swept against what stands, and stopped
   where it would have passed through; bullets come last and are swept against everything. Boxes in
   the tree are made anew only for bodies that moved further than their `roam`, the room that was
   left, and only contacts of such bodies (`NEW_BOX`) compare boxes in the next step. What stayed
   still long enough sleeps.
5. **Events**: began, ended, sensors, broken joints.

## Pairs that pass, shapes that change

`World::set_passing(a, b, true)` lets two bodies through each other without a joint between them, and
wakes both. `World::set_shape(collider, shape, weight)` changes a collider where it is. If the new shape
is of the same kind its contacts stay and are only worked out anew, so whoever stands on it notices
nothing but the new size; otherwise they end and begin again.

## Sleep

Bodies that touch or are joined are an island, and an island in which all are still sleeps: it costs
nothing until something wakes it. In a big heap that something stirs, that never happens. So with
`Config::rest_alone`, which is on, a body that is still for `sleep_after` rests by itself:

- The solver counts it with its own mass but does not move it (`Solving::resting`). Were it as heavy
  as the ground, its neighbours would press on it twice as hard and nothing would come to rest.
- Each of its contacts remembers the load it carried then (`RESTED`). Once a load differs by more
  than `REST_LOAD` allows, or a contact begins or ends, the body wakes.
- A blow has to go through a row of resting bodies as through moving ones, so a big change of load
  wakes all within `REST_REACH` contacts at once.
- Bodies on joints rest only with their whole island: a ragdoll with one arm asleep looks broken.

An island is split only when a part of it could sleep, those that waited longest first and at most
`SPLIT` bodies in a step. With `rest_alone` only islands with joints need it.

## How fast and how good it is

30 December 2026, engine of commit `55bbae7d`, on the six-core laptop with four sub-steps like Box3D.
Milliseconds for a step: the best run, with the middle one in brackets. Ours and Box3D ran nine or ten
times in turns, Jolt and Rapier two or three times and partly some hours earlier. The computer was busy
with other work all the time (load 6 to 23), so all of these are higher than on an idle one, and
differences below a tenth say nothing. "Worst" is the slowest step, in the run where that was fastest. The scenes and the judge are in
`../game-physics/bench`; `compare.py` there makes such a table.

| Scene | Engine | 6 threads: median | p99 | worst | 1 thread: median | p99 | worst | MB |
|---|---|---|---|---|---|---|---|---|
| column | ours | 0.29 (0.32) | 0.44 (1.23) | 2.1 | 0.45 (0.58) | 1.03 (1.44) | 2.8 | 6 |
| column | Box3D | 0.27 (0.30) | 0.45 (0.71) | 2.4 | 0.45 (0.54) | 0.82 (1.64) | 2.9 | 4 |
| column | Jolt | 0.85 (0.85) | 1.11 (1.94) | 4.0 | 2.04 (2.60) | 3.65 (5.10) | 4.6 | 4 |
| column | Rapier | 0.65 (1.15) | 1.82 (3.60) | 5.4 | 0.87 (1.70) | 1.33 (3.72) | 4.6 | 10 |
| pyramid | ours | 0.49 (0.65) | 1.10 (2.47) | 5.2 | 1.16 (1.42) | 2.39 (3.48) | 5.8 | 10 |
| pyramid | Box3D | 0.65 (0.76) | 1.16 (2.00) | 5.6 | 1.49 (2.24) | 3.55 (5.42) | 8.2 | 8 |
| pyramid | Jolt | 2.07 (2.92) | 2.66 (5.73) | 4.7 | 5.04 (7.72) | 6.44 (16.33) | 10.3 | 7 |
| pyramid | Rapier | 1.50 (2.10) | 2.35 (5.49) | 14.1 | 4.52 (7.73) | 6.41 (19.58) | 27.5 | 22 |
| rain | ours | 2.72 (3.07) | 4.66 (6.03) | 7.7 | 7.11 (8.11) | 11.68 (15.41) | 13.7 | 40 |
| rain | Box3D | 2.81 (3.30) | 5.50 (6.18) | 7.3 | 7.71 (9.48) | 14.46 (17.29) | 15.4 | 37 |
| rain | Jolt | 21.36 (30.32) | 36.22 (69.77) | 40.3 | 84.69 (99.29) | 186.23 (206.12) | 194.2 | 34 |
| rain | Rapier | 8.14 (11.16) | 11.65 (21.40) | 20.5 | 17.55 (33.18) | 33.96 (58.19) | 42.2 | 65 |
| hulls | ours | 0.47 (0.55) | 1.58 (2.07) | 2.9 | 1.07 (1.34) | 4.53 (5.47) | 6.4 | 12 |
| hulls | Box3D | 0.60 (0.70) | 2.07 (2.54) | 2.8 | 1.30 (1.80) | 4.90 (6.05) | 5.2 | 9 |
| hulls | Jolt | 1.65 (6.14) | 2.86 (18.41) | 4.2 | 3.91 (4.32) | 10.78 (11.37) | 11.2 | 6 |
| hulls | Rapier | 1.76 (4.21) | 3.93 (12.25) | 4.2 | 4.67 (5.50) | 11.66 (14.78) | 14.3 | 28 |
| ragdolls | ours | 0.72 (0.82) | 1.59 (2.53) | 2.3 | 1.58 (2.01) | 3.79 (4.48) | 4.4 | 6 |
| ragdolls | Box3D | 0.58 (0.62) | 1.29 (1.97) | 1.7 | 1.47 (2.02) | 3.39 (4.32) | 3.6 | 4 |
| ragdolls | Jolt | 0.56 (0.57) | 0.91 (1.01) | 0.9 | 1.81 (1.95) | 3.29 (3.66) | 3.4 | 4 |
| ragdolls | Rapier | 1.18 (1.21) | 2.71 (2.88) | 4.1 | 2.43 (2.52) | 4.40 (4.88) | 5.8 | 11 |
| pile | ours | mean 0.19 (0.23) | 1.27 (1.59) | 6.9 | mean 0.41 (0.51) | 3.75 (4.57) | 10.4 | 13 |
| pile | Box3D | mean 0.30 (0.33) | 1.42 (1.61) | 7.9 | mean 0.78 (0.93) | 3.90 (5.31) | 9.4 | 9 |
| pile | Jolt | mean 0.47 (0.48) | 2.07 (2.16) | 3.8 | mean 1.29 (1.56) | 7.18 (8.04) | 9.7 | 5 |
| pile | Rapier | mean 0.62 (0.84) | 3.23 (4.64) | 14.2 | mean 1.53 (2.13) | 7.74 (11.21) | 26.4 | 20 |

The pile is asleep for most of its time, so its mean says more than its median. Its worst step, and that of
the pyramid, is the first one, in which all contacts are new and most memory is touched for the first
time. Since 31 December only
the figures that are hit have their joints gone through more often, not all: `ragdolls` takes 1.00 ms in the mean and
1.45 at the 99th percentile with one thread, Box3D 1.30 and 1.65, and before it was 1.44 and 2.29. With six
threads it is 0.56 and 0.91, Box3D 0.54 and 0.67, before 0.67 and 1.01: there our slowest steps are still slower.
Nothing leaves the world in other
scenes than the column, a stack of 1 km that falls over in every engine.

| Scene | Measured | ours | Box3D | Jolt | Rapier |
|---|---|---|---|---|---|
| column | overlap, most / at the end, mm | 708 / 1 | 829 / 21 | 841 / 20 | 564 / 1 |
| column | bodies that left the world | 47 | 87 | 9 | 78 |
| pyramid | overlap | 0.9 / 0.9 | 0.8 / 0.8 | 2.6 / 2.6 | 0.8 / 0.8 |
| pyramid | drift in 10 s, mm | 6.4 | 5.8 | 9.0 | 6.8 |
| rain | overlap | 220 / 27 | 212 / 20 | 210 / 67 | 273 / 21 |
| hulls | overlap | 270 / 8 | 192 / 95 | 267 / 70 | 230 / 44 |
| pile | overlap | 124 / 65 | 124 / 87 | 124 / 84 | 124 / 61 |
| ragdolls | overlap | 71 / 7 | 61 / 7 | 86 / 22 | 70 / 11 |
| ragdolls | widest joint gap, mm | 19.6 | 55.6 | 55.0 | 79.9 |

The widest overlap and the widest gap of one run are luck. So here is the mean of 48 copies of a scene in
which everything starts up to a centimetre elsewhere, looked at after every step, ours and Box3D's: hulls
306 ± 4 and 318 ± 7 mm at most, for a moment while they fall. All overlaps together are 526 and 570 m then.
In 16 copies, looked at every tenth step: hulls 9 and 110 mm at the end; the pile 125 and 123 at most, 89
and 80 at the end; the widest joint gap of ragdolls 26 and 62. That no hulls stay deep in each other is
because what is slow is looked at again after a centimetre (`RECYCLE_SLOW`).

**Many threads.** Where a mean step of the 10,000 boxes of `rain` goes, in ms, both engines in the same two
minutes (load 23). In Box3D `solve` has the new poses and boxes in it, which are `finish` in ours.

| Threads | Engine | all | pairs | collide | settle | solve | finish | boxes | sweep |
|---|---|---|---|---|---|---|---|---|---|
| 1 | ours | 7.11 | 0.67 | 2.41 | 0.03 | 3.43 | 0.35 | 0.12 | 0.06 |
| 1 | Box3D | 7.19 | 0.44 | 1.70 | | 5.02 | | 0.04 | |
| 2 | ours | 4.07 | 0.40 | 1.34 | 0.03 | 1.88 | 0.20 | 0.11 | 0.05 |
| 2 | Box3D | 4.48 | 0.32 | 1.01 | | 3.11 | | 0.04 | |
| 4 | ours | 2.82 | 0.26 | 0.97 | 0.03 | 1.26 | 0.11 | 0.10 | 0.03 |
| 4 | Box3D | 2.76 | 0.21 | 0.61 | | 1.93 | | 0.04 | |
| 6 | ours | 2.68 | 0.24 | 0.93 | 0.04 | 1.17 | 0.10 | 0.11 | 0.03 |
| 6 | Box3D | 2.56 | 0.20 | 0.57 | | 1.78 | | 0.04 | |

That was before kept contacts were left to the solver. Such a contact only gets new gaps, and those were
written by one thread and fetched by the next. With several threads the solver now finds them where it needs
them (`solver_follows` in `world/step.rs`). On 31 December, six threads, for each step the least of 43 runs in
turns, a mean step in ms:

| | all | collide | prepare |
|---|---|---|---|
| gaps found with the points | 1.98 | 0.69 | 0.17 |
| gaps found by the solver | 1.86 | 0.51 | 0.25 |
| Box3D | 1.78 | 0.38 | |

One thread alone would only read every contact twice (5.75 instead of 5.55 ms), so it does as before: 5.49, Box3D
5.66. Finding eight gaps at once in `prepare` was no quicker with one thread and rounds otherwise, so it would
have to be done so with any number of threads. Going through the contacts in the order of their colours or of
their bodies, asking for memory earlier or later, for bodies in `prepare` and for colliders in `collide`, and
smaller blocks gained nothing either.

**Single bodies that rest.** 10,000 boxes in a yard, ten of which are shaken all the time
(`examples/stirred.rs`, six threads): 0.30 ms for a step and 272 bodies awake, instead of 4.13 ms and
9,724. The untouched heap is asleep after 571 steps; without `rest_alone` it was not after 900.

## Under the games

`game-physics` runs on this engine since 30 December 2026. The same scenes of its interface (`scene_bench`
of `destruction-kit`) on Rapier before and on engine `829ec7b3`, in turns, at least 5 runs each, on
the same laptop with other work going on. Milliseconds for a mean step: the best run, with the middle one in brackets,
and ours as a part of Rapier's.

| Scene | 6 threads: Rapier | ours | | 1 thread: Rapier | ours | | MB, 6 threads: Rapier | ours |
|---|---|---|---|---|---|---|---|---|
| Balls that roll | 0.26 (0.29) | 0.11 (0.12) | ×0.45 | 0.33 (0.33) | 0.11 (0.12) | ×0.35 | 9 | 6 |
| Cars that drive | 0.32 (0.38) | 0.22 (0.23) | ×0.71 | 0.30 (0.32) | 0.22 (0.23) | ×0.75 | 34 | 20 |
| Characters that walk | 0.66 (0.74) | 0.32 (0.38) | ×0.49 | 1.92 (1.98) | 0.60 (0.61) | ×0.31 | 5 | 4 |
| 64 ragdolls fall on a heap | 0.96 (1.11) | 0.55 (0.64) | ×0.57 | 1.48 (1.54) | 1.00 (1.02) | ×0.67 | 12 | 8 |
| and lie there | 0.87 (1.00) | 0.001 (0.001) | ×0.001 | 1.40 (1.44) | 0.001 (0.001) | ×0.001 |  |  |
| One wall falls | 0.68 (0.86) | 0.34 (0.42) | ×0.50 | 1.38 (1.45) | 0.83 (0.85) | ×0.60 | 19 | 13 |
| Five walls fall | 6.13 (6.30) | 2.37 (2.54) | ×0.39 | 18.3 (19.1) | 7.84 (8.28) | ×0.43 | 82 | 71 |
| after another blow | 5.58 (5.78) | 0.76 (0.83) | ×0.14 | 18.8 (19.8) | 2.28 (2.35) | ×0.12 |  |  |
| at rest | 0.066 (0.078) | 0.009 (0.009) | ×0.14 | 0.068 (0.077) | 0.009 (0.010) | ×0.14 |  |  |
| Ten walls fall | 18.4 (18.8) | 5.69 (5.97) | ×0.31 | 52.7 (56.0) | 16.8 (18.5) | ×0.32 | 158 | 134 |
| after another blow | 17.4 (17.8) | 1.87 (1.95) | ×0.11 | 55.2 (61.1) | 5.13 (5.76) | ×0.09 |  |  |
| at rest | 0.17 (0.20) | 0.019 (0.019) | ×0.11 | 0.16 (0.18) | 0.018 (0.019) | ×0.11 |  |  |

A heap of ragdolls comes to rest: after five seconds all 704 limbs sleep, on Rapier none does after fifteen. All
is faster, most of all what has come to rest and heaps of shards that are hit again.

**What players feel.** The same on both engines, to the third digit: slopes, platforms, a turntable, jumps,
bounces, sliding, how fast a car gets to 20 m/s (5.28 s), how it jumps. The rest, with the truth where there is one:

| Measured | Rapier | ours | Nearer to the truth |
|---|---|---|---|
| Walks up stairs at 3 m/s for 4.5 m | stuck after 0.56 m | 4.5 m | ours |
| Pressed by others, of 112: sink into the floor | 44 | 0 | ours |
| A figure falls down stairs, 24 times: joints open by | 51 mm | 11 mm | ours |
| where it ends (3.0 to 3.6 m in steps of 1/960 s) | 4.35 m | 3.67 m | ours |
| asleep after | 8.7 s | 3.8 s | |
| Limbs as thin as a finger strike the ground: energy won | up to 960 J | up to 26 J | ours |
| A car brakes from 30 m/s (41.7 m at best) | 53.3 m | 53.3 m | |
| Bend at 18 m/s: radius, drift | 30.1 m, 7.0° | 30.7 m, 7.6° | not known |
| Bend at 25 m/s: radius, drift | 65.0 m, 5.2° | 66.0 m, 5.8° | not known |
| Pushes a crate of 200 kg, of 1,000 kg for 2 s | 2.63, 2.40 m | 2.59, 2.13 m | not known |
| Throws a crate: ends at (11.1 in steps of 1/960 s) | 10.76 ± 0.13 m | 10.98 ± 0.15 m | both |

**Shards that fit exactly.** A blast in a wall, eight times, engine `49773c6e`: how much of it still lies in the way. Finer steps
leave more in ours and in Box3D, so shards that jam by friction are right. Rapier lets go of
them. A player gets through after one blast in 12 of 12 cases with ours, in 11 of 12 with Rapier.

| | Rapier | ours | Box3D |
|---|---|---|---|
| Shards by the wall, mean | 2.1 | 4.8 | 5.8 |
| their mass in kg | 148 | 399 | 429 |
| Shards in steps 4 times, 16 times as fine | 4.6, 6.5 | 9.5, 13.5 | 13, 16 |
| Speed out of the wall that a step leaves | 0.83 | 0.62 | 0.60 |

## Rules of the whole crate

- The same bits for any number of threads and on any processor. Nothing depends on which thread was
  first: results go to the place of their index, or are sorted. No fused multiply-add, no estimated
  roots, no `sin`, `cos`, `atan2` or `powf` of the standard library in a step (they differ between
  systems): `math.rs` gets our own. No hash map is iterated.
- No allocation in a step that is like the one before: buffers are kept.
- `unsafe` only in `simd.rs`, `shared.rs` and the solver, each with its reason.
- Normals point from the first body or shape to the second. Impulses push the second along the
  normal and the first against it.
- Inertia is scaled to numbers near one before it is inverted (`math::near_one`): a turn weighs with the
  fifth power of the size, 1e-11 for a grain and 1e13 for a ship, and a determinant of three of them
  leaves what `f32` can hold.
- A joint whose ends somebody put apart closes at 15 m/s at most, and more slowly if that turns one of the two
  by more than a tenth of a radian in a substep: what it pushes over a long way is not all taken back, and what is
  left is energy from nowhere. So what hangs on something that is put elsewhere is put there with it
  (`world/jumps.rs`). A joint that comes open under a load is not slowed down (`Joint::torn`): it was, and chains
  of light and heavy links came apart by up to 97 m for it.
- Two that were put into each other are not driven apart like what sinks in: at first touch a contact that is deeper
  than both can have come in the last step remembers by how much (`Contact::placed`, set in `refresh.rs`), and
  that much counts as no overlap. It fades by 0.2 m/s or by twice itself in a second, whichever is more, so they do
  leave each other. Pushed apart at 3 m/s, a course of bricks in a gap 20 cm too narrow for it is jammed, one pass
  cannot take the speed away again, and a wall got a seventh more energy than the blast that threw it had given.
  Doing so for all that is deep, or pushing slower, was tried: what carries a load then sinks in.
  What has joints is driven out as ever: a cape in which limbs appear as its owner falls stayed caught in them.
- With axes locked, there are directions in which nobody can move an end, or nearly nobody. Those are left out and
  the others solved (`math::solve_what_moves`), in the plain and in the wide code by the same function. Left in,
  they were divided by rounding errors, and things flew off at 390 m/s. An end of something locked also gives way a
  little (`Common::gives`), so that no short lever has to be infinitely strong.
- A slider and a rigid joint stop at once what their pull turns (the reaction of the twist is part of the matrix).
  One after the other, they threw a light body between heavy ones about: 399 m/s for sliders.
- Limits win over motors, for every kind of joint: a motor wants no more speed towards a limit than the room up to it
  allows (`Common::wanted`), and what a motor and a limit push against each other is taken from both. Before, a
  slider with an endless motor stood at 119 m instead of 2 m.
- An angle is pushed along what changes it, and measured where that is. The free joint measured one way and pushed
  another, which is the same only as long as nothing else is turned; a rope was weighed where it was when the step
  began, and a rack measured its way along an axis that had turned meanwhile. Each of them made energy.
- A joint that would make one of its two faster than 100,000 m/s (`tuning::MOST_CARRIED`) forgets what it carries:
  that is no load but two joints that want opposite things. No body leaves a step faster than `Config::most_speed`
  or `tuning::MOST_SPIN`, and what is not a number by then stands still.
- Every number from outside is checked where it comes in, against bounds within which the engine can reckon
  (`tuning::{MOST_GIVEN, MOST_FORCE, MASSES, STEPS}`), and refused by name. Questions have no errors: one with a
  number that is none is answered with nothing.
- `examples/fuzz.rs` plays with worlds at random for as long as one likes, with sensible things, far away, in any
  size and with absurd numbers (`fuzz all 1000`); a short run is in the tests. A new kind of joint, shape or change
  belongs in `tests/common/fuzz.rs` as well.
- What sleeps keeps what `World::press` gave it last (`pressed`), and has it if something wakes it within a
  step. Else a parked car that is hit fell for a step without its springs, sank by a centimetre and came
  down hard on its tyres, and a crate that floats dropped.
- Whatever cannot be used (a hull of points in one plane, a mass of zero) is an error when it is made,
  never a panic in a step.

## Where the solver does more than one pass

- **Flat landings.** One after the other, the points of a contact would give a box that lands flat a spin.
  So they first share what all want (`common_step` in `solver/wide.rs`). Between loose bodies only those do
  that met faster than `HARD_LANDING`; asking all would cost a calm pyramid a sixth of its time. Contacts
  with fixed things always do.
- **Crashes.** After one pass the first points have pushed too much. Two cars that met a little askew then spun
  by 0.52 or 0.88 radians per second, by which corner was listed first. So the points of loose bodies that
  met faster than `HARD_LANDING` are gone through `PASSES` times more, to and fro, after which both orders
  give the same within a tenth. Against fixed things it changes nothing for the better: as many things
  sink into the ground, and one that tumbles against a sheet gets deeper into it.
- **Blows on what has joints.** Where contacts push a body with joints hard in a substep, its joints and
  those at most three joints away are gone through three times more (`solver/struck.rs`). That is also so for a
  limb at rest that carries more than eight times its weight. Without it a thin arm under a heavy trunk
  creeps away. A joint that begins the step with more than that counts as well (`Joint::strains`): a light
  link between heavy ones hears of both too late otherwise. These joints are copied into eights of their own, colour by colour, so that nobody else
  pays: all joints that share an eight or a colour with one that was hit once went along, which was a
  third of the time of a heap of ragdolls.

Four bodies in a chain, masses from 1/31 to 31 kg at random, 1000 starts, three seconds (Box3D | ours): faster than
falling allows, balls 36 | 28, hinges 27 | 7, rigid 20 | 0, sliders 45 | 1; more energy than at first 20 | 12, 37 | 23,
17 | 2, 6 | 0; widest gap 10.2 | 2.4 m, 14.1 | 5.7 m, 12.6 | 1.7 m, 33.5 | 18.2 m. Twice as many bodies with loops, and
100 to 1 instead of 31, look alike. Such a light link whirls like a skipping rope. Box3D holds every spin to 47 rad/s,
which hides that; here only such links are held to it (`LINK_TURN`), and wheels and tops spin as they like.

## Small things

A contact is a spring whose stiffness goes with the lighter mass, so gravity presses it in by the same length
whatever its size: 0.3 mm with something light on top, 2.8 mm below ten boxes. For boxes of 30 cm that is nothing. A
tower of ten dice of 2 cm bends under itself like a column that is too thin, and falls, in Box3D and in
Rapier as well. So what reaches no farther than `SMALL` (5 cm) from its centre is held as firmly as the
substeps can follow (`Step::small`): at a quarter of their rate. Half as much again shakes every tower down.
From starts that are up to 3 % of a width off, ten of them stand from 16 mm on with four substeps and from
5 mm on with eight, on a box, a mesh and heights. In Box3D none up to 20 mm do with either; in Rapier some
of 20 mm with eight.

The fixed lengths (`SLOP`, `SPECULATIVE`, `RECYCLE_DISTANCE`) are large for a die, but do no harm: at rest two of
5 mm know how deep they are in each other to 0.8 mm at worst, larger ones much better. Letting how
far a contact may be kept follow the size made nothing better, and making it a tenth made towers fall again.

**What a blow drives together.** Foundry's wall of 3.4 m, all its bricks loose between two pillars, right after the blast
(42.5 kJ, mean of eight). Both engines have the same law of friction: one for each face, with a twist, bounded by what
pushes, and only in the pass that corrects no overlap. A brick that slides, spins or is squeezed between two that run
past loses the same in both. In ever shorter steps both come to the same: the wall jams, 126 bricks stay up and
nothing moves any more. Moving after 7 steps of a sixtieth, in joules, and in brackets after 17:

| Substeps × steps in a sixtieth | Rapier | ours before | ours |
|---|---|---|---|
| 4 × 1, as games step | 4,911 (4,112) | 12,221 (12,463) | 5,812 (4,982) |
| 8 × 1 | 1,914 (864) | 7,177 (6,822) | 2,686 (1,499) |
| 16 × 1 | 1,184 (228) | 5,897 (5,017) | 1,803 (528) |
| 64 × 1 | 367 (14) | 2,776 (1,431) | 604 (29) |
| 4 × 4 | 1,660 (768) | 2,456 (1,259) | 2,456 (1,259) |
| 16 × 16 | 88 (1) | 54 (1) | not measured |

The difference was not friction itself, as without any all give the same at four substeps. It was `hardly_moved` in
`refresh.rs`: as in Box3D nothing that was fast kept its points, however little it moved against its neighbour,
and with points looked for anew in each step things lose their grip. It is the same with the column in the table at the top.
Neither the pushes that the new points inherit nor how far ahead points are looked for changed anything. Now
only how fast two are against each other counts. Leaving the exception out altogether lets boxes and barrels sink
into the ground: what lands comes down on other corners than those it has.
What has joints is still looked at anew: in 130 heaps of ragdolls, each begun a little differently, it made no difference (22
and 23 have somebody awake after five seconds, all sleep after 4.55 and 4.56 s in the mean). Nor in 432 heaps
of hulls, of which 4 and 5 do not come to rest within 15 s.

## Things that turn fast

`Body::axle` says what a body is round about: a ball about everything, wheels, barrels, capsules and
hulls of twelve sides or more about one line. Turning about that goes nowhere, so nothing limits it but
the numbers (`MOST_SPIN`), and nobody sweeps it. All other turning may be a quarter turn in a substep
(`MOST_TURN`), 377 radians per second as games step.

- The arms of a contact stay as they were when the step began, which is right for all that turns
  little. What turns more than `FAR_TURN` in a substep gets its inertia and its arms worked out anew in
  each, and its contacts push from nothing (`flag::AFRESH`): then every push can only take energy.
  Joints keep their pushes but take the inertia of now too (`Joint::weigh`). With that of before, a
  push across a thin limb is partly one along it, and energy comes from nowhere.
  In a heap, what has no joints keeps all as it is up to `FAR_TURN_IN_HEAP`: there pushes have to add up
  from one substep to the next, or whatever is below is squeezed.
  What rolls faster than `ROLL_TURN` gets new arms and keeps its pushes, so that a wheel still
  carries its car.
- What touches the ground with balls keeps the part of its arm that goes from the middle of the ball
  to the ground (`Axle::Balls`, `Tumble::core`), however its axle swings. A barrel leans over an edge,
  so its whole arm swings.
- A ball with its weight not in the middle gets its points anew in each step while it moves
  (`refresh::leans`). With kept ones the ground pushes it back too late, and it swings higher and higher
  with steps of any length. A capsule whose weight is off its line is round about nothing, but keeps the
  part of its arm below the line all the same (`Axle::OnBalls`). Its points are not looked for two steps
  ahead as those of other capsules (`refresh::Soon`), which would take its swing away.
- Whoever puts a body into another turn, as `sweep` does, has to turn its spin with it. A stick that
  spins along itself has a hundred times the energy if the same spin comes to go across it.
- `Body::whole_turns` counts what `last_turn` and `pose` do not tell. `sweep::Way` cuts the way of a
  step into parts of an eighth turn at most.
- Contacts know where an end was when the step began. What spins fast has it through a thin wall before
  they notice, so `sweep` also looks how deep each end is behind what lies between it and the middle of
  the body (`Mover::pokes`). At two centimetres (`POKES`) the body stops, and the end loses the speed at
  which it goes further in (`hold_up`). With triangles it looks at eight moments of the way, since an end
  goes in through one and is behind its neighbour by the end. For the same reason a corner is only left to
  contacts if it was near when the step began, not when a later part of the way did. What runs along the ground is left to
  contacts, and so is what hangs on a joint. `tests/all/spin.rs` asks that no end gets three centimetres
  through a wall or a sheet and that nothing sticks in it. Of 9,000 other throws, at up to 370 rad/s or
  400 m/s, half against a wall and half against a sheet, 2 had an end deeper than that, for one step
  each, the worst 13 cm.

## On meshes and ground from heights

- Every triangle finds its own way to push. `surface/seams.rs` then asks the triangles around it
  whether a body can come from there at all: an edge inside a flat floor says nothing, the edge of a
  step does. Where one may not, the front of the triangle speaks or a neighbour does.
- What touches in one plane becomes one manifold, and at most `MOST_MANIFOLDS` are kept: first those that
  it lies on, then the deepest and those farthest apart. The lowest point of a plane is always among those
  that stay, or a body sinks in at each edge between triangles.
- Capsules side by side, up to 11° from parallel, are held at both ends of what they have in common as long
  as both are within reach, and where they cross if that is closer. Box3D does so up to 3°. Between those a shin
  on a shin in a heap had one point that jumped from end to end, and one heap of 33 took more than 900 steps to rest.
- A capsule that is nearest at an edge is held at its ends as well. Held at the edge alone it tips over
  until an end is in the ground.
- `SurfaceContact` knows the triangles in a box a bit larger than the shape and longer to where it is
  going. As long as the shape stays inside, nothing is looked up again. The box in which triangles are
  looked up has to be larger still by `SPECULATIVE`, or a body sinks in before anyone tells.
- On ground from heights small things take a way of their own (`surface/patch.rs`), with no list: up to
  five by five cells below them and one more all around are worked out anew in each step, eight at once,
  and with that also which way each triangle looks and what is beside it. `seams.rs` is the same for both.
  A test compares it with a mesh of the same triangles. Whatever is over more cells takes the way of
  meshes.
- A ray over heights walks along the lines of the grid, first over blocks of 16 by 16 cells whose lowest
  and highest point is known. Close to a corner or along a line rounding decides which cell it is in, so
  there all of them are looked at.
- `hidden.rs` does between bodies what the seams do inside a mesh, for tiles laid side by side. It only
  hides from what slides along them, never from what comes down on them.
- `sweep` lets a body with joints sink in a little, since stopping it would tear at them. A free one is
  stopped where it meets the ground, or it would come out on the wrong side of a thin triangle.
- Coins, cards and panes are thinner than what contacts let things overlap by. So the sweep keeps the middle
  of a shape off what it meets by a part of its own thickness, and one that is held like that goes on
  turning, or a needle that came down on its end would never lie down. And on a sheet that holds things on
  both sides each stays on its side until its middle is well on the other (`side_of`): pushed from both, it
  would stick in the sheet. Tested from 0.2 mm on; stacks of them are pressed flat, as in Rapier.
- A limb that meets something takes all that hangs together with it back to that moment, or the joints
  would open. If it lay there already it does not: one under a heavy trunk is stopped in every step, and
  the figure would stand still in time, weigh nothing and glide. It is lifted by what the limb went in.
  But not by its own leg, and what is loose takes no speed from it: only the contact may do that, since it
  gives the other body the same. Before, somebody who fell with a hand on their own trunk lost four fifths of
  their momentum in one step.

How long it takes, on one thread of a Ryzen 7 7445HS, against Box3D and Parry 0.31 by turns on
30 December 2026 (`examples/surface_bench.rs`, `tools/surface_bench.c`; best of several runs, cells of
half a metre; the first two rows on a processor that was slowed down by other work, for all alike):

| | ours | Box3D | Parry |
|---|---|---|---|
| Step of 2000 that slide over heights: box, cylinder, capsule, ball (ms) | 12.7, 16.4, 8.0, 2.0 | 14.2, 17.1, 8.8, 2.4 | |
| The same over a mesh (ms) | 15.2, 18.3, 11.1, 3.0 | 16.9, 19.6, 10.6, 4.6 | |
| One contact with heights, again: box, cylinder, capsule, ball (µs) | 4.6, 6.4, 2.0, 0.67 | | 9.6, 27.3, 7.0, 2.3 |
| One contact with a mesh, again (µs) | 5.9, 7.5, 2.7, 1.3 | | 9.3, 28.8, 7.0, 2.0 |
| Triangles of heights in a box of 1 m, of 4 m (ns) | 55, 284 | 103, 733 | 42, 159 |
| Triangles of a mesh in a box of 1 m, of 4 m (µs) | 0.48, 2.8 | 0.86, 4.8 | 1.3, 4.1 |
| Ray onto heights, onto a mesh (ns) | 108, 315 | 111, 424 | 122, 611 |

Boxes on heights lost a part of that lead when corners beside a face began to be watched, without which 77 mm
of overlap went unnoticed. Now only a corner that goes down makes the axis be searched again. By turns on 31 December, best
and middle run: 9.14 and 9.82 ms before that watch, 10.25 and 10.65 with it, 9.58 and 10.64 now, Box3D
11.36 and 12.10.

## Looking for things

`Broad` has one tree for what stands and one for what moves. A ray has to wait for memory more than it
has to calculate, so for what stands there is a second tree, only for rays (`eights.rs`): eight boxes in
a node, each side in one byte, all of them compared at once, and the nearest child first. It is made once
somebody has asked for enough rays to pay for it. No step waits for that: a few thousand leaves are
copied in each, a free thread builds beside the game, and then the tree catches up with what came, went
and moved meanwhile, 64 of them in a step. For 100,000 bodies that is about 50 steps, and the longest of
them takes 0.36 ms. Until then rays go through the old tree, and which one it is changes no bit of an
answer: of two that are hit at the same distance the lower number is given. A saved world takes the
new tree along, or begins it again if it was not ready. Many rays at once (`Space::rays`) go through the new tree 32 together, and while one
waits for memory the next one goes on. A test compares both ways with asking every body.

New pairs are looked for by holding branches against each other, as in Box3D. A third of these boxes
meet, and no processor guesses which: each time it is wrong it could have looked at five more. So the
search has no branch that depends on it. It writes down every pair of nodes in each list it may belong to
and moves on in a list only if it does (`List` in `broad.rs`). All of a thread's starts lie on one stack
instead of one after the other, which has the same reason. The order in which pairs are found does not
matter, as they are sorted in the end.

The wide kernels must have no calls in them: a closure is not compiled for AVX2 with the function around
it, and every call then moves all registers to memory and back. So they are plain loops and functions
with `#[inline(always)]`.

The same input for each engine, one thread unless it says otherwise, on a Ryzen 7 7445HS in turns on
30 December 2026 (`examples/search_bench.rs`). First the best, then the middle of the calmest round. The
clock of this computer jumps between two speeds, which changes all of them alike:

| | ours | Box3D | Rapier, Parry |
|---|---|---|---|
| Nearest hit of a ray among 100,000 bodies (µs) | 0.67, 0.68 | 1.60, 1.66 | 1.86, 1.88 |
| Any hit (µs) | 0.59, 0.60 | 1.40, 1.46 | |
| Many rays, each, 1 thread (µs) | 0.60, 0.60 | | |
| Many rays, each, 6 threads (µs) | 0.13, 0.13 | | |
| Ray onto a mesh (µs) | 0.57, 0.68 | 0.78, 0.80 | 1.36, 1.38 |
| New pairs of 10,000 that move, 1 thread (ms) | 0.68, 0.91 | 0.75, 1.00 | |
| New pairs, 6 threads that are at work already (ms) | 0.19, 0.25 | 0.20, 0.26 | |
| Trees after that, on one thread beside the contacts (ms) | 0.47, 0.50 | 0.55, 0.59 | |
| Boxes, pairs and trees one after the other, 1 thread (ms) | 1.29, 1.57 | 1.51, 1.88 | 3.80, 4.71 |
| Distance of two shapes, again (ns) | 83, 84 | 101, 101 | 340, 340 |
| Distance, never asked before (ns) | 156, 157 | 159, 159 | |
| Two boxes, again and new (ns) | 93, 93 and 191, 193 | 135, 136 and 243, 247 | 256, 261 |
| Two hulls, again and new (ns) | 109, 109 and 247, 252 | 148, 149 and 266, 274 | 441, 448 |
| When two shapes meet on their way (µs) | 1.12, 1.12 | 1.35, 1.35 | 9.84, 9.85 |

## Parts and what they offer each other

Files belong to one part. Whoever needs something else from another's file asks for it, or adds it in
a commit of its own.

| Part | Files | Offers |
|---|---|---|
| base | `lib math tuning simd shared step body collider contact manifold` | types that all share |
| hulls | `hull.rs round.rs shape.rs collide/*.rs refresh.rs` | `Hull::{cube, of, cylinder, scaled}`, `Shape::hull`, `Round::{cylinder, cone, new}`, `Shape::{mass, bounds, inner_and_outer}`, `collide::convex(a, b, b_in_a, cache, out)`, `refresh::refresh(contact, colliders, bodies, dt)` |
| surfaces | `surface/*.rs` | `Mesh`, `Height`, `surface::collide(surface, convex, convex_in_surface, seen, out)`, `each_triangle(box, …)` |
| search | `tree.rs eights.rs broad.rs distance.rs depth.rs cast.rs sweep.rs query.rs` | `Tree`, `Broad::{insert, remove, set, pairs}`, `distance`, `Shape::{ray, cast, overlaps}`, `sweep::time_of_impact`, world queries |
| solver | `graph.rs solver/*.rs` | `Graph::{add, remove}` for contacts and joints, `solver::solve(…)` |
| joints | `joint/*.rs` | `Joint`, with `prepare`, `warm`, `solve`, `load` |
| world | `world.rs island.rs events.rs`, `game-physics/bench`, `examples/` | `World`: bodies, colliders, joints, `step`, events, sleep; the benchmark |

`collide::convex` and `surface::collide` work in the space of the first shape:

    pub fn convex(a: &Shape, b: &Shape, b_in_a: &Pose, cache: &mut Cache, out: &mut LocalManifold);

`refresh` turns that into the world, finds the points of the last step again by their features, keeps
their impulses, and sets `TOUCHING`, `BEGAN`, `ENDED`, `RECYCLED`. It touches one contact only, so any
number run at once.

Barrels, cones and capsules without joints are looked at two steps ahead, and anew in each step while
they roll. The solver keeps normals and levers for a whole step; with old ones a barrel that rocks gains
energy, with later ones it loses some and comes to rest. On straight ways neither is so. On a surface a
hull stands in for a barrel or cone, with a corner line where it is lowest: one hull for each way that
the slopes under it look. Of what all of these find, the best eight patches stay.

Grains need lengths of their own size: how near two points count as one and how far ahead something that rolls
is looked at follow the size of the body. Down to 3 mm, and sticks of 0.3 mm, everything lies on boxes, meshes and
heights; at 2 mm one in four of the thinnest sticks sinks into a surface, at 1 mm most things do. A round cone or barrel
on its side rolls on nearly for ever, as a capsule does; a hull of 32 sides rests, as in Box3D, which has no round
ones. `Material::rolling` stops both.

A `Hull` has at most 128 corners, faces and edges, and its kernels try all of them at once in wide
registers. `Shape::hull` makes one if there is room for all corners, and otherwise a `Large`, with numbers
of 16 bits and up to 65,535 edges, over 20,000 corners. That one is never searched as a whole. The farthest
corner is found from neighbour to neighbour (`hull/large.rs`), the way that parts two of them with GJK from
the way of the last step, and with EPA once they overlap (`depth.rs`). Then the two faces that look along
it are cut to each other, and at most four points stay as with small ones (`collide/large.rs`,
`surface/large.rs`). It works against everything, also where the other is small.

A joint is solved with two `State`s and what it stored in `prepare` (where the bodies are read):

    fn prepare(&mut self, a: &Body, b: &Body, step: &Step);
    fn warm(&mut self, a: &mut State, b: &mut State);
    fn solve(&mut self, a: &mut State, b: &mut State, step: &Step, push: bool);

The solver takes what it needs and owns the threads while it runs:

    pub struct Solving<'a, 't> {
        pub step: &'a Step,
        pub team: &'a mut Team<'t>,
        pub bodies: &'a mut [Body],
        pub awake: &'a [u32],          // indices of bodies; `Body::awake` is the place in here
        pub resting: &'a [u32],        // asleep by themselves: they weigh, but do not move
        pub contacts: &'a mut [Contact],
        pub joints: &'a mut [Joint],   // `bodies[0]` may be `NONE`, the world
        pub graph: &'a Graph,          // every contact and joint that is to be solved
        pub scratch: &'a mut Scratch,  // everything it keeps between steps
    }

It leaves new velocities, `centre`, `pose`, `last_centre`, `last_turn` and `inverse_inertia` in the
bodies and impulses in contacts and joints. `force` and `torque` are used up. The gaps of
`RECYCLED` contacts are still those of an earlier step when it begins if `gaps_are_old` says so: it follows them
itself (`refresh::follow`), and whoever wants them sooner does the same and takes the flag away. Boxes, sweeping and sleep are the world's.
