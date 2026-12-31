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

1. **Pairs**: colliders whose fat boxes left their place in the tree look for new neighbours. New
   pairs become contacts, pairs whose boxes parted go.
2. **Collide**: each awake contact is kept if its bodies barely moved against each other, and worked
   out anew otherwise. Contacts that begin or end to touch enter or leave the constraint graph and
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

## Rules of the whole crate

- The same bits for any number of threads and on any processor. Nothing depends on which thread was
  first: results go to the place of their index, or are sorted. No fused multiply-add, no estimated
  roots, no `sin`, `cos`, `atan2` or `powf` of the standard library in a step (they differ between
  systems): `math.rs` gets our own. No hash map is iterated.
- No allocation in a step that is like the one before: buffers are kept.
- `unsafe` only in `simd.rs`, `shared.rs` and the solver, each with its reason.
- Normals point from the first body or shape to the second. Impulses push the second along the
  normal and the first against it.
- Whatever cannot be used (a hull of points in one plane, a mass of zero) is an error when it is made,
  never a panic in a step.

## Things that turn fast

`Body::axle` says what a body is round about: a ball about everything, wheels, barrels, capsules and
hulls of twelve sides or more about one line. Turning about that goes nowhere, so nothing limits it but
the numbers (`MOST_SPIN`), and nobody sweeps it. All other turning may be a quarter turn in a substep
(`MOST_TURN`), 377 radians per second as games step, and an eighth in a step for what has joints.

- The arms of a contact stay as they were when the step began, which is right for all that turns
  little. What turns more than `FAR_TURN` in a substep gets its inertia and its arms worked out anew in
  each, and its contacts push from nothing (`flag::AFRESH`): then every push can only take energy.
  Joints keep their pushes but take the inertia of now too (`Joint::weigh`). With that of before, a
  push across a thin limb is partly one along it, and energy comes from nowhere.
  What rolls faster than `ROLL_TURN` gets new arms and keeps its pushes, so that a wheel still
  carries its car.
- Whoever puts a body into another turn, as `sweep` does, has to turn its spin with it. A stick that
  spins along itself has a hundred times the energy if the same spin comes to go across it.
- `Body::whole_turns` counts what `last_turn` and `pose` do not tell. `sweep::Way` cuts the way of a
  step into parts of an eighth turn at most.

## On meshes and ground from heights

- Every triangle finds its own way to push. `surface/seams.rs` then asks the triangles around it
  whether a body can come from there at all: an edge inside a flat floor says nothing, the edge of a
  step does. Where one may not, the front of the triangle speaks or a neighbour does.
- What touches in one plane becomes one manifold, and at most `MOST_MANIFOLDS` are kept, those that
  are deepest and farthest apart.
- `SurfaceContact` knows the triangles in a box a bit larger than the shape and longer to where it is
  going. As long as the shape stays inside, nothing is looked up again. The box in which triangles are
  looked up has to be larger still by `SPECULATIVE`, or a body sinks in before anyone tells.
- On ground from heights small things take a way of their own (`surface/patch.rs`), with no list: up to
  five by five cells below them and one more all around are worked out anew in each step, eight at once,
  and with that also which way each triangle looks and what is beside it. `seams.rs` is the same for both.
  A test compares it with a mesh of the same triangles. Whatever is over more cells takes the way of
  meshes.
- `hidden.rs` does between bodies what the seams do inside a mesh, for tiles laid side by side. It only
  hides from what slides along them, never from what comes down on them.
- `sweep` lets a body with joints sink in a little, since stopping it would tear at them. A free one is
  stopped where it meets the ground, or it would come out on the wrong side of a thin triangle.

How long it takes, on one thread of a Ryzen 7 7445HS, against Box3D and Parry 0.31 by turns on
30 December 2026 (`examples/surface_bench.rs`, `tools/surface_bench.c`; best of several runs, cells of
half a metre):

| | ours | Box3D | Parry |
|---|---|---|---|
| Step of 2000 that slide over heights: box, cylinder, capsule, ball (ms) | 8.9, 12.3, 5.3, 1.6 | 11.1, 14.3, 6.5, 1.9 | |
| The same over a mesh (ms) | 11.5, 14.8, 8.8, 3.1 | 14.9, 16.5, 7.9, 3.4 | |
| One contact with heights, again: box, cylinder, capsule, ball (µs) | 4.6, 6.4, 2.0, 0.67 | | 9.6, 27.3, 7.0, 2.3 |
| One contact with a mesh, again (µs) | 5.9, 7.5, 2.7, 1.3 | | 9.3, 28.8, 7.0, 2.0 |
| Triangles of heights in a box of 1 m, of 4 m (ns) | 55, 284 | 103, 733 | 42, 159 |
| Triangles of a mesh in a box of 1 m, of 4 m (µs) | 0.48, 2.8 | 0.86, 4.8 | 1.3, 4.1 |
| Ray onto heights, onto a mesh (ns) | 156, 315 | 112, 424 | 123, 611 |

## Parts and what they offer each other

Files belong to one part. Whoever needs something else from another's file asks for it, or adds it in
a commit of its own.

| Part | Files | Offers |
|---|---|---|
| base | `lib math tuning simd shared step body collider contact manifold` | types that all share |
| hulls | `hull.rs round.rs shape.rs collide/*.rs refresh.rs` | `Hull::{cube, of, cylinder, scaled}`, `Round::{cylinder, cone, new}`, `Shape::{mass, bounds, inner_and_outer}`, `collide::convex(a, b, b_in_a, cache, out)`, `refresh::refresh(contact, colliders, bodies, dt)` |
| surfaces | `surface/*.rs` | `Mesh`, `Height`, `surface::collide(surface, convex, convex_in_surface, seen, out)`, `each_triangle(box, …)` |
| search | `tree.rs broad.rs distance.rs cast.rs sweep.rs query.rs` | `Tree`, `Broad::{insert, remove, set, pairs}`, `distance`, `Shape::{ray, cast, overlaps}`, `sweep::time_of_impact`, world queries |
| solver | `graph.rs solver/*.rs` | `Graph::{add, remove}` for contacts and joints, `solver::solve(…)` |
| joints | `joint/*.rs` | `Joint`, with `prepare`, `warm`, `solve`, `load` |
| world | `world.rs island.rs events.rs`, `game-physics/bench`, `examples/` | `World`: bodies, colliders, joints, `step`, events, sleep; the benchmark |

`collide::convex` and `surface::collide` work in the space of the first shape:

    pub fn convex(a: &Shape, b: &Shape, b_in_a: &Pose, cache: &mut Cache, out: &mut LocalManifold);

`refresh` turns that into the world, finds the points of the last step again by their features, keeps
their impulses, and sets `TOUCHING`, `BEGAN`, `ENDED`, `RECYCLED`. It touches one contact only, so any
number run at once.

Barrels, cones and capsules without joints are looked at two steps ahead, except on surfaces, and anew
in each step while they roll. The solver keeps
normals and levers for a whole step; with old ones a barrel that rocks gains energy, with later ones it
loses some and comes to rest. On straight ways neither is so.

A joint is solved with two `State`s and what it stored in `prepare` (where the bodies are read):

    fn prepare(&mut self, a: &Body, b: &Body, step: &Step);
    fn warm(&mut self, a: &mut State, b: &mut State);
    fn solve(&mut self, a: &mut State, b: &mut State, step: &Step, push: bool);

The solver takes what it needs and owns the threads while it runs:

    pub struct Solving<'a> {
        pub step: &'a Step,
        pub pool: &'a Pool,
        pub bodies: &'a mut [Body],
        pub awake: &'a [u32],          // indices of bodies; `Body::awake` is the place in here
        pub resting: &'a [u32],        // asleep by themselves: they weigh, but do not move
        pub contacts: &'a mut [Contact],
        pub joints: &'a mut [Joint],   // `bodies[0]` may be `NONE`, the world
        pub graph: &'a Graph,          // every contact and joint that is to be solved
        pub scratch: &'a mut Scratch,  // everything it keeps between steps
    }

It leaves new velocities, `centre`, `pose`, `last_centre`, `last_turn` and `inverse_inertia` in the
bodies and impulses in contacts and joints. `force` and `torque` are used up. The gaps of all points,
also of `RECYCLED` ones, must be right when it begins. Boxes, sweeping and sleep are the world's.
