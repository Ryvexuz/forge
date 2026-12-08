//! Small vector and matrix types, delegated to `foundation`.
//! Right-handed: +X right, +Y up, the camera looks down -Z in view space. Matrices are row-major and
//! multiply column vectors.

pub use foundation::mat::RowMat4 as Mat4;
pub use foundation::vec::Vec3;
