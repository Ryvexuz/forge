# CAD fold load

Opt-in sheet-metal fold of the Stage 8 crash rail, and the mean force of the folds that tube makes when it is crushed end-on. Code: `src/cad/fold.rs`. Tests: `tests/cad_fold.rs`. The rail itself, the constrained sketch and the filleted solid stay in `src/cad/rail.rs` and `src/cad/sketch.rs`.

Calling it is a function call. No scene file, car file or default scene uses it. `CrashRail::crash_bsn` is still the squash model (`σy A`). The folded file is an ordinary `bsn 1` body, so the format did not grow a version.

## What it does

`FoldedRail::from_rail` solves the rail's sketch and folds the mid-surface. The default Stage 8 section is the 60 mm × 50 mm rectangle with a 5 mm outer fillet, so each corner is a quarter-circle. The inner radius is the fillet minus the wall, 3.2 mm. The neutral radius is the fillet minus half the wall, and the k-factor is 0.5 so the neutral line is that mid-surface. A rail with fillet 0 is the sharp rectangle: four creases, inner radius 0 and k-factor 0, because a nonzero k-factor on a zero radius would add arc length the sketch does not have. In both cases the developed length is the mid-surface perimeter, which is the section area divided by the thickness.

An open sheet is the same fold operation with a caller-chosen flange, angle, inner radius and k-factor. The bend allowance is `|angle| * (inner radius + k-factor * thickness)`. The k-factor here is where the neutral axis sits in the thickness. It is not a measured K-factor for this steel.

`FoldedRail::crash_bsn` writes the eight outer corners and four axial longerons of the squash file. Stiffness is still `E A / L` split four ways, and the damping ratio is the rail's. The yield strain is `Pm / (E A)`, so the plateau of the four springs is `Pm`.

An open sheet's `crash_bsn` extrudes the folded neutral line and sets the plateau to `σy` times the blank's cross-section. It does not use `Pm`. The steel constants are the rail's DP590 numbers in both files.

## The folding load

```
M0 = σ0 t² / 4
Pm / M0 = 52.22 (C / t)^(1/3)
H = 0.99 C^(2/3) t^(1/3)
```

`C` is the mean of the two outer sides. `σ0` is the yield, 365 MPa for the rail. `H` is the half-length of one fold. The 52.22 already includes the effective crushing distance κ = 0.73, so the formula's usable shortening of a rail of length `L` is `κ L`. That stroke and the work `Pm κ L` are reported. The springs do not stop at that stroke.

The coefficient is taken from secondary accounts of Abramowicz and Jones, International Journal of Impact Engineering, 1984, "Dynamic axial crushing of square tubes". This task did not read that paper. The tests check three printed results that use this expression:

| Source | Section | σ0 | Printed Pm | What the test allows |
| --- | --- | --- | --- | --- |
| Tuljapure, Sarawade and Hupare, IOSR-JMCE, 2015 | 110 × 60 × 2.5 mm, C = 85 mm | 304 MPa | 80.356 kN | 1 N |
| Ronchietto, 50 mm square × 1.6 mm, as quoted by a 2026 crash-box note | 50 × 50 × 1.6 mm | 328 MPa | 34.53 kN | 10 N |
| The same note's rectangular example | 70 × 50 × 1.6 mm, C = 60 mm | 292.99 MPa | 32.78 kN | 10 N |

None of these is a crash-sim run, and none of them is Accent 7504 or Rio 7751. The front rail's own `Pm` is 48.266 kN, about 48.3 kN, against a squash load of about 135 kN on the filleted section (about 140 kN if the corners are left sharp). The fillet changes the area and not the outer sides, so it does not change `Pm`. That ratio is the formula. It was not moved to change a pulse.

Two other readings of the same section are computed and not used as the plateau:

| Reading | Flow stress or formula | Front-rail load |
| --- | --- | --- |
| Default | symmetric mode with κ, yield 365 MPa | 48.266 kN |
| Average flow stress | the same mode at (365 + 620) / 2 = 492.5 MPa | 65.127 kN |
| 1983, before κ | the 1984 load times κ = 0.73 | 35.234 kN |

The average is about 65.1 kN. The 1983 figure is about 35.2 kN, which is the "about 27% lower" reading. Mode B, from the review's coefficients evaluated as written, is 37.913 kN on this rail. Lazlo's other reading of that mode is 49.2 kN. 48.3 kN sits between those two. The crash beams stay on the symmetric 52.22 expression.

## Limits

- The symmetric mode was written for `C/t` above about 40.8. Below about 7.5 the mode is extensional and `mean_fold_force` returns an error. The front rail is at about 30.6, in the band where Abramowicz and Jones expect asymmetric mixed mode B. `mode_b_fold_force` evaluates the review's expression and is not the crash plateau. `FoldedRail::in_symmetric_band` is false for the front rail. Lazlo kept the symmetric-with-kappa model because 48.3 kN is inside his 37.9 to 49.2 kN readings of mode B.
- Wierzbicki and Abramowicz, Journal of Applied Mechanics, 1983, omit the effective crushing distance. `pre_kappa_fold_force` is that reading, the 1984 load times κ. It is not the crash plateau.
- No strain-rate raise. Two published Cowper-Symonds pairs for mild steel disagree by enough that picking one would be a material choice this file does not make. The default flow stress is the 365 MPa yield. `average_flow_stress_pa` is the 492.5 MPa mean of yield and tensile strength, and the load at that stress is the 65.1 kN bound, not the plateau.
- The default sketch uses the 5 mm fillet. The folding load still uses the outer sides, 60 mm and 50 mm. A caller who sets `fillet` to 0 gets the sharp rectangle, the sharp area, and the same `Pm`.
- No lobes and no densification. The body is four springs. They hold `Pm` after yield until the sim's 50% strain abort. A packed fold would get stiffer, not stay flat, and then lock up. This model does not.
- The hoop walls are not meshed. The crash file's four stations are the fillet midpoints (the metal corners), or the sharp corners when the fillet is 0. An open sheet's radiused bend is sampled at the two tangents and one mid-arc point.
- The k-factor is not measured. The filleted rail uses 0.5 so the neutral line is the mid-surface. Sharp corners use 0 so the developed length matches the sketch.
- OpenCascade is not linked. The fold is arithmetic. The fillet is an arc-radius constraint in the sketch (`ezpz`, MIT) extruded by the solid kernel (`truck`, Apache-2.0). No new crate.

## What was decided

Lazlo, 2026-12-01: keep the symmetric-with-kappa model (about 48.3 kN), use the 5 mm fillet instead of the sharp sketch, and use 365 MPa as the flow stress. The 65.1 kN average-flow load and the 35.2 kN 1983 load are bounds, not the plateau. The frozen Stage 6 margins are not involved: this path does not run the calibration cars. Accent 7504 is not read here, and Rio 7751 is not read here.
