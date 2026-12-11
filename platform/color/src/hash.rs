//! Standard-library-only FIPS 180-4 SHA-256 helper backed by `foundation::sha256`.

pub use foundation::sha256::{sha256 as sha256_bytes, sha256_hex};
