# Tearing, cutting and fracture

Opt-in failure for the node-beam model. A body that does not set `fail_force`, a `weld` line or a `cut` line never enters these passes. The cube, the box, the cars and both NHTSA wall files are in that set, so their samples do not move. Code: `src/sim/fracture.rs`. Grammar: `docs/FORMAT.md`, version 4.

Broadsword node 3.4, Voronoi chunks handed to rigid bodies, is the opt-in layer in `docs/physics/voronoi.md`. It runs only after a fracture from this file, and only when the body has a `voronoi` line. `DEVELOPMENT_PLAN.md` stage 6 already counts permanent crumple as its breaking check; that is `yield_strain` and `break_strain`. What this file adds is axial fracture, a spot-weld tear and a blade that severs a member.

## What is not claimed

No coefficient was fitted to a crash test. Accent 7504 is the calibration car and Rio 7751 is held out; neither file opts in, and Rio was not read to choose a threshold. The frozen Stage 6 margins (delta-v 6%, peak 18%, peak time 22 ms, duration 10%, OLC 15%, static crush 20%) are unchanged. A beam here is a spring, not a shell element: there is no area, no shear, no bending, and no crack path. A number in the file is the whole material law.

## Order in one substep

`integrate` (weld kick, then the structural solver and contacts), then `apply_breaks` (the existing strain break), then force fracture, then weld tear, then cuts, then the solver's plastic rest copy, `apply_yield` and `apply_unload`. A beam that trips both the strain limit and the force limit in one substep is recorded only as a strain break. Passes run in file order for welds and cuts, and in beam index order inside a pass. There is no random number.

## Axial force fracture (`fail_force`)

Optional on a material, in newtons, after `unload_return` when that key is present. A beam fractures when the elastic force

    |k * (length - rest)| > fail_force

The damper is not part of the test. A damper spike is not a material strength. The beam is then removed from the solver, the same way a strain break removes it, and it does not come back. Positions and velocities are not changed by the pass itself. The elastic energy `(1/2) k (length - rest)^2` leaves the mechanical budget. It is not returned as kinetic energy. Momentum of the nodes is unchanged by the pass.

`k * (length - rest)` is the axial load of a spring. If someone reads `k` as `E A / L`, that load is `stress * A`, but the format does not store `A`. Calling the key a stress would be inventing an area.

Compression and tension both count. A plastic beam is a poor fit for a force limit above its yield plateau: after yield the compressive force sits near `k * yield * rest0`, so a larger `fail_force` never fires in compression, and in tension it fires only once the yielded rest has grown enough that `k * yield * rest` exceeds it, or on the one substep that overshoots before yield moves the rest. The check runs before yield, on the rest from the start of the substep. A `fail_force` below the yield force fractures while the beam is still elastic. That is a brittle member, and it is allowed.

A length below 1e-12 m is skipped, as the force step skips it. A non-finite length does not fracture; `Sim::check` reports the node.

## Spot welds (`weld`)

`weld <a> <b> strength <F> stiffness <k> [damping <c>]`. The rest length is the distance between the nodes when the sim is built. A zero-length weld is refused: this is not a coincident-node constraint.

Before the structural step, every live weld applies the same spring-damper force a beam would, from the start-of-substep positions and velocities, and that force is added to the node velocities. The structural solver then moves the positions. Weld damping and beam damping are not solved as one system. The weld stiffness is included in the Gershgorin step limit, so a weld that would need a smaller step is refused at construction. With no welds the limit sees the same beam slice as before.

A weld tears when the tensile elastic force `k * (length - rest)` exceeds `strength`. Compression does not tear: the joint is a spot weld, and this model has no peel moment and no nugget shear to fail in. The damper is again not the strength. The tear pass does not change velocities. The weld's elastic energy leaves the budget. A torn weld never carries force again.

The 50% strain abort does not look at welds. A weld shorter than 1e-12 m adds no force and does not tear on that pass. A blade does not cut a weld. Two welds on the same node pair are refused; a weld may share its nodes with a beam.

## Cutting (`cut`)

`cut x1 y1 z1 x2 y2 z2 radius <r> energy <U>`. The blade is the capsule of radius `r` around that segment. It does not push. A beam whose closest distance to the segment is greater than `r` is untouched, including its velocity bits.

When the beam meets the capsule, the kinetic energy of its two nodes along the cut normal is

    KE = (1/2) m_a (v_a · n)^2 + (1/2) m_b (v_b · n)^2

`n` is the direction from the closest point on the blade to the closest point on the beam. If those points are closer than 1e-8 m, `n` is the blade direction crossed with world +Y, or with world +X when the blade is parallel to Y. The sign of `n` does not change the result: the update removes the normal component of velocity in proportion, and the tangential component is left as it was.

The beam is severed only when `KE >= U`. The normal component of each node's velocity is multiplied by `sqrt((KE - U) / KE)`, which removes exactly `U` from that normal kinetic energy. The blade takes the difference in normal momentum. The body's momentum along `n` is not conserved. Tangential momentum of each node is unchanged. The severed beam's elastic energy leaves the budget as well, on top of `U`, and is not returned as kinetic energy.

If `KE < U` the beam is not severed and nothing about it changes. It can pass through the blade. That is a limit of this model, not a contact.

Cuts run in file order, beams in index order. The first blade that severs a beam is the one that spends energy. A later beam sees the velocities an earlier cut already changed. A beam that is already broken is skipped.

## Output

`--events` prints strain breaks as before (`break t= beam= strain=`). Force fractures, tears and cuts are extra lines, and only when one happened:

```
fracture t=<s> beam=<index> force=<N> strain=<absolute>
tear t=<s> weld=<index> force=<N>
cut t=<s> beam=<index> energy=<J> strain=<absolute>
```

The CSV column `broken_beams` counts severed beams. A torn weld is not a beam and is not counted. With no opt-in failure the column matches the old strain-break count, which is zero on the current scenarios.

## Tests

`tests/fracture.rs` and `tests/format/fracture.rs`. The energy and momentum checks use dyadic masses, stiffnesses and speeds and compare values bit for bit inside one run. Two runs of the same cut are compared the same way. Nothing pins a hash that Windows and Linux would have to share.

A `seam` line, judged after the cuts, can open that section into two halves (side impact, pole, rollover, pulling apart). With no seam the pass is not entered. See [halve.md](halve.md).
