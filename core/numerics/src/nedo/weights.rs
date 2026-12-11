//! Pure-`std` NeDO weight loading, IEEE-754 f16 decode, and SHA-256 verification.

use crate::NumericsError;

pub const NEDO_WIDTH: usize = 96;
pub const NEDO_DEPTH: usize = 1;
pub const NEDO_MATRIX_ELEMS: usize = 115_200;
pub const NEDO_VECS_ELEMS: usize = 1_568;
pub const NEDO_F16_BYTES_LEN: usize = NEDO_MATRIX_ELEMS * 2;
pub const NEDO_F32_BYTES_LEN: usize = NEDO_MATRIX_ELEMS * 4;
pub const NEDO_VECS_BYTES_LEN: usize = NEDO_VECS_ELEMS * 4;

pub const EMBEDDED_F16_BYTES: &[u8] =
    include_bytes!("../../assets/nedo/nedo_2026_12_05_f16.bin");
pub const EMBEDDED_F32_BYTES: &[u8] =
    include_bytes!("../../assets/nedo/nedo_2026_12_05_f32.bin");
pub const EMBEDDED_VECS_BYTES: &[u8] =
    include_bytes!("../../assets/nedo/nedo_2026_12_05_vecs.bin");

pub const SHA256_2026_12_05_F16: &str =
    "04219c0ea4559d1c098a0237053e4678325a8afb328c463952fb0e13d49d5503";
pub const SHA256_2026_12_05_F32: &str =
    "23462c774866ccaff66584130f6e306aecc15d9bf6435c5c58730c0de48cd0ac";
pub const SHA256_2026_12_05_VECS: &str =
    "12fb41c172a0276d26bb028f14740e85f958229b64928d7c224cbac590ced458";

// Matrix element offsets inside `matrices` (115,200 elements).
pub(crate) const OFF_W1: usize = 0; // [9 -> 96] padded [16, 96]
pub(crate) const OFF_W2: usize = 1_536; // [96, 96]
pub(crate) const OFF_WP: usize = 10_752; // [96, 96]
pub(crate) const OFF_W3: usize = 19_968; // [96, 384]
pub(crate) const OFF_W4: usize = 56_832; // [384, 96]
pub(crate) const OFF_WD1: usize = 93_696; // [96, 96]
pub(crate) const OFF_WD2: usize = 102_912; // [96, 3] padded [96, 16]
pub(crate) const OFF_WS1: usize = 104_448; // [96, 96]
pub(crate) const OFF_WS2: usize = 113_664; // [96, 3] padded [96, 16]

// Vector element offsets inside `vecs` (1,568 f32 elements).
pub(crate) const OFF_B1: usize = 0;
pub(crate) const OFF_B2: usize = 96;
pub(crate) const OFF_N1_G: usize = 192;
pub(crate) const OFF_N1_B: usize = 288;
pub(crate) const OFF_BP: usize = 384;
pub(crate) const OFF_N2_G: usize = 480;
pub(crate) const OFF_N2_B: usize = 576;
pub(crate) const OFF_B3: usize = 672;
pub(crate) const OFF_B4: usize = 1_056;
pub(crate) const OFF_OUT_G: usize = 1_152;
pub(crate) const OFF_OUT_B: usize = 1_248;
pub(crate) const OFF_BD1: usize = 1_344;
pub(crate) const OFF_BD2: usize = 1_440;
pub(crate) const OFF_BS1: usize = 1_456;
pub(crate) const OFF_BS2: usize = 1_552;

/// Expected SHA-256 hex digests for NeDO weight blobs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NedoChecksums<'a> {
    pub f16_sha256: Option<&'a str>,
    pub f32_sha256: Option<&'a str>,
    pub vecs_sha256: &'a str,
}

impl<'a> NedoChecksums<'a> {
    pub const fn embedded_2026_12_05() -> Self {
        Self {
            f16_sha256: Some(SHA256_2026_12_05_F16),
            f32_sha256: Some(SHA256_2026_12_05_F32),
            vecs_sha256: SHA256_2026_12_05_VECS,
        }
    }
}

pub use foundation::f16::{f16_to_f32, f32_to_f16};
pub use foundation::sha256::{sha256, sha256_hex};

/// Validated NeDO pretrained weights (`width=96, depth=1, khis=1`).
#[derive(Debug, Clone)]
pub struct NedoWeights {
    pub matrices_f32: Vec<f32>,
    pub matrices_f16_bytes: Vec<u8>,
    pub vecs_f32: Vec<f32>,
    pub f16_sha256: String,
    pub f32_sha256: String,
    pub vecs_sha256: String,
}

impl NedoWeights {
    /// Loads the embedded `2026-12-05` Apache-2.0 NeDO checkpoint without redundant runtime SHA-256 re-hashing.
    ///
    /// Compile-time-constant embedded blobs are verified against `SHA256_2026_12_05_*` in unit tests (`tests/nedo.rs`).
    /// External/disk weights loaded via [`NedoWeights::from_bytes`] continue to run full runtime SHA-256 verification.
    pub fn embedded_2026_12_05() -> Result<Self, NumericsError> {
        Self::from_bytes_inner(
            Some(EMBEDDED_F16_BYTES),
            Some(EMBEDDED_F32_BYTES),
            EMBEDDED_VECS_BYTES,
            Some(NedoChecksums::embedded_2026_12_05()),
            false,
        )
    }

    /// Loads NeDO weights from raw binary slices, validating byte sizes, finiteness, and SHA-256 digests.
    ///
    /// At least one of `f16_bytes` or `f32_bytes` must be provided; if `f32_bytes` is omitted,
    /// `matrices_f32` is decoded from `f16_bytes`, and if `f16_bytes` is omitted, `matrices_f16_bytes`
    /// is encoded from `f32_bytes`.
    pub fn from_bytes(
        f16_bytes: Option<&[u8]>,
        f32_bytes: Option<&[u8]>,
        vecs_bytes: &[u8],
        expected: Option<NedoChecksums<'_>>,
    ) -> Result<Self, NumericsError> {
        Self::from_bytes_inner(f16_bytes, f32_bytes, vecs_bytes, expected, true)
    }

    fn from_bytes_inner(
        f16_bytes: Option<&[u8]>,
        f32_bytes: Option<&[u8]>,
        vecs_bytes: &[u8],
        expected: Option<NedoChecksums<'_>>,
        verify_sha256: bool,
    ) -> Result<Self, NumericsError> {
        if vecs_bytes.len() != NEDO_VECS_BYTES_LEN {
            return Err(NumericsError::InvalidInput("invalid NeDO vecs.bin byte length"));
        }
        let vecs_sha = if verify_sha256 {
            let digest = sha256_hex(vecs_bytes);
            if let Some(exp) = expected {
                if !digest.eq_ignore_ascii_case(exp.vecs_sha256) {
                    return Err(NumericsError::InvalidInput("NeDO vecs.bin SHA-256 mismatch"));
                }
            }
            digest
        } else {
            expected
                .map(|exp| exp.vecs_sha256.to_string())
                .unwrap_or_default()
        };
        let mut vecs_f32 = Vec::with_capacity(NEDO_VECS_ELEMS);
        for c in vecs_bytes.chunks_exact(4) {
            let v = f32::from_le_bytes([c[0], c[1], c[2], c[3]]);
            if !v.is_finite() {
                return Err(NumericsError::InvalidInput("non-finite value in NeDO vecs.bin"));
            }
            vecs_f32.push(v);
        }

        let matrices_f16_bytes = match f16_bytes {
            Some(b) => {
                if b.len() != NEDO_F16_BYTES_LEN {
                    return Err(NumericsError::InvalidInput("invalid NeDO f16.bin byte length"));
                }
                if verify_sha256 {
                    let digest = sha256_hex(b);
                    if let Some(exp) = expected {
                        if let Some(exp_f16) = exp.f16_sha256 {
                            if !digest.eq_ignore_ascii_case(exp_f16) {
                                return Err(NumericsError::InvalidInput("NeDO f16.bin SHA-256 mismatch"));
                            }
                        }
                    }
                }
                b.to_vec()
            }
            None => {
                let Some(f32_raw) = f32_bytes else {
                    return Err(NumericsError::InvalidInput(
                        "either f16.bin or f32.bin must be provided",
                    ));
                };
                if f32_raw.len() != NEDO_F32_BYTES_LEN {
                    return Err(NumericsError::InvalidInput("invalid NeDO f32.bin byte length"));
                }
                let mut out = Vec::with_capacity(NEDO_F16_BYTES_LEN);
                for c in f32_raw.chunks_exact(4) {
                    let v = f32::from_le_bytes([c[0], c[1], c[2], c[3]]);
                    out.extend_from_slice(&f32_to_f16(v).to_le_bytes());
                }
                out
            }
        };

        let matrices_f32 = match f32_bytes {
            Some(b) => {
                if b.len() != NEDO_F32_BYTES_LEN {
                    return Err(NumericsError::InvalidInput("invalid NeDO f32.bin byte length"));
                }
                if verify_sha256 {
                    let digest = sha256_hex(b);
                    if let Some(exp) = expected {
                        if let Some(exp_f32) = exp.f32_sha256 {
                            if !digest.eq_ignore_ascii_case(exp_f32) {
                                return Err(NumericsError::InvalidInput("NeDO f32.bin SHA-256 mismatch"));
                            }
                        }
                    }
                }
                let mut out = Vec::with_capacity(NEDO_MATRIX_ELEMS);
                for c in b.chunks_exact(4) {
                    let v = f32::from_le_bytes([c[0], c[1], c[2], c[3]]);
                    if !v.is_finite() {
                        return Err(NumericsError::InvalidInput("non-finite value in NeDO f32.bin"));
                    }
                    out.push(v);
                }
                out
            }
            None => {
                let mut out = Vec::with_capacity(NEDO_MATRIX_ELEMS);
                for c in matrices_f16_bytes.chunks_exact(2) {
                    let v = f16_to_f32(u16::from_le_bytes([c[0], c[1]]));
                    if !v.is_finite() {
                        return Err(NumericsError::InvalidInput("non-finite value in NeDO f16.bin"));
                    }
                    out.push(v);
                }
                out
            }
        };

        // Ensure f16 blob has no non-finite values even when f32 was also passed
        for c in matrices_f16_bytes.chunks_exact(2) {
            let v = f16_to_f32(u16::from_le_bytes([c[0], c[1]]));
            if !v.is_finite() {
                return Err(NumericsError::InvalidInput("non-finite value in NeDO f16.bin"));
            }
        }

        let f16_sha256 = if verify_sha256 {
            sha256_hex(&matrices_f16_bytes)
        } else {
            expected
                .and_then(|exp| exp.f16_sha256)
                .unwrap_or_default()
                .to_string()
        };
        let f32_sha256 = if verify_sha256 {
            match f32_bytes {
                Some(b) => sha256_hex(b),
                None => {
                    let mut raw = Vec::with_capacity(NEDO_F32_BYTES_LEN);
                    for v in &matrices_f32 {
                        raw.extend_from_slice(&v.to_le_bytes());
                    }
                    sha256_hex(&raw)
                }
            }
        } else {
            expected
                .and_then(|exp| exp.f32_sha256)
                .unwrap_or_default()
                .to_string()
        };

        Ok(Self {
            matrices_f32,
            matrices_f16_bytes,
            vecs_f32,
            f16_sha256,
            f32_sha256,
            vecs_sha256: vecs_sha,
        })
    }
}
