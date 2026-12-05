# numerics

Node `2.8` Numerics core for `projects/forge` (`core/numerics`, std-only):

- **Dense linear algebra (`dense`)**: `DMatrix`, `DVector`, LU with partial pivoting (solve, determinant, inverse), Cholesky (SPD solve), Householder QR (least-squares solve), symmetric Jacobi eigensolver.
- **Sparse linear algebra (`sparse`)**: `CsrMatrix`, SpMV, Jacobi-preconditioned Conjugate Gradient (`cg_solve`), `bicgstab_solve`.
- **ODE solvers (`ode`)**: fixed-step `rk4`, adaptive Dormand-Prince `rk45`, implicit `backward_euler` / `trapezoidal` for stiff systems.
- **Nonlinear solvers & optimization (`optimize`)**: 1D Brent's method (`brent_root`), multi-D `newton_raphson`, `levenberg_marquardt` nonlinear least squares.
- **FFT (`fft`)**: radix-2 Cooley-Tukey `fft` / `ifft` over `Complex`.
