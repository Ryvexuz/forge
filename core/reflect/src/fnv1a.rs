//! FNV-1a 32-bit and 64-bit non-cryptographic hashing with streaming hashers.
//!
//! Pure standard-library, byte-oriented, endian-independent implementation with
//! wrapping arithmetic and no `unsafe` code, producing identical output across
//! Linux and Windows.

use std::error::Error;
use std::fmt;
use std::hash::Hasher;

/// 32-bit FNV-1a offset basis.
pub const FNV32_OFFSET: u32 = 0x811C_9DC5;

/// 32-bit FNV-1a prime.
pub const FNV32_PRIME: u32 = 0x0100_0193;

/// 64-bit FNV-1a offset basis.
pub const FNV64_OFFSET: u64 = 0xCBF2_9CE4_8422_2325;

/// 64-bit FNV-1a prime.
pub const FNV64_PRIME: u64 = 0x0100_0000_01B3;

/// Validation errors returned by fallible FNV-1a helper functions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FnvError {
    /// A zero modulus was passed to [`fnv1a_64_lazy_mod`].
    ZeroModulus,
    /// A fold bit width outside `1..=31` was passed to [`xor_fold_32_to_bits`].
    BadFoldBits,
}

impl fmt::Display for FnvError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ZeroModulus => f.write_str("FNV lazy-mod modulus must be non-zero"),
            Self::BadFoldBits => f.write_str("FNV XOR-fold bit width must be in 1..=31"),
        }
    }
}

impl Error for FnvError {}

/// Streaming 32-bit FNV-1a hasher.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fnv1a32 {
    state: u32,
}

impl Default for Fnv1a32 {
    fn default() -> Self {
        Self::new()
    }
}

impl Fnv1a32 {
    /// Creates a new 32-bit FNV-1a hasher initialized to [`FNV32_OFFSET`].
    #[must_use]
    pub const fn new() -> Self {
        Self {
            state: FNV32_OFFSET,
        }
    }

    /// Feeds `bytes` into the running 32-bit FNV-1a state.
    pub fn update(&mut self, bytes: &[u8]) {
        let mut h = self.state;
        for &byte in bytes {
            h ^= u32::from(byte);
            h = h.wrapping_mul(FNV32_PRIME);
        }
        self.state = h;
    }

    /// Returns the current 32-bit FNV-1a hash without modifying the hasher.
    #[must_use]
    pub const fn finish32(&self) -> u32 {
        self.state
    }
}

/// Streaming 64-bit FNV-1a hasher.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fnv1a64 {
    state: u64,
}

impl Default for Fnv1a64 {
    fn default() -> Self {
        Self::new()
    }
}

impl Fnv1a64 {
    /// Creates a new 64-bit FNV-1a hasher initialized to [`FNV64_OFFSET`].
    #[must_use]
    pub const fn new() -> Self {
        Self {
            state: FNV64_OFFSET,
        }
    }

    /// Feeds `bytes` into the running 64-bit FNV-1a state.
    pub fn update(&mut self, bytes: &[u8]) {
        let mut h = self.state;
        for &byte in bytes {
            h ^= u64::from(byte);
            h = h.wrapping_mul(FNV64_PRIME);
        }
        self.state = h;
    }

    /// Returns the current 64-bit FNV-1a hash without modifying the hasher.
    #[must_use]
    pub const fn finish64(&self) -> u64 {
        self.state
    }
}

impl Hasher for Fnv1a64 {
    fn finish(&self) -> u64 {
        self.finish64()
    }

    fn write(&mut self, bytes: &[u8]) {
        self.update(bytes);
    }
}

/// Computes the one-shot 32-bit FNV-1a hash of `bytes`.
#[must_use]
pub fn fnv1a_32(bytes: &[u8]) -> u32 {
    let mut hasher = Fnv1a32::new();
    hasher.update(bytes);
    hasher.finish32()
}

/// Computes the one-shot 64-bit FNV-1a hash of `bytes`.
#[must_use]
pub fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hasher = Fnv1a64::new();
    hasher.update(bytes);
    hasher.finish64()
}

/// Computes the 64-bit FNV-1a hash of `bytes` mapped into `0..modulus` via `%`.
///
/// # Errors
///
/// Returns [`FnvError::ZeroModulus`] when `modulus == 0`.
pub fn fnv1a_64_lazy_mod(bytes: &[u8], modulus: u64) -> Result<u64, FnvError> {
    if modulus == 0 {
        return Err(FnvError::ZeroModulus);
    }
    Ok(fnv1a_64(bytes) % modulus)
}

/// XOR-folds a 32-bit hash down to `bits` low bits (`1..=31`).
///
/// For `bits` in `16..=31`, this is equivalent to `((h >> bits) ^ h) & ((1 << bits) - 1)`.
/// For `bits` in `1..=15`, higher `bits`-wide chunks are iteratively XOR-folded
/// so every input bit contributes to the result.
///
/// # Errors
///
/// Returns [`FnvError::BadFoldBits`] when `bits` is outside `1..=31`.
pub const fn xor_fold_32_to_bits(h: u32, bits: u32) -> Result<u32, FnvError> {
    if bits == 0 || bits > 31 {
        return Err(FnvError::BadFoldBits);
    }
    let mask = (1u32 << bits) - 1;
    let mut value = h;
    while value > mask {
        value = (value & mask) ^ (value >> bits);
    }
    Ok(value)
}
