# Halving a body

Opt-in. A file with no `seam` line never enters the pass, and the cube, the box, the cars and both NHTSA wall files have no such line. Code: `src/sim/halve.rs`. Grammar: `docs/FORMAT.md`, the `seam` line, version 4.

The pass runs after force fracture, weld tear and blade cuts. It does not change the step limit: a seam is not a spring. With no seam the call returns before it reads a node.

A seam is one plane, `through` a point with a `normal`. The sign of `(position - through) · normal` at build puts each node on side A (zero or positive) or side B (negative). That assignment does not follow the nodes as they move. A beam or a weld with its ends on different sides is a crossing member. The body is in half when every crossing member has failed and both sides had nodes at build. One seam opens at most once. Seams are judged in file order. There is no random number.

The frame is the car frame of `docs/FORMAT.md`: x forward, y up, z to the right. A pull along the car is a normal along x. A left/right side tear is a normal along z. A beltline rollover tear is a normal along y. A pole is a vertical segment. Those are the arrangements the tests use. The law itself is only the plane, the mode and the file's number.

## What is verified

The checks in `tests/halve.rs` use masses, stiffnesses and speeds that are exact in binary64.

- The two side masses sum to the body mass.
- `residual` is the body's momentum before the pass minus its momentum after. Pull and roll do not change a velocity, so the residual is zero and each side's momentum is unchanged. A side impact or a pole records the difference the external object took.
- A side impact whose two halves each move as one speed along the normal removes exactly the file's energy from that centre-of-mass kinetic energy, and leaves each node's tangential velocity as it was. The scale is the blade's: `sqrt((KE - U) / KE)` with `KE = ½ M_a v_a² + ½ M_b v_b²` along the normal.
- A pole uses `cut_hit` and `scaled_normal` from the fracture layer, so a beam pays the same energy on the same normal as a `cut` line. The residual of a pole that finishes the half is the momentum that pole has taken, including cuts from an earlier substep that could not report the half yet. That running total is stored on the seam, so a checkpoint restore keeps it.
- Two runs of one input match bit for bit, including after `advance`. Nothing pins a hash that Windows and Linux would have to share.
- A body with no `seam` does not open, including one whose crossing beams have already force-fractured.
- Members that do not cross the plane stay in the solver.
- A pole that misses one crossing beam, or that cuts every crossing beam while a crossing weld is still live, does not report a half. A blade still does not cut a weld (`docs/physics/fracture.md`).

`scenarios/cube.bsn`, `scenarios/box.bsn`, `scenarios/car_basic.bsn`, `scenarios/validation_car.bsn`, `scenarios/validation_wall.bsn` and `scenarios/validation_wall_m5.bsn` parse with an empty seam list. The test does not open the Rio files (`validation_car_b.bsn`, `validation_wall_b.bsn`, `validation_wall_b_m5.bsn`, `validation/test-b.pulse.csv`).

## What is plausible, and was not fitted

Accent 7504 is the calibration car. Its pulse was not used to choose a strength or an energy. Rio 7751 was not read. The frozen Stage 6 margins are untouched: delta-v 6%, peak 18%, peak time 22 ms, duration 10%, OLC 15%, static crush 20%.

The NHTSA curves in this repo are full-width rigid-barrier pulses. They are not a side impact, a pole impact or a rollover, and they do not contain a measured load at which a body came apart. `validation/README.md` records that NCAC/CCSA reports were outside the sources for that data set; none are in the tree. No seam number is a fit to those curves.

- **Pull.** The section opens when the sum of the tensile elastic forces in the live crossing members exceeds `strength`. The sum uses the same `k (length - rest)` as a force fracture, tension only, damper not included. Equality does not open. This is not a measured joint strength: there is no area, no peel moment and no coupon in the repo.
- **Side.** The two halves are approaching when `(v_b - v_a) · (com_b - com_a) < 0`. The energy is the cut's normal kinetic energy, with each half as one mass at its centre of mass. One `U` pays for the whole section. Nodes of a half that do not share one normal speed also have their internal normal speeds scaled, so the drop in the sum of the nodes' kinetic energy can exceed `U`. The tests use one speed per half, where the drop equals `U`. A rebound does not open the seam. This is not a measured side-impact tear load.
- **Pole.** The capsule is the blade. Each crossing beam it meets pays `energy` on its own, in beam index order, and a later beam sees the velocities an earlier cut changed. The half is reported only when the capsule, or an earlier fracture, has failed every crossing beam and every crossing weld has already torn. Energy already spent, and the momentum already removed from each side, stay on the seam until that report. A weld that tears on a later substep does not zero them. The file sets the radius. A regulatory pole diameter is not assumed.
- **Roll.** The section uses the pull law, and only after `com_a - com_b` has turned by at least a right angle from its direction at build. That is the body on its side or farther, including inverted. It is not FMVSS 216 roof crush, and it is not a tripped-rollover sliding speed. Compression does not open it.

After the split the two sides stay in the node-beam solver. They are not turned into rigid bodies. Rapier is already linked for the soft-body solver and was not started here: a second rigid world belongs with Voronoi debris, and an internal tear does not need one. The pass adds no impulse of its own on pull or roll. On side and pole the residual is the impulse the barrier or the pole took, which is why the body's momentum changes and the books still add up. For a pole that impulse is the sum kept on the seam, not only the cut in the substep that reports the half.

## Output

`--events` prints a line only when a seam opened:

```
split t=<s> mode=<pull|side|pole|roll> mass_a=<kg> mass_b=<kg> members=<n> amount=<N or J> residual=<x> <y> <z>
```

`amount` is the section force in newtons for pull and roll, and the energy spent in joules for side and pole. It is zero when this pass spent nothing because the crossing members had already failed some other way. A pole's amount is every joule that pole has spent, including on earlier substeps. `members` counts crossing beams and crossing welds. A torn weld is still not a broken beam.
