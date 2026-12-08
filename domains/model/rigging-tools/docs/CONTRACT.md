# Node 3.9 — Rigging Tools Contract

1. Strict `std`-only crate under `projects/forge/groups/model/rigging-tools` (ADR 0004 compliant).
2. `broadsword.toml` budgets parsed fail-closed (`rig39_*` positive finite values and byte caps).
3. Skeletal hierarchy forbids cycles and self-parenting, keeps bind pose transforms invertible, and validates quaternion normalization (`<= 1e-4` rad).
4. Skinning weights preserve exact convex partition of unity (`|sum(w) - 1.0| <= 1e-6`), bounded influence counts, and fail-closed on unnormalized or non-finite inputs without mutating existing buffers.
5. Constraints (`AimAt`, `CopyRotation`, `FloorContact`, `TwoBoneIk`) evaluate deterministically from control targets within angular (`1e-4 rad`) and positional (`1e-4 rest_height`) tolerances.
6. Walk-cycle evaluation enforces periodic `C^1` seam continuity (`<= 1e-4` derivative jump across `t=0`/`t=T`), grounded stance stability (`foot_drift <= 1e-4`), positive swing foot clearance (`>= 0.01`), and rejects static, unweighted, discontinuous, or drifting rigs.
7. `examples/rig_biped.rs --interactive` exits non-zero awaiting a live viewport human session.
