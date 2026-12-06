# Node 3.1 Fixture & Reference Provenance

All fixtures and reference calculations in `tests/fixtures/` are original derivations authored for Node 3.1 under strict Rust `std`-only verification, without copying external engine code or test suites.

## Mathematical & Physical Derivations

- **Convex Geometry (`convex.ref`)**:
  - Rotated boxes use exact rational unit quaternions from Pythagorean quadruples (e.g., `q = (0.8, 0, 0, 0.6) = (4/5, 0, 0, 3/5)`, giving exact rotation matrix entries `cos = 7/25 = 0.28`, `sin = 24/25 = 0.96`).
  - Separated distances (`2.0`, `5.0`, `1.76`, `5e-13`, `2e-11`) and overlapping depths (`0.25`, `0.125`, `0.14`, `0.5`) are derived via exact rational Separating Axis Theorem (SAT) projections in `tests/support/reference.rs`.
  - Algorithm background: Gilbert-Johnson-Keerthi (1988) and Van den Bergen EPA (2001); no external test data copied.

- **Analytic Dynamics (`dynamics.ref`)**:
  - `free_fall`: Semi-implicit Euler closed form `v_k = v_0 + k*g*dt`, `y_k = y_0 + k*v_0*dt + 0.5*g*dt^2*k*(k+1)`. For `y_0 = 10`, `g = -9.81`, `dt = 1/120`, `k = 120`: `v_120 = -9.81 m/s`, `y_120 = 10 - 9.81 * 121 / 240 = 5.054125 m`.
  - `zero_g_momentum`: Elastic 1D two-body collision conserving `P = m_a*v_a + m_b*v_b = 2*3 + 1*(-1.5) = 4.5 kg*m/s`; with `e = 1`, `v_a' = ((m_a - m_b)*v_a + 2*m_b*v_b)/(m_a + m_b) = 0.0 m/s`, `v_b' = 4.5 m/s`.
  - `restitution_1d_bounce`: Rigid plane impact (`m = 1`, `v_in = -4`, `e = 0.5`): `v_out = -e*v_in = +2.0 m/s`, `lambda_n = m*(v_out - v_in) = 6.0 N*s >= 0`.
  - `coulomb_friction_slide`: Sliding on plane (`m = 1`, `g = -10`, `mu = 0.5`, `v_0 = 5.0`): `N = 10 N`, max tangential force `mu*N = 5 N`, deceleration `a_x = -5.0 m/s^2`, after `60 * (1/120) = 0.5 s`: `v_x = 2.5 m/s`.
  - `static_distance_joint` & `hinge_static_and_driven`: Hanging vertical static equilibria (`g` aligned with rod/arm) plus off-axis impulse torque driving hinge rotation around `(0, 0, 1)`.

## Fixture Integrity Manifest (`schema = 1`)

| File | Provenance ID | Schema | Cases | Bytes | SHA-256 |
| --- | --- | --- | --- | --- | --- |
| `broadphase.cases` | `n31-broadphase-cases-v1` | `1` | `6` | `1544` | `181e6ae96d7ff4a48ed13fb2e8773f7111ec057b5a1a76d39c1c035cbc63306a` |
| `convex.ref` | `n31-convex-ref-v1` | `1` | `14` | `3899` | `bbfdf0d29262f0ca0e29ea040c56d306674d551957ee993ccd3f09e832703dff` |
| `driven.inputs` | `n31-driven-inputs-v1` | `1` | `4` | `515` | `2de2d412d7017b9d07eff6ab0af4d9dee4f434086a58758de9d1dde33fb6fde6` |
| `driven.scene` | `n31-driven-scene-v1` | `1` | `3` | `1429` | `dd3bd1c9292f11fbcab8478cccaf2ea47492c13fe00da09b7f7321703aad42e6` |
| `dynamics.ref` | `n31-dynamics-ref-v1` | `1` | `6` | `1859` | `42ec12e2ee4dd023eb51765ea1dac3694dbbcadc5d806357d6190930f87a2f9d` |
| `invalid.cases` | `n31-invalid-cases-v1` | `1` | `13` | `1471` | `73a7274c67a7c5aa3005af94dee53baa16a408e60252200e78cf59295f1d0e25` |
| `rest.trace` | `n31-rest-trace-v1` | `1` | `4` | `896` | `7fe3e4b51acbe4bbecaee557122592a29d5931a96b97199a9fc8ad0e47afdae4` |
| `stack1000.scene` | `n31-stack1000-v1` | `1` | `1` | `337` | `9e23564e0f21c0512c36278aea3e19790ee2ceb35fcecdb414f387b54e1c432b` |
