//! Pure `std` SHA-256 implementation (FIPS 180-4) backed by `foundation::sha256`.

pub use foundation::sha256::{Sha256Hasher, sha256, sha256_hex, sha256_reader};
