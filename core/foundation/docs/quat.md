# Quat / DQuat

Hamilton quaternions (`w, x, y, z`) in `f32` and `f64`: `from_axis_angle`, `from_euler_xyz`, `to_euler_xyz`, `to_least_euler_xyz` (the way with less turning), `from_mat3`, `to_mat3`, `to_mat4`, `slerp` (shortest arc), `rotate_vec`, conjugate, and inverse.

Reference tests: `tests/quat.rs`.
