# Node 3.23 — Matrix Language & Notebook Contract

1. Strict `std`-only crate under `projects/forge/groups/sim/matrix-lang` (ADR 0004 compliant).
2. Dense 2D matrix algebra + partial-pivoting linear solver (`solve`) reject singular or shape-mismatched inputs fail-closed within `solve_tol` (`1e-9`).
3. Radix-2 Cooley-Tukey FFT, Hamming-windowed sinc FIR filter, and 1D convolution match spectral references end to end.
4. Stateful notebook script evaluator executes multi-cell signal-processing workflows, preserving `50 Hz` within `1.5 dB` and attenuating `220 Hz` by `> 20 dB`, and renders valid SVG plots.
