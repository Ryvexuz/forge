# Transform / DTransform

TRS (`translation`, `rotation`, `scale`) transforms in `f32` and `f64`. Supports `try_compose`, `try_inverse`, `to_mat4`, and `from_mat4`, explicitly rejecting zero scale, invalid bottom row, non-finite inputs, and shear (`TransformError::ShearDetected`).

Reference tests: `tests/transform.rs`.
