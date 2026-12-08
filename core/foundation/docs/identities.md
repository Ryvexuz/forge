# Identity Fuzz Tests

`tests/identities.rs` runs 100,000 seeded cases each for `f32` and `f64`, verifying:
- `q.inverse().rotate_vec(q.rotate_vec(v)) == v`
- `q.rotate_vec(v) == q.to_mat3() * v`
- `m * m.inverse() == IDENTITY` for both 3x3 and 4x4 matrices
- `t.try_compose(t.try_inverse()) == IDENTITY` for `Transform` and `DTransform`
