//! Pure apply-plan builders that turn an imported asset-gen artifact into studio-ready data.
//!
//! Each builder takes an [`AssetImportRecord`] plus the artifact bytes (typically read back from
//! [`AssetImportRecord::saved_path`] with [`read_staged_bytes`]) and returns a typed plan without
//! touching `DesktopStudioApp`. Every check fails closed: the target and artifact kind must
//! match, the bytes must fit the size cap, match the recorded length and SHA-256 digest, and
//! parse structurally before a plan is produced.
//!
//! - [`plan_material_texture`] decodes a PNG to RGBA8 for a [`MaterialTextureSlot`].
//! - [`plan_scene_object`] validates GLB or OBJ mesh bytes and pairs them with a
//!   deterministic [`ScenePlacementTransform`].

use std::error::Error;
use std::fmt;
use std::fs;
use std::io::Read;
use std::path::PathBuf;

use agent_api::asset_gen::{AssetGenArtifactKind, sha256_hex};
use desktop_studio::asset_gen::{AssetImportRecord, MAX_SAVED_ARTIFACT_BYTES, StudioImportTarget};
use foundation::json::{JsonValue, parse_json};
use mediaio::limits::DecodeLimits;
use mediaio::png::{DecodedPng, PngColorType, PngError, decode_png_raw};

/// Largest texture edge, in pixels, accepted for a material slot.
pub const MAX_TEXTURE_DIMENSION: u32 = 8192;

/// Hard ceiling, in bytes, on each full-frame texture buffer: the native decoded PNG payload
/// and the RGBA8 output. Applies whatever [`BridgeLimits::max_texture_dimension`] is set to,
/// so peak decode memory stays under two frames plus [`PNG_METADATA_HEADROOM`].
pub const MAX_DECODED_TEXTURE_BYTES: usize = 256 * 1024 * 1024;

/// Extra decoder budget for non-pixel PNG allocations (`PLTE`, `tRNS`, `sBIT`, decompressed
/// `iCCP`, `tEXt`/`zTXt`/`iTXt` metadata and scanline buffers), which `png` charges against
/// the same byte limit as the frame.
pub const PNG_METADATA_HEADROOM: usize = 16 * 1024 * 1024;

/// Native payload bytes converted per strip, bounding the transient 16-bit staging buffer.
const PNG_STRIP_BYTES: usize = 1024 * 1024;

const PNG_SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
const GLB_MAGIC: &[u8; 4] = b"glTF";
const GLB_HEADER_LEN: usize = 12;
const GLB_CHUNK_HEADER_LEN: usize = 8;
const GLB_CHUNK_JSON: u32 = 0x4E4F_534A;
const GLB_CHUNK_BIN: u32 = 0x004E_4942;

/// Size and dimension caps applied by the plan builders.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BridgeLimits {
    /// Largest artifact byte stream accepted (defaults to [`MAX_SAVED_ARTIFACT_BYTES`]).
    pub max_bytes: usize,
    /// Largest texture width or height accepted (defaults to [`MAX_TEXTURE_DIMENSION`]).
    pub max_texture_dimension: u32,
}

impl Default for BridgeLimits {
    fn default() -> Self {
        Self {
            max_bytes: MAX_SAVED_ARTIFACT_BYTES,
            max_texture_dimension: MAX_TEXTURE_DIMENSION,
        }
    }
}

/// Error returned when an imported artifact cannot be turned into an apply plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BridgeError {
    /// The record was imported into a studio target this plan cannot apply to.
    WrongTarget {
        target: StudioImportTarget,
        plan: &'static str,
    },
    /// The artifact kind cannot feed this plan.
    WrongKind {
        kind: AssetGenArtifactKind,
        plan: &'static str,
    },
    /// The artifact kind is valid for materials but not for the requested slot.
    SlotKindMismatch {
        slot: MaterialTextureSlot,
        kind: AssetGenArtifactKind,
    },
    /// The byte stream exceeds the configured cap.
    TooLarge { len: usize, max: usize },
    /// The byte stream length differs from the length recorded at import.
    ByteLenMismatch { recorded: usize, actual: usize },
    /// The SHA-256 digest of the bytes differs from the digest recorded at import.
    DigestMismatch { expected: String, actual: String },
    /// The bytes do not start with the signature of the expected format.
    InvalidMagic { format: &'static str },
    /// The byte stream ends before a structure it declares.
    Truncated {
        format: &'static str,
        reason: String,
    },
    /// The container declares a version this bridge does not accept.
    UnsupportedVersion { format: &'static str, version: u32 },
    /// The texture is empty or larger than the configured edge limit.
    DimensionsOutOfBounds { width: u32, height: u32, max: u32 },
    /// Decoding the texture would need a buffer above [`MAX_DECODED_TEXTURE_BYTES`] (or the
    /// size computation overflows).
    DecodedTooLarge { width: u32, height: u32, max: usize },
    /// The bytes are structurally invalid for the format.
    Malformed {
        format: &'static str,
        reason: String,
    },
    /// An explicit placement transform is non-finite or degenerate.
    InvalidTransform { reason: String },
    /// The record has no staged file path to read bytes from.
    MissingStagedPath { artifact_id: String },
    /// Reading the staged file failed or the path is not a regular file.
    StagedIo { path: PathBuf, reason: String },
}

impl fmt::Display for BridgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WrongTarget { target, plan } => write!(
                f,
                "import target '{}' cannot feed a {plan} plan",
                target.as_str()
            ),
            Self::WrongKind { kind, plan } => write!(
                f,
                "artifact kind '{}' cannot feed a {plan} plan",
                kind.as_str()
            ),
            Self::SlotKindMismatch { slot, kind } => write!(
                f,
                "artifact kind '{}' cannot fill material slot '{}'",
                kind.as_str(),
                slot.as_str()
            ),
            Self::TooLarge { len, max } => {
                write!(f, "artifact is {len} bytes, above the {max}-byte limit")
            }
            Self::ByteLenMismatch { recorded, actual } => write!(
                f,
                "artifact is {actual} bytes but the import recorded {recorded}"
            ),
            Self::DigestMismatch { expected, actual } => write!(
                f,
                "artifact sha256 mismatch: expected {expected}, got {actual}"
            ),
            Self::InvalidMagic { format } => write!(f, "bytes do not carry the {format} signature"),
            Self::Truncated { format, reason } => write!(f, "truncated {format}: {reason}"),
            Self::UnsupportedVersion { format, version } => {
                write!(f, "unsupported {format} version {version}")
            }
            Self::DimensionsOutOfBounds { width, height, max } => write!(
                f,
                "texture is {width}x{height}; each edge must be between 1 and {max}"
            ),
            Self::DecodedTooLarge { width, height, max } => write!(
                f,
                "decoding a {width}x{height} texture needs a buffer above the {max}-byte limit"
            ),
            Self::Malformed { format, reason } => write!(f, "malformed {format}: {reason}"),
            Self::InvalidTransform { reason } => {
                write!(f, "invalid placement transform: {reason}")
            }
            Self::MissingStagedPath { artifact_id } => {
                write!(f, "artifact '{artifact_id}' has no staged file")
            }
            Self::StagedIo { path, reason } => {
                write!(
                    f,
                    "cannot read staged artifact '{}': {reason}",
                    path.display()
                )
            }
        }
    }
}

impl Error for BridgeError {}

/// Verifies that `bytes` hash to the SHA-256 digest stored in `record`.
pub fn verify_digest(record: &AssetImportRecord, bytes: &[u8]) -> Result<(), BridgeError> {
    let actual = sha256_hex(bytes);
    if actual.eq_ignore_ascii_case(&record.sha256_hex) {
        Ok(())
    } else {
        Err(BridgeError::DigestMismatch {
            expected: record.sha256_hex.clone(),
            actual,
        })
    }
}

/// Reads the staged artifact at `record.saved_path`, refusing symlinks, non-files and files
/// larger than `limits.max_bytes`. The returned bytes are not yet digest-checked; the plan
/// builders do that.
pub fn read_staged_bytes(
    record: &AssetImportRecord,
    limits: &BridgeLimits,
) -> Result<Vec<u8>, BridgeError> {
    let path = record
        .saved_path
        .as_deref()
        .ok_or_else(|| BridgeError::MissingStagedPath {
            artifact_id: record.artifact_id.clone(),
        })?;
    let io_err = |reason: String| BridgeError::StagedIo {
        path: path.to_owned(),
        reason,
    };
    let meta = fs::symlink_metadata(path).map_err(|err| io_err(err.to_string()))?;
    if meta.file_type().is_symlink() {
        return Err(io_err("staged artifact must not be a symlink".to_owned()));
    }
    if !meta.is_file() {
        return Err(io_err("staged artifact is not a regular file".to_owned()));
    }
    let limit = u64::try_from(limits.max_bytes).unwrap_or(u64::MAX);
    if meta.len() > limit {
        return Err(BridgeError::TooLarge {
            len: usize::try_from(meta.len()).unwrap_or(usize::MAX),
            max: limits.max_bytes,
        });
    }
    let file = fs::File::open(path).map_err(|err| io_err(err.to_string()))?;
    let mut bytes = Vec::new();
    file.take(limit.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|err| io_err(err.to_string()))?;
    check_size(bytes.len(), limits)?;
    Ok(bytes)
}

fn check_size(len: usize, limits: &BridgeLimits) -> Result<(), BridgeError> {
    if len > limits.max_bytes {
        Err(BridgeError::TooLarge {
            len,
            max: limits.max_bytes,
        })
    } else {
        Ok(())
    }
}

/// Size cap, recorded length and digest checks shared by every plan.
fn verify_bytes(
    record: &AssetImportRecord,
    bytes: &[u8],
    limits: &BridgeLimits,
) -> Result<(), BridgeError> {
    check_size(bytes.len(), limits)?;
    if bytes.len() != record.byte_len {
        return Err(BridgeError::ByteLenMismatch {
            recorded: record.byte_len,
            actual: bytes.len(),
        });
    }
    verify_digest(record, bytes)
}

// ---------------------------------------------------------------------------
// Material texture plans
// ---------------------------------------------------------------------------

/// Material input that a decoded texture is applied to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum MaterialTextureSlot {
    BaseColor,
    Albedo,
    Emissive,
    Mask,
    Roughness,
    Metallic,
    Normal,
}

/// Transfer function the slot expects its texels in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TextureColorSpace {
    Srgb,
    Linear,
}

impl MaterialTextureSlot {
    /// All slots in deterministic display order.
    pub const ALL: [Self; 7] = [
        Self::BaseColor,
        Self::Albedo,
        Self::Emissive,
        Self::Mask,
        Self::Roughness,
        Self::Metallic,
        Self::Normal,
    ];

    /// Stable snake_case identifier for scripts and JSON.
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::BaseColor => "base_color",
            Self::Albedo => "albedo",
            Self::Emissive => "emissive",
            Self::Mask => "mask",
            Self::Roughness => "roughness",
            Self::Metallic => "metallic",
            Self::Normal => "normal",
        }
    }

    /// Inverse of [`Self::as_str`].
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|slot| slot.as_str() == name)
    }

    /// Whether the slot holds color (sRGB) rather than data (linear) texels.
    pub const fn color_space(&self) -> TextureColorSpace {
        match self {
            Self::BaseColor | Self::Albedo | Self::Emissive => TextureColorSpace::Srgb,
            Self::Mask | Self::Roughness | Self::Metallic | Self::Normal => {
                TextureColorSpace::Linear
            }
        }
    }

    /// Whether an artifact of `kind` may fill this slot. Masks only feed data slots.
    pub const fn accepts(&self, kind: AssetGenArtifactKind) -> bool {
        match kind {
            AssetGenArtifactKind::ImagePng => true,
            AssetGenArtifactKind::MaskPng => {
                matches!(self.color_space(), TextureColorSpace::Linear)
            }
            _ => false,
        }
    }
}

impl fmt::Display for MaterialTextureSlot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Decoded texture ready to be written into a live material slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MaterialTexturePlan {
    pub artifact_id: String,
    pub asset_uri: String,
    pub sha256_hex: String,
    pub slot: MaterialTextureSlot,
    pub color_space: TextureColorSpace,
    pub width: u32,
    pub height: u32,
    /// Tightly packed row-major RGBA8 texels, `width * height * 4` bytes.
    pub rgba8: Vec<u8>,
}

impl MaterialTexturePlan {
    /// Texels as `[r, g, b, a]` pixels, the layout of the studio paint canvas.
    pub fn pixels(&self) -> &[[u8; 4]] {
        self.rgba8.as_chunks::<4>().0
    }
}

/// Builds a [`MaterialTexturePlan`] from a PNG artifact imported into the material texture or
/// image canvas target.
pub fn plan_material_texture(
    record: &AssetImportRecord,
    bytes: &[u8],
    slot: MaterialTextureSlot,
    limits: &BridgeLimits,
) -> Result<MaterialTexturePlan, BridgeError> {
    const PLAN: &str = "material texture";
    if !matches!(
        record.target,
        StudioImportTarget::MaterialTexture | StudioImportTarget::ImageCanvas
    ) {
        return Err(BridgeError::WrongTarget {
            target: record.target,
            plan: PLAN,
        });
    }
    if !matches!(
        record.kind,
        AssetGenArtifactKind::ImagePng | AssetGenArtifactKind::MaskPng
    ) {
        return Err(BridgeError::WrongKind {
            kind: record.kind,
            plan: PLAN,
        });
    }
    if !slot.accepts(record.kind) {
        return Err(BridgeError::SlotKindMismatch {
            slot,
            kind: record.kind,
        });
    }
    verify_bytes(record, bytes, limits)?;

    let header = png_structure(bytes)?;
    let (width, height) = (header.width, header.height);
    let max = limits.max_texture_dimension;
    if width == 0 || height == 0 || width > max || height > max {
        return Err(BridgeError::DimensionsOutOfBounds { width, height, max });
    }
    let rgba8 = decode_png_rgba8(bytes, &header)?;
    Ok(MaterialTexturePlan {
        artifact_id: record.artifact_id.clone(),
        asset_uri: record.asset_uri.clone(),
        sha256_hex: record.sha256_hex.to_ascii_lowercase(),
        slot,
        color_space: slot.color_space(),
        width,
        height,
        rgba8,
    })
}

/// IHDR fields needed to size the decode before the decoder allocates.
#[derive(Debug, Clone, Copy)]
struct PngHeader {
    width: u32,
    height: u32,
    bit_depth: u8,
    /// Samples per pixel implied by the IHDR colour type (indexed counts as one).
    samples: u8,
}

/// Walks the PNG chunk list (signature, IHDR first, IEND last, every chunk in bounds) and
/// returns the IHDR header. Catches truncation before the decoder allocates.
fn png_structure(bytes: &[u8]) -> Result<PngHeader, BridgeError> {
    const FORMAT: &str = "PNG";
    let truncated = |reason: String| BridgeError::Truncated {
        format: FORMAT,
        reason,
    };
    if bytes.len() < PNG_SIGNATURE.len() || !bytes.starts_with(PNG_SIGNATURE) {
        return Err(BridgeError::InvalidMagic { format: FORMAT });
    }
    let mut offset = PNG_SIGNATURE.len();
    let mut dims = None;
    loop {
        let Some(header) = bytes.get(offset..offset + 8) else {
            return Err(truncated(format!(
                "chunk header at byte {offset} runs past the end ({} bytes)",
                bytes.len()
            )));
        };
        let len = u32::from_be_bytes([header[0], header[1], header[2], header[3]]) as usize;
        let kind = [header[4], header[5], header[6], header[7]];
        let end = offset
            .checked_add(12)
            .and_then(|v| v.checked_add(len))
            .ok_or_else(|| truncated("chunk length overflows".to_owned()))?;
        if end > bytes.len() {
            return Err(truncated(format!(
                "chunk {} at byte {offset} declares {len} bytes but the stream ends at {}",
                String::from_utf8_lossy(&kind),
                bytes.len()
            )));
        }
        if dims.is_none() {
            if &kind != b"IHDR" || len != 13 {
                return Err(BridgeError::Malformed {
                    format: FORMAT,
                    reason: "first chunk must be a 13-byte IHDR".to_owned(),
                });
            }
            let data = &bytes[offset + 8..offset + 21];
            let (bit_depth, color_type) = (data[8], data[9]);
            let samples = match (color_type, bit_depth) {
                (0, 1 | 2 | 4 | 8 | 16) => 1,
                (3, 1 | 2 | 4 | 8) => 1,
                (4, 8 | 16) => 2,
                (2, 8 | 16) => 3,
                (6, 8 | 16) => 4,
                _ => {
                    return Err(BridgeError::Malformed {
                        format: FORMAT,
                        reason: format!(
                            "IHDR colour type {color_type} with bit depth {bit_depth} is invalid"
                        ),
                    });
                }
            };
            dims = Some(PngHeader {
                width: u32::from_be_bytes([data[0], data[1], data[2], data[3]]),
                height: u32::from_be_bytes([data[4], data[5], data[6], data[7]]),
                bit_depth,
                samples,
            });
        }
        offset = end;
        if &kind == b"IEND" {
            break;
        }
    }
    if offset != bytes.len() {
        return Err(BridgeError::Malformed {
            format: FORMAT,
            reason: format!("{} trailing bytes after IEND", bytes.len() - offset),
        });
    }
    dims.ok_or_else(|| truncated("missing IHDR".to_owned()))
}

/// Byte sizes of the full-frame buffers a decode needs, all checked against
/// [`MAX_DECODED_TEXTURE_BYTES`].
struct PngDecodeBudget {
    /// Packed native scanline bytes per row.
    row_bytes: usize,
    /// Upper bound `mediaio` checks the native frame against (one byte per sub-byte sample).
    native_bound: usize,
    /// Size of the RGBA8 output.
    rgba8_len: usize,
}

fn png_decode_budget(header: &PngHeader) -> Result<PngDecodeBudget, BridgeError> {
    let too_large = || BridgeError::DecodedTooLarge {
        width: header.width,
        height: header.height,
        max: MAX_DECODED_TEXTURE_BYTES,
    };
    let fits = |v: u64| {
        usize::try_from(v)
            .ok()
            .filter(|&v| v <= MAX_DECODED_TEXTURE_BYTES)
            .ok_or_else(too_large)
    };
    let width = u64::from(header.width);
    let pixels = width
        .checked_mul(u64::from(header.height))
        .ok_or_else(too_large)?;
    let samples = u64::from(header.samples);
    let sample_bytes = if header.bit_depth == 16 { 2 } else { 1 };
    let row_bits = width
        .checked_mul(samples * u64::from(header.bit_depth))
        .ok_or_else(too_large)?;
    Ok(PngDecodeBudget {
        row_bytes: fits(row_bits.div_ceil(8))?,
        native_bound: fits(
            pixels
                .checked_mul(samples * sample_bytes)
                .ok_or_else(too_large)?,
        )?,
        rgba8_len: fits(pixels.checked_mul(4).ok_or_else(too_large)?)?,
    })
}

fn decode_png_rgba8(bytes: &[u8], header: &PngHeader) -> Result<Vec<u8>, BridgeError> {
    let (width, height) = (header.width, header.height);
    let malformed = |err: PngError| BridgeError::Malformed {
        format: "PNG",
        reason: err.to_string(),
    };
    let budget = png_decode_budget(header)?;
    // `png` charges metadata chunks and scanline buffers against the same budget as the
    // frame, so allow bounded headroom on top of the exact native frame bound.
    let decode_limits = DecodeLimits {
        max_width: width,
        max_height: height,
        max_pixels: u64::from(width) * u64::from(height),
        max_bytes: budget.native_bound + PNG_METADATA_HEADROOM,
        ..DecodeLimits::standard_4k()
    };
    let decoded = decode_png_raw(bytes, &decode_limits).map_err(malformed)?;
    if decoded.width != width || decoded.height != height || decoded.bit_depth != header.bit_depth {
        return Err(BridgeError::Malformed {
            format: "PNG",
            reason: format!(
                "decoded {}x{} @ {} bit differs from IHDR {width}x{height} @ {} bit",
                decoded.width, decoded.height, decoded.bit_depth, header.bit_depth
            ),
        });
    }
    let native_len = budget
        .row_bytes
        .checked_mul(height as usize)
        .filter(|&len| len == decoded.data.len())
        .ok_or_else(|| BridgeError::Malformed {
            format: "PNG",
            reason: format!(
                "decoded payload is {} bytes; IHDR implies {} rows of {} bytes",
                decoded.data.len(),
                height,
                budget.row_bytes
            ),
        })?;
    // 8-bit RGBA is already the output layout: hand the decoder's buffer over without a copy.
    if decoded.bit_depth == 8 && decoded.color_type == PngColorType::Rgba {
        return Ok(decoded.data);
    }

    // Convert in strips so only the native frame, the RGBA8 output and one strip of 16-bit
    // staging are live at once.
    let rows_per_strip = (PNG_STRIP_BYTES / budget.row_bytes).max(1);
    let mut strip = DecodedPng {
        width,
        height: 0,
        bit_depth: decoded.bit_depth,
        color_type: decoded.color_type.clone(),
        data: Vec::with_capacity(rows_per_strip * budget.row_bytes),
    };
    let mut rgba8 = Vec::with_capacity(budget.rgba8_len);
    for rows in decoded.data[..native_len].chunks(rows_per_strip * budget.row_bytes) {
        strip.height = (rows.len() / budget.row_bytes) as u32;
        strip.data.clear();
        strip.data.extend_from_slice(rows);
        let rgba16 = strip.to_rgba16().map_err(malformed)?;
        // Round to nearest; exact for 8-bit sources, whose samples widen as `v * 257`.
        rgba8.extend(
            rgba16
                .into_iter()
                .map(|v| ((u32::from(v) * 255 + 32_767) / 65_535) as u8),
        );
    }
    drop(decoded);
    if rgba8.len() != budget.rgba8_len {
        return Err(BridgeError::Malformed {
            format: "PNG",
            reason: format!(
                "converted {} RGBA8 bytes, expected {}",
                rgba8.len(),
                budget.rgba8_len
            ),
        });
    }
    Ok(rgba8)
}

// ---------------------------------------------------------------------------
// Scene object plans
// ---------------------------------------------------------------------------

/// Mesh container format of a scene object.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SceneMeshFormat {
    Glb,
    Obj,
}

impl SceneMeshFormat {
    /// Stable lowercase identifier (also the file extension).
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Glb => "glb",
            Self::Obj => "obj",
        }
    }
}

/// Placement of an imported object in the scene: translation, unit quaternion rotation
/// (`[x, y, z, w]`), and per-axis positive scale.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScenePlacementTransform {
    pub translation: [f32; 3],
    pub rotation_xyzw: [f32; 4],
    pub scale: [f32; 3],
}

impl Default for ScenePlacementTransform {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl ScenePlacementTransform {
    /// Origin, no rotation, unit scale: the default placement.
    pub const IDENTITY: Self = Self {
        translation: [0.0; 3],
        rotation_xyzw: [0.0, 0.0, 0.0, 1.0],
        scale: [1.0; 3],
    };

    /// Validates an explicit placement. The rotation is normalized; translation must be finite
    /// and scale finite and positive.
    pub fn new(
        translation: [f32; 3],
        rotation_xyzw: [f32; 4],
        scale: [f32; 3],
    ) -> Result<Self, BridgeError> {
        let invalid = |reason: &str| BridgeError::InvalidTransform {
            reason: reason.to_owned(),
        };
        if !translation.iter().all(|v| v.is_finite()) {
            return Err(invalid("translation must be finite"));
        }
        if !rotation_xyzw.iter().all(|v| v.is_finite()) {
            return Err(invalid("rotation must be finite"));
        }
        if !scale.iter().all(|v| v.is_finite() && *v > 0.0) {
            return Err(invalid("scale must be finite and positive"));
        }
        let norm = rotation_xyzw.iter().map(|v| v * v).sum::<f32>().sqrt();
        if !norm.is_normal() {
            return Err(invalid("rotation quaternion must have non-zero length"));
        }
        Ok(Self {
            translation,
            rotation_xyzw: rotation_xyzw.map(|v| v / norm),
            scale,
        })
    }

    /// Deterministic placement on a ground-plane grid so successive imports do not overlap:
    /// slot `index` sits in row-major order on an 8-wide grid along +X/+Z, `spacing` apart.
    pub fn grid_slot(index: u32, spacing: f32) -> Result<Self, BridgeError> {
        const COLUMNS: u32 = 8;
        let column = (index % COLUMNS) as f32;
        let row = (index / COLUMNS) as f32;
        Self::new(
            [column * spacing, 0.0, row * spacing],
            Self::IDENTITY.rotation_xyzw,
            Self::IDENTITY.scale,
        )
    }

    /// Column-major 4x4 matrix `T * R * S` (glTF node convention).
    pub fn to_matrix_col_major(self) -> [[f32; 4]; 4] {
        let [x, y, z, w] = self.rotation_xyzw;
        let [sx, sy, sz] = self.scale;
        let [tx, ty, tz] = self.translation;
        [
            [
                (1.0 - 2.0 * (y * y + z * z)) * sx,
                2.0 * (x * y + z * w) * sx,
                2.0 * (x * z - y * w) * sx,
                0.0,
            ],
            [
                2.0 * (x * y - z * w) * sy,
                (1.0 - 2.0 * (x * x + z * z)) * sy,
                2.0 * (y * z + x * w) * sy,
                0.0,
            ],
            [
                2.0 * (x * z + y * w) * sz,
                2.0 * (y * z - x * w) * sz,
                (1.0 - 2.0 * (x * x + y * y)) * sz,
                0.0,
            ],
            [tx, ty, tz, 1.0],
        ]
    }
}

/// Structural facts gathered while validating the mesh bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SceneMeshSummary {
    Glb {
        json_chunk_len: usize,
        bin_chunk_len: usize,
        mesh_count: usize,
    },
    Obj {
        vertex_count: usize,
        face_count: usize,
    },
}

/// Validated mesh ready to be placed in the DCC stage or game assets.
#[derive(Debug, Clone, PartialEq)]
pub struct SceneObjectPlan {
    pub artifact_id: String,
    pub asset_uri: String,
    pub sha256_hex: String,
    pub target: StudioImportTarget,
    pub format: SceneMeshFormat,
    pub summary: SceneMeshSummary,
    pub transform: ScenePlacementTransform,
    /// Staged file the live loader should read, when the import staged one.
    pub source_path: Option<PathBuf>,
}

/// Builds a [`SceneObjectPlan`] from a GLB or OBJ artifact imported into the DCC scene or game
/// assets target. `placement` defaults to [`ScenePlacementTransform::IDENTITY`].
pub fn plan_scene_object(
    record: &AssetImportRecord,
    bytes: &[u8],
    placement: Option<ScenePlacementTransform>,
    limits: &BridgeLimits,
) -> Result<SceneObjectPlan, BridgeError> {
    const PLAN: &str = "scene object";
    if !matches!(
        record.target,
        StudioImportTarget::DccScene | StudioImportTarget::GameAssets
    ) {
        return Err(BridgeError::WrongTarget {
            target: record.target,
            plan: PLAN,
        });
    }
    let format = match record.kind {
        AssetGenArtifactKind::MeshGlb => SceneMeshFormat::Glb,
        AssetGenArtifactKind::MeshObj => SceneMeshFormat::Obj,
        kind => return Err(BridgeError::WrongKind { kind, plan: PLAN }),
    };
    // Re-validate explicit placements so a hand-built struct cannot bypass `new`.
    let transform = match placement {
        Some(t) => ScenePlacementTransform::new(t.translation, t.rotation_xyzw, t.scale)?,
        None => ScenePlacementTransform::IDENTITY,
    };
    verify_bytes(record, bytes, limits)?;
    let summary = match format {
        SceneMeshFormat::Glb => validate_glb(bytes)?,
        SceneMeshFormat::Obj => validate_obj(bytes)?,
    };
    Ok(SceneObjectPlan {
        artifact_id: record.artifact_id.clone(),
        asset_uri: record.asset_uri.clone(),
        sha256_hex: record.sha256_hex.to_ascii_lowercase(),
        target: record.target,
        format,
        summary,
        transform,
        source_path: record.saved_path.clone(),
    })
}

fn read_u32_le(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

/// Validates a binary glTF 2.0 container: header, chunk layout, and the JSON chunk's
/// `asset.version` and non-empty `meshes`.
fn validate_glb(bytes: &[u8]) -> Result<SceneMeshSummary, BridgeError> {
    const FORMAT: &str = "GLB";
    let malformed = |reason: String| BridgeError::Malformed {
        format: FORMAT,
        reason,
    };
    let truncated = |reason: String| BridgeError::Truncated {
        format: FORMAT,
        reason,
    };
    if bytes.len() < GLB_MAGIC.len() || !bytes.starts_with(GLB_MAGIC) {
        return Err(BridgeError::InvalidMagic { format: FORMAT });
    }
    if bytes.len() < GLB_HEADER_LEN {
        return Err(truncated(format!(
            "{} bytes is shorter than the 12-byte header",
            bytes.len()
        )));
    }
    let version = read_u32_le(bytes, 4);
    if version != 2 {
        return Err(BridgeError::UnsupportedVersion {
            format: FORMAT,
            version,
        });
    }
    let declared = read_u32_le(bytes, 8) as usize;
    if declared > bytes.len() {
        return Err(truncated(format!(
            "header declares {declared} bytes but only {} are present",
            bytes.len()
        )));
    }
    if declared != bytes.len() {
        return Err(malformed(format!(
            "header declares {declared} bytes but the stream has {}",
            bytes.len()
        )));
    }

    let mut offset = GLB_HEADER_LEN;
    let mut json_chunk: Option<&[u8]> = None;
    let mut bin_chunk_len = 0_usize;
    let mut index = 0_usize;
    while offset < bytes.len() {
        if bytes.len() - offset < GLB_CHUNK_HEADER_LEN {
            return Err(truncated(format!("chunk {index} header at byte {offset}")));
        }
        let len = read_u32_le(bytes, offset) as usize;
        let kind = read_u32_le(bytes, offset + 4);
        let start = offset + GLB_CHUNK_HEADER_LEN;
        let end = start
            .checked_add(len)
            .filter(|end| *end <= bytes.len())
            .ok_or_else(|| {
                truncated(format!(
                    "chunk {index} declares {len} bytes past the end of the stream"
                ))
            })?;
        if !len.is_multiple_of(4) {
            return Err(malformed(format!(
                "chunk {index} length {len} is not 4-byte aligned"
            )));
        }
        match (index, kind) {
            (0, GLB_CHUNK_JSON) => json_chunk = Some(&bytes[start..end]),
            (0, _) => return Err(malformed("first chunk must be JSON".to_owned())),
            (1, GLB_CHUNK_BIN) => bin_chunk_len = len,
            (1, GLB_CHUNK_JSON) => {
                return Err(malformed("only one JSON chunk is allowed".to_owned()));
            }
            // Unknown chunk types must be ignored per the glTF 2.0 spec.
            _ => {}
        }
        offset = end;
        index += 1;
    }
    let json_bytes = json_chunk.ok_or_else(|| truncated("missing JSON chunk".to_owned()))?;
    let json_text = std::str::from_utf8(json_bytes)
        .map_err(|err| malformed(format!("JSON chunk is not UTF-8: {err}")))?;
    // The JSON chunk is space-padded to 4 bytes.
    let doc = parse_json(json_text.trim_end_matches(' '))
        .map_err(|err| malformed(format!("JSON chunk does not parse: {err}")))?;
    let asset_version = doc
        .get("asset")
        .and_then(|asset| asset.get("version"))
        .and_then(JsonValue::as_str)
        .ok_or_else(|| malformed("JSON chunk lacks asset.version".to_owned()))?;
    if !asset_version.starts_with("2.") {
        return Err(malformed(format!(
            "asset.version '{asset_version}' is not glTF 2.x"
        )));
    }
    let mesh_count = doc
        .get("meshes")
        .and_then(JsonValue::as_array)
        .map_or(0, <[JsonValue]>::len);
    if mesh_count == 0 {
        return Err(malformed("JSON chunk declares no meshes".to_owned()));
    }
    Ok(SceneMeshSummary::Glb {
        json_chunk_len: json_bytes.len(),
        bin_chunk_len,
        mesh_count,
    })
}

/// Validates Wavefront OBJ text: UTF-8 with no null bytes, at least three `v` lines, at least
/// one `f` line, and every face index resolving to an already-declared vertex.
fn validate_obj(bytes: &[u8]) -> Result<SceneMeshSummary, BridgeError> {
    const FORMAT: &str = "OBJ";
    let malformed = |reason: String| BridgeError::Malformed {
        format: FORMAT,
        reason,
    };
    if bytes.contains(&0) {
        return Err(BridgeError::InvalidMagic { format: FORMAT });
    }
    let text =
        std::str::from_utf8(bytes).map_err(|_| BridgeError::InvalidMagic { format: FORMAT })?;
    let mut vertex_count = 0_usize;
    let mut face_count = 0_usize;
    for (line_no, line) in text.lines().enumerate() {
        let mut fields = line.split_whitespace();
        match fields.next() {
            Some("v") => {
                let coords: Vec<&str> = fields.collect();
                if !(3..=4).contains(&coords.len())
                    || !coords
                        .iter()
                        .all(|c| c.parse::<f32>().is_ok_and(f32::is_finite))
                {
                    return Err(malformed(format!(
                        "line {}: vertex needs 3 or 4 finite coordinates",
                        line_no + 1
                    )));
                }
                vertex_count += 1;
            }
            Some("f") => {
                let refs: Vec<&str> = fields.collect();
                if refs.len() < 3 {
                    return Err(malformed(format!(
                        "line {}: face needs at least 3 vertices",
                        line_no + 1
                    )));
                }
                for vref in refs {
                    let position = vref.split('/').next().unwrap_or("");
                    // Positive indices are 1-based; negative ones count back from the last vertex.
                    let declared = position.parse::<i64>().is_ok_and(|idx| {
                        let count = i64::try_from(vertex_count).unwrap_or(i64::MAX);
                        (idx > 0 && idx <= count) || (idx < 0 && idx >= -count)
                    });
                    if !declared {
                        return Err(malformed(format!(
                            "line {}: face index '{vref}' does not name a declared vertex",
                            line_no + 1
                        )));
                    }
                }
                face_count += 1;
            }
            _ => {}
        }
    }
    if vertex_count < 3 || face_count == 0 {
        return Err(malformed(format!(
            "needs at least 3 vertices and 1 face, found {vertex_count} and {face_count}"
        )));
    }
    Ok(SceneMeshSummary::Obj {
        vertex_count,
        face_count,
    })
}
