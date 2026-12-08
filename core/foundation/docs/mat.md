# Mat3, Mat4 / DMat3, DMat4

Column-major 3x3 and 4x4 matrices in `f32` and `f64`. Includes transpose, determinant, inverse (returning `Option<Self>` and `None` for singular matrices), `from_translation`, `from_scale`, `look_at_rh`, `perspective_rh` (`[0, 1]` depth), `transform_point`, and `transform_vec`.

Reference tests: `tests/mat.rs`.
