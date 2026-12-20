//! FastCDC content-defined chunking with level-2 normalized chunking.
//!
//! Uses a compile-time SplitMix64-generated 256-entry Gear rolling hash table
//! (`GEAR`) for platform-independent deterministic chunk boundaries, and
//! FNV-1a 64 for per-chunk content fingerprints.

use std::fmt;

use foundation::hash::{FNV1A64_OFFSET, FNV1A64_PRIME, fnv1a64};

/// Minimum allowed `min` chunk size in bytes (64 B, matching the 64-byte Gear window).
pub const MIN_CHUNK_SIZE: u32 = 64;

/// Maximum allowed `max` chunk size in bytes (64 MiB).
pub const MAX_CHUNK_SIZE: u32 = 64 * 1024 * 1024;

/// Default minimum chunk size (2 KiB).
pub const DEFAULT_MIN_SIZE: u32 = 2 * 1024;

/// Default target average chunk size (8 KiB).
pub const DEFAULT_AVG_SIZE: u32 = 8 * 1024;

/// Default maximum chunk size (64 KiB).
pub const DEFAULT_MAX_SIZE: u32 = 64 * 1024;

/// Fixed SplitMix64 seed (fractional bits of pi) used to generate [`GEAR`].
const GEAR_SEED: u64 = 0x243f_6a88_85a3_08d3;

/// Level-2 normalized chunking bit shift delta (`log2(avg) +/- 2`).
const NORMALIZATION_LEVEL: u32 = 2;

/// One step of Sebastiano Vigna's SplitMix64 generator.
const fn splitmix64_step(state: u64) -> (u64, u64) {
    let next_state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = next_state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    (next_state, z ^ (z >> 31))
}

/// Generates the 256-entry Gear lookup table at compile time from a fixed seed.
const fn build_gear_table(seed: u64) -> [u64; 256] {
    let mut table = [0_u64; 256];
    let mut state = seed;
    let mut i = 0;
    while i < 256 {
        let (next_state, val) = splitmix64_step(state);
        state = next_state;
        table[i] = val;
        i += 1;
    }
    table
}

/// Compile-time SplitMix64-generated 256-entry Gear hash table, identical across all platforms.
pub static GEAR: [u64; 256] = build_gear_table(GEAR_SEED);

/// Errors returned by FastCDC parameter validation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CdcError {
    /// Parameters violated `64 <= min < avg < max <= 64 MiB` or `avg` is not a power of two.
    InvalidParams,
}

impl fmt::Display for CdcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidParams => write!(
                f,
                "invalid CDC parameters: require {MIN_CHUNK_SIZE} <= min < avg < max <= {MAX_CHUNK_SIZE} and power-of-two avg"
            ),
        }
    }
}

impl std::error::Error for CdcError {}

/// Validated FastCDC chunking parameters.
///
/// Guarantees `64 <= min < avg < max <= 64 MiB` and `avg.is_power_of_two()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CdcParams {
    min: u32,
    avg: u32,
    max: u32,
}

impl Default for CdcParams {
    fn default() -> Self {
        Self {
            min: DEFAULT_MIN_SIZE,
            avg: DEFAULT_AVG_SIZE,
            max: DEFAULT_MAX_SIZE,
        }
    }
}

impl CdcParams {
    /// Validates and constructs FastCDC parameters.
    ///
    /// Requires `64 <= min < avg < max <= 64 MiB` and `avg` to be a power of two.
    pub const fn new(min: u32, avg: u32, max: u32) -> Result<Self, CdcError> {
        if min < MIN_CHUNK_SIZE
            || min >= avg
            || avg >= max
            || max > MAX_CHUNK_SIZE
            || !avg.is_power_of_two()
        {
            return Err(CdcError::InvalidParams);
        }
        Ok(Self { min, avg, max })
    }

    /// Minimum chunk size in bytes.
    #[inline]
    #[must_use]
    pub const fn min(&self) -> u32 {
        self.min
    }

    /// Target average chunk size in bytes (always a power of two).
    #[inline]
    #[must_use]
    pub const fn avg(&self) -> u32 {
        self.avg
    }

    /// Maximum chunk size in bytes.
    #[inline]
    #[must_use]
    pub const fn max(&self) -> u32 {
        self.max
    }

    /// Strict mask (`log2(avg) + 2` top bits) applied before `avg`.
    #[inline]
    #[must_use]
    pub const fn mask_s(&self) -> u64 {
        let bits = self.avg.trailing_zeros() + NORMALIZATION_LEVEL;
        !0_u64 << (64 - bits)
    }

    /// Lenient mask (`log2(avg) - 2` top bits) applied at and after `avg`.
    #[inline]
    #[must_use]
    pub const fn mask_l(&self) -> u64 {
        let bits = self.avg.trailing_zeros() - NORMALIZATION_LEVEL;
        !0_u64 << (64 - bits)
    }
}

/// A single content-defined chunk produced over an input byte stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Chunk {
    /// Byte offset of the chunk start in the input stream.
    pub offset: u64,
    /// Length of the chunk in bytes (`1..=params.max()`).
    pub len: u32,
    /// 64-bit FNV-1a hash of the chunk bytes.
    pub fingerprint: u64,
}

/// Chunks an entire byte slice according to `params` using FastCDC (normalized level 2).
///
/// Returns an empty `Vec` for empty input. For any non-empty input, the returned chunks
/// contiguously tile `data` with no gaps or overlaps, and every chunk except possibly the
/// last satisfies `params.min() <= chunk.len <= params.max()`.
#[must_use]
pub fn chunk_slice(data: &[u8], params: CdcParams) -> Vec<Chunk> {
    if data.is_empty() {
        return Vec::new();
    }

    let min = params.min as usize;
    let avg = params.avg as usize;
    let max = params.max as usize;
    let mask_s = params.mask_s();
    let mask_l = params.mask_l();

    let mut chunks = Vec::with_capacity(data.len() / avg + 1);
    let mut offset = 0_usize;

    while offset < data.len() {
        let remaining = &data[offset..];
        let rem_len = remaining.len();

        let cut_len = if rem_len <= min {
            rem_len
        } else {
            let limit = rem_len.min(max);
            // Because Gear shifts left by 1 bit per byte modulo 2^64 and min >= 64,
            // the rolling hash at index (min - 1) depends solely on the 64 bytes
            // in remaining[min - 64 .. min].
            let mut fp = 0_u64;
            for &b in &remaining[min - 64..min] {
                fp = (fp << 1).wrapping_add(GEAR[usize::from(b)]);
            }

            if (fp & mask_s) == 0 {
                min
            } else {
                let mut found = limit;
                // Check strict mask for lengths in (min + 1)..min(avg, limit),
                // corresponding to 0-based byte indices min..(min(avg, limit) - 1).
                let s_idx_end = avg.min(limit) - 1;
                let mut cut_in_s = false;
                for (delta, &b) in remaining[min..s_idx_end].iter().enumerate() {
                    fp = (fp << 1).wrapping_add(GEAR[usize::from(b)]);
                    if (fp & mask_s) == 0 {
                        found = min + delta + 1;
                        cut_in_s = true;
                        break;
                    }
                }

                // Check lenient mask for lengths in avg..limit,
                // corresponding to 0-based byte indices (avg - 1)..(limit - 1).
                if !cut_in_s && limit > avg {
                    let l_idx_start = avg - 1;
                    let l_idx_end = limit - 1;
                    for (delta, &b) in remaining[l_idx_start..l_idx_end].iter().enumerate() {
                        fp = (fp << 1).wrapping_add(GEAR[usize::from(b)]);
                        if (fp & mask_l) == 0 {
                            found = l_idx_start + delta + 1;
                            break;
                        }
                    }
                }

                found
            }
        };

        let fingerprint = fnv1a64(&remaining[..cut_len]);
        chunks.push(Chunk {
            offset: offset as u64,
            len: cut_len as u32,
            fingerprint,
        });
        offset += cut_len;
    }

    chunks
}

/// Streaming FastCDC chunker producing byte-for-byte identical chunks to [`chunk_slice`]
/// regardless of how the input is partitioned across [`push`](Self::push) calls.
#[derive(Debug, Clone)]
pub struct Chunker {
    params: CdcParams,
    mask_s: u64,
    mask_l: u64,
    fp: u64,
    fnv: u64,
    chunk_start: u64,
    chunk_len: u32,
}

impl Chunker {
    /// Creates a new streaming chunker with validated `params`.
    #[must_use]
    pub const fn new(params: CdcParams) -> Self {
        Self {
            params,
            mask_s: params.mask_s(),
            mask_l: params.mask_l(),
            fp: 0,
            fnv: FNV1A64_OFFSET,
            chunk_start: 0,
            chunk_len: 0,
        }
    }

    /// Returns the chunker's parameters.
    #[inline]
    #[must_use]
    pub const fn params(&self) -> CdcParams {
        self.params
    }

    /// Feeds `bytes` into the chunker and returns any completed chunks.
    pub fn push(&mut self, bytes: &[u8]) -> Vec<Chunk> {
        let mut chunks = Vec::new();
        let min = self.params.min;
        let avg = self.params.avg;
        let max = self.params.max;
        let mask_s = self.mask_s;
        let mask_l = self.mask_l;

        for &b in bytes {
            self.fnv ^= u64::from(b);
            self.fnv = self.fnv.wrapping_mul(FNV1A64_PRIME);
            self.fp = (self.fp << 1).wrapping_add(GEAR[usize::from(b)]);
            self.chunk_len += 1;

            let should_cut = if self.chunk_len == max {
                true
            } else if self.chunk_len >= min {
                let mask = if self.chunk_len < avg { mask_s } else { mask_l };
                (self.fp & mask) == 0
            } else {
                false
            };

            if should_cut {
                chunks.push(Chunk {
                    offset: self.chunk_start,
                    len: self.chunk_len,
                    fingerprint: self.fnv,
                });
                self.chunk_start = self.chunk_start.wrapping_add(u64::from(self.chunk_len));
                self.chunk_len = 0;
                self.fp = 0;
                self.fnv = FNV1A64_OFFSET;
            }
        }

        chunks
    }

    /// Flushes any trailing buffered bytes as a final chunk, or returns `None` if no
    /// bytes remain since the last cut (or if no bytes were pushed).
    #[must_use]
    pub fn finish(self) -> Option<Chunk> {
        if self.chunk_len == 0 {
            None
        } else {
            Some(Chunk {
                offset: self.chunk_start,
                len: self.chunk_len,
                fingerprint: self.fnv,
            })
        }
    }
}
