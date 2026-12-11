//! Validated zero-copy `rkyv` (0.8 w/ `bytecheck`) + `lz4_flex` binary persistence codec (`bsdc-rkyv-lz4`).

use std::collections::BTreeMap;
use std::marker::PhantomData;

use rkyv::api::high::{HighDeserializer, HighSerializer, HighValidator};
use rkyv::bytecheck::CheckBytes;
use rkyv::rancor::Error as RkyvError;
use rkyv::ser::allocator::ArenaHandle;
use rkyv::util::AlignedVec;
use rkyv::{Archive, Deserialize, Portable, Serialize};

use crate::{AssetDbError, DerivedEntry, DerivedKey, ProvenanceRecord};

/// 8-byte file/blob magic for `bsdc-rkyv-lz4` envelopes.
pub const BSDC_RKYV_LZ4_MAGIC: &[u8; 8] = b"BSDCRLZ4";
/// Current wire format version.
pub const BSDC_RKYV_LZ4_VERSION: u32 = 1;
/// Header size in bytes: `magic (8) + version (4) + flags (4) + uncompressed_len (8)`.
pub const BSDC_RKYV_LZ4_HEADER_LEN: usize = 24;
/// Default upper bound (64 MiB) for decompression-bomb protection.
pub const DEFAULT_MAX_DECOMPRESSED_BYTES: usize = 64 * 1024 * 1024;

/// Owned, 16-byte-aligned buffer whose contents have passed `lz4_flex` bounds checks
/// and full `rkyv::access` (`bytecheck`) structural validation.
pub struct ValidatedRkyvArchive<T> {
    aligned: AlignedVec<16>,
    _marker: PhantomData<T>,
}

impl<T: Archive> ValidatedRkyvArchive<T>
where
    T::Archived: Portable + for<'a> CheckBytes<HighValidator<'a, RkyvError>>,
{
    /// Returns a validated zero-copy reference to the archived root without deserializing.
    pub fn archived(&self) -> Result<&T::Archived, AssetDbError> {
        rkyv::access::<T::Archived, RkyvError>(&self.aligned[..])
            .map_err(|e| AssetDbError::CorruptStore(format!("rkyv bytecheck failed: {e}")))
    }

    /// Materializes an owned `T` from the validated archive.
    pub fn deserialize(&self) -> Result<T, AssetDbError>
    where
        T::Archived: Deserialize<T, HighDeserializer<RkyvError>>,
    {
        let archived = self.archived()?;
        rkyv::deserialize::<T, RkyvError>(archived)
            .map_err(|e| AssetDbError::CorruptStore(format!("rkyv deserialize failed: {e}")))
    }

    /// Uncompressed archived byte length.
    #[inline]
    pub fn uncompressed_len(&self) -> usize {
        self.aligned.len()
    }
}

/// Serializes `value` with `rkyv` and compresses it with `lz4_flex` into a `bsdc-rkyv-lz4` envelope.
pub fn encode_rkyv_lz4<T>(value: &T) -> Result<Vec<u8>, AssetDbError>
where
    T: for<'a> Serialize<HighSerializer<AlignedVec, ArenaHandle<'a>, RkyvError>>,
{
    let raw = rkyv::to_bytes::<RkyvError>(value)
        .map_err(|e| AssetDbError::CorruptStore(format!("rkyv serialize failed: {e}")))?;
    let uncompressed_len = u64::try_from(raw.len())
        .map_err(|_| AssetDbError::CorruptStore("rkyv payload length overflows u64".into()))?;
    let compressed = lz4_flex::block::compress(&raw[..]);

    let mut out = Vec::with_capacity(BSDC_RKYV_LZ4_HEADER_LEN + compressed.len());
    out.extend_from_slice(BSDC_RKYV_LZ4_MAGIC);
    out.extend_from_slice(&BSDC_RKYV_LZ4_VERSION.to_le_bytes());
    out.extend_from_slice(&0_u32.to_le_bytes());
    out.extend_from_slice(&uncompressed_len.to_le_bytes());
    out.extend_from_slice(&compressed);
    Ok(out)
}

/// Decodes and validates a `bsdc-rkyv-lz4` envelope using [`DEFAULT_MAX_DECOMPRESSED_BYTES`].
pub fn decode_rkyv_lz4<T>(bytes: &[u8]) -> Result<ValidatedRkyvArchive<T>, AssetDbError>
where
    T: Archive,
    T::Archived: Portable + for<'a> CheckBytes<HighValidator<'a, RkyvError>>,
{
    decode_rkyv_lz4_with_limit(bytes, DEFAULT_MAX_DECOMPRESSED_BYTES)
}

/// Decodes and validates a `bsdc-rkyv-lz4` envelope, enforcing `max_decompressed_bytes`
/// BEFORE allocating the decompression buffer (zero-panic, zero-UB).
pub fn decode_rkyv_lz4_with_limit<T>(
    bytes: &[u8],
    max_decompressed_bytes: usize,
) -> Result<ValidatedRkyvArchive<T>, AssetDbError>
where
    T: Archive,
    T::Archived: Portable + for<'a> CheckBytes<HighValidator<'a, RkyvError>>,
{
    if bytes.len() < BSDC_RKYV_LZ4_HEADER_LEN {
        return Err(AssetDbError::CorruptStore(format!(
            "truncated bsdc-rkyv-lz4 header: expected >= {BSDC_RKYV_LZ4_HEADER_LEN} bytes, got {}",
            bytes.len()
        )));
    }
    if &bytes[0..8] != BSDC_RKYV_LZ4_MAGIC {
        return Err(AssetDbError::CorruptStore(
            "invalid bsdc-rkyv-lz4 magic bytes".to_string(),
        ));
    }
    let version = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    if version != BSDC_RKYV_LZ4_VERSION {
        return Err(AssetDbError::CorruptStore(format!(
            "unsupported bsdc-rkyv-lz4 version {version}"
        )));
    }
    let flags = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]);
    if flags != 0 {
        return Err(AssetDbError::CorruptStore(format!(
            "unsupported bsdc-rkyv-lz4 flags {flags:#x}"
        )));
    }
    let uncompressed_u64 = u64::from_le_bytes([
        bytes[16], bytes[17], bytes[18], bytes[19], bytes[20], bytes[21], bytes[22], bytes[23],
    ]);
    let uncompressed_len = usize::try_from(uncompressed_u64).map_err(|_| {
        AssetDbError::CorruptStore(format!(
            "bsdc-rkyv-lz4 uncompressed size {uncompressed_u64} exceeds addressable memory"
        ))
    })?;
    if uncompressed_len > max_decompressed_bytes {
        return Err(AssetDbError::CorruptStore(format!(
            "bsdc-rkyv-lz4 uncompressed size {uncompressed_len} exceeds limit {max_decompressed_bytes}"
        )));
    }
    let compressed = &bytes[BSDC_RKYV_LZ4_HEADER_LEN..];
    if uncompressed_len > 0 && compressed.is_empty() {
        return Err(AssetDbError::CorruptStore(
            "truncated bsdc-rkyv-lz4 compressed payload".to_string(),
        ));
    }

    let mut aligned = AlignedVec::<16>::with_capacity(uncompressed_len);
    aligned.resize(uncompressed_len, 0);
    let actual_len = lz4_flex::block::decompress_into(compressed, &mut aligned[..]).map_err(|e| {
        AssetDbError::CorruptStore(format!("lz4_flex decompression failed: {e}"))
    })?;
    if actual_len != uncompressed_len {
        return Err(AssetDbError::CorruptStore(format!(
            "lz4_flex decompressed length mismatch: header {uncompressed_len}, actual {actual_len}"
        )));
    }

    // Validate the decompressed archive with bytecheck before exposing any references.
    rkyv::access::<T::Archived, RkyvError>(&aligned[..])
        .map_err(|e| AssetDbError::CorruptStore(format!("rkyv bytecheck failed: {e}")))?;

    Ok(ValidatedRkyvArchive {
        aligned,
        _marker: PhantomData,
    })
}

/// Safe wrapper for `lz4_flex` size-prepended blocks that enforces `max_decompressed_bytes`
/// BEFORE allocating, preventing OOM bombs from tampered 4-byte LE size headers.
pub fn decompress_lz4_size_prepended_guarded(
    bytes: &[u8],
    max_decompressed_bytes: usize,
) -> Result<Vec<u8>, AssetDbError> {
    if bytes.len() < 4 {
        return Err(AssetDbError::CorruptStore(
            "truncated lz4 size-prepended header".to_string(),
        ));
    }
    let declared = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
    if declared > max_decompressed_bytes {
        return Err(AssetDbError::CorruptStore(format!(
            "lz4 size-prepended header {declared} exceeds limit {max_decompressed_bytes}"
        )));
    }
    let mut out = vec![0_u8; declared];
    let actual = lz4_flex::block::decompress_into(&bytes[4..], &mut out)
        .map_err(|e| AssetDbError::CorruptStore(format!("lz4_flex decompression failed: {e}")))?;
    if actual != declared {
        return Err(AssetDbError::CorruptStore(format!(
            "lz4_flex decompressed length mismatch: header {declared}, actual {actual}"
        )));
    }
    Ok(out)
}

/// Serializable zero-copy snapshot of [`crate::PackedCsrGraph`].
#[derive(Archive, Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct PackedCsrGraphSnapshot {
    pub n: u32,
    pub edge_count: u64,
    pub idx_to_id: Vec<u64>,
    pub fwd_offsets: Vec<u32>,
    pub fwd_edges: Vec<u32>,
    pub rev_offsets: Vec<u32>,
    pub rev_edges: Vec<u32>,
}

/// Serializable zero-copy representation of a [`DerivedEntry`].
#[derive(Archive, Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct DerivedEntrySnapshot {
    pub source_sha256: String,
    pub transform_id: String,
    pub params_sha256: String,
    pub cache_id: String,
    pub artifact_sha256: String,
    pub size_bytes: u64,
    pub creator_tool: String,
    pub creator_version: String,
    pub parent_hashes: Vec<String>,
    pub params: Vec<(String, String)>,
    pub prov_transform_id: String,
    pub timestamp_unix_ms_lo: u64,
    pub timestamp_unix_ms_hi: u64,
}

impl DerivedEntrySnapshot {
    pub fn from_entry(entry: &DerivedEntry) -> Self {
        let ts = entry.provenance.timestamp_unix_ms;
        Self {
            source_sha256: entry.key.source_sha256.clone(),
            transform_id: entry.key.transform_id.clone(),
            params_sha256: entry.key.params_sha256.clone(),
            cache_id: entry.cache_id.clone(),
            artifact_sha256: entry.artifact_sha256.clone(),
            size_bytes: entry.size_bytes,
            creator_tool: entry.provenance.creator_tool.clone(),
            creator_version: entry.provenance.creator_version.clone(),
            parent_hashes: entry.provenance.parent_hashes.clone(),
            params: entry
                .provenance
                .params
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
            prov_transform_id: entry.provenance.transform_id.clone(),
            timestamp_unix_ms_lo: ts as u64,
            timestamp_unix_ms_hi: (ts >> 64) as u64,
        }
    }

    pub fn into_entry(self) -> Result<DerivedEntry, AssetDbError> {
        let key = DerivedKey::new(self.source_sha256, self.transform_id, self.params_sha256)?;
        if key.cache_id() != self.cache_id {
            return Err(AssetDbError::CorruptStore(format!(
                "derived snapshot cache_id mismatch: expected {}, got {}",
                key.cache_id(),
                self.cache_id
            )));
        }
        let mut params = BTreeMap::new();
        for (k, v) in self.params {
            params.insert(k, v);
        }
        let ts = u128::from(self.timestamp_unix_ms_lo) | (u128::from(self.timestamp_unix_ms_hi) << 64);
        Ok(DerivedEntry {
            key,
            cache_id: self.cache_id,
            artifact_sha256: self.artifact_sha256,
            size_bytes: self.size_bytes,
            provenance: ProvenanceRecord {
                creator_tool: self.creator_tool,
                creator_version: self.creator_version,
                parent_hashes: self.parent_hashes,
                params,
                transform_id: self.prov_transform_id,
                timestamp_unix_ms: ts,
            },
        })
    }
}

/// Serializable zero-copy snapshot of [`crate::DerivedCache`] index metadata.
#[derive(Archive, Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct DerivedIndexSnapshot {
    pub entries: Vec<DerivedEntrySnapshot>,
}
