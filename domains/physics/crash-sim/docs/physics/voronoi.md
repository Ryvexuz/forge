# Voronoi debris

Opt-in, and only after the fracture layer. A file with no `voronoi` line never enters this pass. The cube, the cars, and both NHTSA wall files are in that set.

This is the piece of Broadsword node 3.4 that fits on the node-beam model: a wall shatters into rigid chunks. It is not a validated crash fracture. No coefficient was fitted to Accent 7504. Rio 7751 was not read. The frozen Stage 6 margins are unchanged.

## The line

Version 4, after `group` and before `velocity`:

```
voronoi <group> seeds <n>
```

`<group>` is a group already in the file, with at least 4 nodes. `<n>` is an integer from 3 to 16 (`MAX_VORONOI_SEEDS`), no decimal point and no leading zero. A body has one such line at most. The cells are clipped in `src/sim/voronoi_solid.rs`. Rapier 0.36 (Apache-2.0), already used for the soft-body solver, steps the chunks. `meshless_voronoi`'s `rug` and `malachite` backends are LGPL, so they were not used. `voronoid` 0.0.2 was not used. `spade` is no longer a direct dependency; Parry still links it for its own 2D diagram.

## When it fires

After the strain-break, force-fracture, and cut passes of a substep. The first of those that severs a beam whose two nodes are both in the group shatters the group. A later substep does not shatter again. A weld tear does not. Nothing here runs on a substep that did not sever such a beam.

The body volume is the convex hull of the group's node positions at the shatter. Seeds are the R3 sequence (the real root of x^4 = x + 1, about 1.2207440846057596) placed in the hull's axis-aligned box, inset 5% from each face. A seed that still falls outside the hull is pulled toward the hull centroid until it is inside. There is no random number. Each cell is that hull cut by the perpendicular bisectors of the other seeds. The cut keeps the mesh: faces are clipped and the open loop is closed with the cut polygon, wound opposite the faces it meets. A point within `1e-9` of the body's extent of a plane counts as on the plane, and coplanar points share one face. The mesh is kept only when every edge belongs to two faces of opposite winding and `V - E + F = 2`. The cells are convex and fill the hull. A 0.2 m by 0.4 m group with one corner moved to y = 1.8 still does so at `h = 0.01` and at every halved step down to `h = 0.01/1024`. A flat group, a group with no volume, a non-finite node, or a seed set that repeats is refused at the shatter and `Sim::check` reports it. Nothing in that path panics.

Each cell's volume and its inertia about its own centroid are the integrals of a uniform solid (density 1, then scaled). Its mass is the group's mass times its volume over the sum of the cell volumes; the rounding residual is added to the largest cell so the masses add up to the group mass. The inertia is that solid's inertia times the cell's density, and Rapier is given those mass properties as `f32`. Every chunk is given the group's mass-weighted linear velocity. Spin is not transferred: angular velocity starts at zero. The chunk can still spin later, because the inertia is the cell's, not a point mass.

The group's nodes stay at the positions they had when the shatter fired, and their velocities are set to zero. Every beam that touches the group is removed from the solver, the same way a strain break removes a beam. Every spot weld that touches the group is torn in the same pass, so it stops kicking. The weld kick of the shatter substep itself has already run, because that kick is before the freeze. Later substeps do not apply it. The elastic energy of the removed beams leaves the budget the same way a break does. The chunks carry the group's mass and linear momentum in the debris world. That world also has the body's collider planes, friction 0.5, restitution 0, and the sim's gravity. It steps with the same `h`.

A multi-car substep that is refused puts this state back with the chassis. The checkpoint holds the waiting group, or the Rapier world from before that substep, so the discarded shatter or debris step is not still there.

## What this is not

The hull fills concavities. A group whose nodes are not the corners of their own convex hull is treated as a uniform solid of that hull, not as the lumped masses at the nodes. The fragment centre of mass is the hull's volume centroid. It matches the node-mass centre only when the nodes already do. A cell whose volume is under 1e-8 of the hull is refused rather than kept as a sliver.

On a box, one cell reproduces the analytic volume, centroid, and inertia (`m/12` on each axis). With 3 to 16 seeds the cell volumes sum to the hull volume within 1e-6 relative, the volume-weighted centroid matches within 1e-6 m, and the parallel-axis sum of the cell inertias matches the hull inertia within 1e-5 relative. Those are the tolerances the tests check, not a claim of exact rational arithmetic. A corner tetrahedron matches the hand integral (volume 1/6, centroid 1/4, Ixx = 1/80 at density 1).

The blade still does not push. The chunks do not write back onto the node-beam positions. This does not mark Broadsword node 3.4 done: the wall settles as rigid chunks, and that is still not a validated fracture.

`Sim::shatter` is `(time, chunk count, group mass)` after it has fired, and `None` before. `Sim::debris_chunks` is the live Rapier pose: centre, linear velocity, and mass. `Sim::debris_fragments` is the shatter-time centroid, mass, volume, and inertia, and it does not move when the debris world steps. Two runs of one file match the fragment numbers bit for bit in one process, and the Rapier centres too. Rapier stores the pose as `f32`, so that pose match is not a promise across Windows and Linux, and neither number is a crash-test residual. `MultiSim::advance` still leaves a failed step where it failed. `MultiSim::advance_on_sweep` is the path that puts the checkpoint back, including a shatter that happened inside the refused substep.
