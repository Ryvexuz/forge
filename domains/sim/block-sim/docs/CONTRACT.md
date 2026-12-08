# Node 3.22 — Block-Diagram Simulation Contract

1. Strict `std`-only crate under `projects/forge/groups/sim/block-sim` (ADR 0004 compliant).
2. Inventory parameters (`bsim322_*`) validated strictly (`max_blocks`, positive tolerances).
3. Signal-flow block DAG detects direct combinational algebraic loops fail-closed while allowing state-breaking Integrator/Pid/DcMotor loops.
4. Fixed-step RK4 integrator reproduces analytical ODE solutions within `rk4_tol` (`1e-6`).
5. Closed-loop PID controller holds a DC motor model onto target speed (`<= 0.5%` steady-state error, `<= 10%` overshoot), captured in `Scope`.
6. Deterministic FSM executes guarded transitions without ambiguity.
