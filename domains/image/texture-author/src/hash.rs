//! Deterministic FNV-1a hashing and CRC32 / Adler32 helpers backed by `foundation::hash`.

pub use foundation::hash::{adler32, crc32, fnv1a64};
