//! Table-driven CRC-32 (IEEE) and CRC-32C (Castagnoli) with streaming and GF(2) combine.
//!
//! Pure standard-library, platform-independent implementation with no `unsafe` code,
//! no SIMD, and no intrinsics, producing identical output on Linux and Windows.

/// CRC-32 polynomial variant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Crc32Kind {
    /// IEEE 802.3 CRC-32 (reflected polynomial `0xEDB8_8320`).
    Ieee,
    /// Castagnoli CRC-32C (reflected polynomial `0x82F6_3B78`).
    Castagnoli,
}

impl Crc32Kind {
    /// Returns the reflected 32-bit generator polynomial for this variant.
    const fn polynomial(self) -> u32 {
        match self {
            Self::Ieee => IEEE_POLY,
            Self::Castagnoli => CASTAGNOLI_POLY,
        }
    }
}

/// Reflected polynomial for IEEE 802.3 CRC-32.
const IEEE_POLY: u32 = 0xEDB8_8320;

/// Reflected polynomial for Castagnoli CRC-32C.
const CASTAGNOLI_POLY: u32 = 0x82F6_3B78;

/// Initial register state and final XOR mask shared by both variants.
const INIT: u32 = 0xFFFF_FFFF;
const XOROUT: u32 = 0xFFFF_FFFF;

/// Builds the 256-entry reflected lookup table for `poly` at compile time.
const fn build_table(poly: u32) -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0;
        while bit < 8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ poly;
            } else {
                crc >>= 1;
            }
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
}

/// Precomputed IEEE 802.3 CRC-32 lookup table.
const IEEE_TABLE: [u32; 256] = build_table(IEEE_POLY);

/// Precomputed Castagnoli CRC-32C lookup table.
const CASTAGNOLI_TABLE: [u32; 256] = build_table(CASTAGNOLI_POLY);

/// Returns a static reference to the lookup table for `kind`.
const fn table_ref(kind: Crc32Kind) -> &'static [u32; 256] {
    match kind {
        Crc32Kind::Ieee => &IEEE_TABLE,
        Crc32Kind::Castagnoli => &CASTAGNOLI_TABLE,
    }
}

/// Returns the 256-entry lookup table for `kind`, computed at compile time.
#[must_use]
pub const fn table(kind: Crc32Kind) -> [u32; 256] {
    match kind {
        Crc32Kind::Ieee => IEEE_TABLE,
        Crc32Kind::Castagnoli => CASTAGNOLI_TABLE,
    }
}

/// Streaming CRC-32 / CRC-32C hasher.
#[derive(Debug, Clone)]
pub struct Crc32 {
    kind: Crc32Kind,
    state: u32,
}

impl Crc32 {
    /// Creates a new hasher initialized for `kind`.
    #[must_use]
    pub fn new(kind: Crc32Kind) -> Self {
        Self { kind, state: INIT }
    }

    /// Feeds `bytes` into the running CRC state.
    pub fn update(&mut self, bytes: &[u8]) {
        let lookup = table_ref(self.kind);
        let mut crc = self.state;
        for &byte in bytes {
            let idx = ((crc ^ u32::from(byte)) & 0xFF) as usize;
            crc = (crc >> 8) ^ lookup[idx];
        }
        self.state = crc;
    }

    /// Returns the finalized checksum without consuming or modifying the hasher.
    ///
    /// Calling `finalize` multiple times returns the same value, and additional
    /// calls to [`Self::update`] continue from the same state as if `finalize`
    /// had not been called.
    #[must_use]
    pub fn finalize(&self) -> u32 {
        self.state ^ XOROUT
    }

    /// Resets the hasher back to its fresh initial state for the same [`Crc32Kind`].
    pub fn reset(&mut self) {
        self.state = INIT;
    }
}

/// Computes the one-shot CRC-32 checksum of `bytes` using `kind`.
#[must_use]
pub fn checksum(kind: Crc32Kind, bytes: &[u8]) -> u32 {
    let mut hasher = Crc32::new(kind);
    hasher.update(bytes);
    hasher.finalize()
}

/// Returns `true` if the checksum of `bytes` under `kind` equals `expected`.
#[must_use]
pub fn verify(kind: Crc32Kind, bytes: &[u8], expected: u32) -> bool {
    checksum(kind, bytes) == expected
}

/// Multiplies a 32x32 GF(2) matrix by a 32-bit vector.
fn gf2_matrix_times(mat: &[u32; 32], mut vec: u32) -> u32 {
    let mut sum = 0u32;
    let mut idx = 0usize;
    while vec != 0 {
        if (vec & 1) != 0 {
            sum ^= mat[idx];
        }
        vec >>= 1;
        idx += 1;
    }
    sum
}

/// Squares a 32x32 GF(2) matrix, storing the result in `square`.
fn gf2_matrix_square(square: &mut [u32; 32], mat: &[u32; 32]) {
    for (dst, &src) in square.iter_mut().zip(mat.iter()) {
        *dst = gf2_matrix_times(mat, src);
    }
}

/// Combines two CRC-32 checksums into the checksum of their concatenation.
///
/// Given `crc_a = checksum(kind, A)`, `crc_b = checksum(kind, B)`, and
/// `len_b = B.len() as u64`, returns `checksum(kind, A || B)` using zlib-style
/// GF(2) matrix exponentiation in `O(log len_b)` time.
///
/// When `len_b == 0`, returns `crc_a` without panicking.
#[must_use]
pub fn combine(kind: Crc32Kind, crc_a: u32, crc_b: u32, len_b: u64) -> u32 {
    if len_b == 0 {
        return crc_a;
    }

    let mut even = [0u32; 32];
    let mut odd = [0u32; 32];

    // Put operator for one zero bit in `odd`.
    odd[0] = kind.polynomial();
    let mut row = 1u32;
    for slot in &mut odd[1..] {
        *slot = row;
        row <<= 1;
    }

    // Operator for two zero bits in `even`, then four zero bits in `odd`.
    gf2_matrix_square(&mut even, &odd);
    gf2_matrix_square(&mut odd, &even);

    // Apply `len_b` zero bytes to `crc_a`, doubling the zero-byte run per step.
    let mut crc1 = crc_a;
    let mut len = len_b;
    loop {
        gf2_matrix_square(&mut even, &odd);
        if (len & 1) != 0 {
            crc1 = gf2_matrix_times(&even, crc1);
        }
        len >>= 1;
        if len == 0 {
            break;
        }

        gf2_matrix_square(&mut odd, &even);
        if (len & 1) != 0 {
            crc1 = gf2_matrix_times(&odd, crc1);
        }
        len >>= 1;
        if len == 0 {
            break;
        }
    }

    crc1 ^ crc_b
}
