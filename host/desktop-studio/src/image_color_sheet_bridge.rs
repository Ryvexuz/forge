//! Image/Color Management <-> Vector2D Proof Sheet Bridge.
//!
//! [`run_image_color_sheet_bridge`] builds a deterministic color-managed swatch
//! proof sheet combining:
//!
//! * `raster` (`Tile`, `TileStore`, `Document`, `Layer`, `Adjustment`,
//!   `composite_document`, `Histogram`, `otsu_threshold`) to author, adjust,
//!   composite, and analyze the swatch chart;
//! * `color` (`ColorPipeline`, `OcioViewConfig`, `delta_e`, `wcag_contrast`,
//!   `linear`) to execute color-management transforms, gamut checks, perceptual
//!   Delta-E evaluation (CIE76, CIE94, CIEDE2000), and WCAG 2.x luminance &
//!   contrast conformance checks;
//! * `vector2d` (`svg::parse_svg`, `render::render`, `image::Rgba8Image`) to
//!   emit a standards-compliant SVG 1.1 vector overlay (outer proof border,
//!   corner registration crosshairs, pass/fail status banner, swatch cell
//!   frames, compliance glyphs, and Delta-E tolerance meters) and rasterize it
//!   onto the color-managed proof sheet;
//! * `mediaio::png::export_rgba_png_bytes` to encode the final proof PNG; and
//! * `asset_db::AssetDb` to register all four artifacts with verified
//!   dependency edges, atomic staged filesystem writes, and transactional
//!   rollback on error.
//!
//! All inputs are validated fail-closed before touching the filesystem or
//! database. Identical specs produce byte-identical PNG, SVG, CSV, JSON, and
//! SHA-256 digests regardless of output directory path.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use asset_db::{AssetDb, AssetId, AssetKind, sha256_hex};
use color::delta_e::{Cie94App, Lab, delta_e76, delta_e94, delta_e2000, srgb_to_lab_d65};
use color::linear::{linear_to_srgb_f64, srgb_to_linear_f32};
use color::ocio::{OcioViewConfig, ViewTransform, WorkingSpace};
use color::wcag_contrast::{
    Conformance, MAX_CONTRAST_RATIO, MIN_CONTRAST_RATIO, Srgb8, TextSize, conformance,
    contrast_ratio, parse_hex, relative_luminance,
};
use color::{ColorPipeline, ColorPipelineSpec};
use foundation::json::{JsonValue, to_json_canonical};
use mediaio::png::export_rgba_png_bytes;
use raster::adjust::Adjustment;
use raster::histogram::{Histogram, otsu_threshold};
use raster::layer::{BlendMode, Document, Layer, composite_document};
use raster::tile::{TILE_PIXEL_COUNT, TILE_SIZE, Tile, TileStore};
use vector2d::image::Rgba8Image;
use vector2d::render::render as render_vector_scene;
use vector2d::svg::parse_svg;

/// Smallest accepted proof sheet dimension (width or height) in pixels.
pub const MIN_SHEET_DIM: u32 = 64;
/// Largest accepted proof sheet dimension (width or height) in pixels.
pub const MAX_SHEET_DIM: u32 = 2048;
/// Longest accepted proof sheet name, in bytes.
pub const MAX_SHEET_NAME_LEN: usize = 64;
/// Longest accepted swatch identifier, in bytes.
pub const MAX_SWATCH_NAME_LEN: usize = 48;
/// Largest accepted swatch count on a single proof sheet.
pub const MAX_SWATCHES: usize = 64;
/// Largest accepted column count in the swatch grid.
pub const MAX_COLUMNS: u32 = 16;
/// Smallest accepted outer margin in pixels.
pub const MIN_MARGIN_PX: u32 = 4;
/// Largest accepted outer margin in pixels.
pub const MAX_MARGIN_PX: u32 = 256;
/// Largest accepted gap between adjacent swatch cells in pixels.
pub const MAX_CELL_GAP_PX: u32 = 128;
/// Smallest accepted width or height of an individual swatch cell in pixels.
pub const MIN_CELL_PX: u32 = 8;
/// Largest accepted Delta-E pass threshold.
pub const MAX_DELTA_E_THRESHOLD: f64 = 100.0;
/// Minimum accepted exposure adjustment in stops.
pub const MIN_EXPOSURE_STOPS: f64 = -8.0;
/// Maximum accepted exposure adjustment in stops.
pub const MAX_EXPOSURE_STOPS: f64 = 8.0;
/// Minimum accepted scene-referred linear RGB channel value.
pub const MIN_LINEAR_RGB: f32 = -1.0;
/// Maximum accepted scene-referred linear RGB channel value.
pub const MAX_LINEAR_RGB: f32 = 16.0;
/// Minimum accepted vector overlay stroke width in pixels.
pub const MIN_STROKE_WIDTH: f32 = 0.5;
/// Maximum accepted vector overlay stroke width in pixels.
pub const MAX_STROKE_WIDTH: f32 = 16.0;
/// Minimum accepted raster brightness offset.
pub const MIN_RASTER_BRIGHTNESS: f32 = -1.0;
/// Maximum accepted raster brightness offset.
pub const MAX_RASTER_BRIGHTNESS: f32 = 1.0;
/// Maximum accepted raster contrast multiplier.
pub const MAX_RASTER_CONTRAST: f32 = 4.0;

/// Canonical compliance report JSON schema identifier.
pub const REPORT_SCHEMA: &str = "image_color_proof_sheet.v1";
/// File name of the color-managed composited proof sheet PNG.
pub const PROOF_PNG_FILE_NAME: &str = "proof_sheet.png";
/// File name of the Vector2D-compatible SVG overlay.
pub const OVERLAY_SVG_FILE_NAME: &str = "overlay.svg";
/// File name of the per-swatch Delta-E / WCAG audit CSV.
pub const AUDIT_CSV_FILE_NAME: &str = "swatch_audit.csv";
/// File name of the canonical color compliance report JSON.
pub const REPORT_JSON_FILE_NAME: &str = "compliance_report.json";

/// ACEScg AP1 -> Linear sRGB matrix (Bradford D60 -> D65 integrated), matching `color::ocio`.
const ACESCG_TO_LIN_SRGB: [[f64; 3]; 3] = [
    [1.70505099, -0.62179212, -0.08325887],
    [-0.13025642, 1.14080474, -0.01054832],
    [-0.02400336, -0.12896898, 1.15297234],
];

/// Windows reserved DOS device names, matched case-insensitively against the part before the first `.`.
const WINDOWS_RESERVED_NAMES: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Which perceptual colour-difference metric governs the pass/fail Delta-E threshold.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum DeltaEMetric {
    /// CIE 1976 Euclidean `ΔE*ab`.
    Cie76,
    /// CIE 1994 Graphic Arts `ΔE*94`.
    Cie94Graphics,
    /// CIE 1994 Textiles `ΔE*94`.
    Cie94Textiles,
    /// CIEDE2000 `ΔE00` (1:1:1 reference conditions).
    #[default]
    Ciede2000,
}

impl DeltaEMetric {
    /// Stable lowercase metric key used in reports and CSV metadata.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cie76 => "cie76",
            Self::Cie94Graphics => "cie94_graphics",
            Self::Cie94Textiles => "cie94_textiles",
            Self::Ciede2000 => "ciede2000",
        }
    }
}

/// Which emitted proof-sheet artifact a record refers to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SheetArtifactKind {
    /// Color-managed proof PNG with rendered Vector2D overlay.
    ProofPng,
    /// Standards-compliant SVG 1.1 vector overlay.
    OverlaySvg,
    /// Per-swatch Delta-E / WCAG compliance CSV table.
    AuditCsv,
    /// Canonical JSON compliance report.
    ComplianceJson,
}

impl SheetArtifactKind {
    /// All artifacts in deterministic emission and report order.
    pub const ALL: [Self; 4] = [
        Self::OverlaySvg,
        Self::ProofPng,
        Self::AuditCsv,
        Self::ComplianceJson,
    ];

    /// Stable lowercase identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ProofPng => "proof_png",
            Self::OverlaySvg => "overlay_svg",
            Self::AuditCsv => "audit_csv",
            Self::ComplianceJson => "compliance_json",
        }
    }

    /// File name inside `<out_dir>/<sheet_name>/`.
    #[must_use]
    pub const fn file_name(self) -> &'static str {
        match self {
            Self::ProofPng => PROOF_PNG_FILE_NAME,
            Self::OverlaySvg => OVERLAY_SVG_FILE_NAME,
            Self::AuditCsv => AUDIT_CSV_FILE_NAME,
            Self::ComplianceJson => REPORT_JSON_FILE_NAME,
        }
    }

    /// `AssetKind` used when registering in `AssetDb`.
    #[must_use]
    pub const fn asset_kind(self) -> AssetKind {
        match self {
            Self::ProofPng => AssetKind::Texture,
            Self::OverlaySvg => AssetKind::Scene,
            Self::AuditCsv | Self::ComplianceJson => AssetKind::Generic,
        }
    }

    /// File format label recorded in asset metadata.
    #[must_use]
    pub const fn format(self) -> &'static str {
        match self {
            Self::ProofPng => "png",
            Self::OverlaySvg => "svg",
            Self::AuditCsv => "csv",
            Self::ComplianceJson => "json",
        }
    }
}

/// One target color swatch on the proof sheet.
#[derive(Debug, Clone, PartialEq)]
pub struct SwatchSpec {
    /// Swatch identifier: 1..=48 bytes of `[A-Za-z0-9_.-]`, not starting/ending with `.`.
    pub name: String,
    /// Reference linear RGB in `ImageColorSheetSpec::working_space`, finite in
    /// `[MIN_LINEAR_RGB, MAX_LINEAR_RGB]`. Values outside `[0, 1]` after conversion to
    /// linear sRGB are flagged by the gamut check.
    pub reference_linear_rgb: [f32; 3],
    /// Optional externally measured display sRGB in `[0.0, 1.0]`.
    /// When `None`, the sample is measured directly from the color-managed raster output
    /// after `raster` compositing/adjustment and `color::ColorPipeline` execution.
    pub measured_srgb: Option<[f32; 3]>,
}

impl SwatchSpec {
    /// Constructs a linear-sRGB swatch directly from 8-bit sRGB channels.
    #[must_use]
    pub fn from_srgb8(name: impl Into<String>, r: u8, g: u8, b: u8) -> Self {
        Self {
            name: name.into(),
            reference_linear_rgb: [
                srgb_to_linear_f32(f32::from(r) / 255.0),
                srgb_to_linear_f32(f32::from(g) / 255.0),
                srgb_to_linear_f32(f32::from(b) / 255.0),
            ],
            measured_srgb: None,
        }
    }

    /// Constructs a linear-sRGB swatch from a CSS hex color (`#RGB` or `#RRGGBB`).
    pub fn from_hex(name: impl Into<String>, hex: &str) -> Result<Self, ImageColorSheetError> {
        let rgb = parse_hex(hex).map_err(|e| ImageColorSheetError::InvalidParameter {
            field: "swatches.hex",
            reason: format!("{hex:?}: {e}"),
        })?;
        Ok(Self::from_srgb8(name, rgb.r, rgb.g, rgb.b))
    }
}

/// Full specification for generating and auditing a color-managed proof sheet.
#[derive(Debug, Clone, PartialEq)]
pub struct ImageColorSheetSpec {
    /// Proof sheet name: safe single path component (`1..=64` ASCII `[A-Za-z0-9_.-]`).
    pub sheet_name: String,
    /// Proof sheet width in pixels (`MIN_SHEET_DIM..=MAX_SHEET_DIM`).
    pub width: u32,
    /// Proof sheet height in pixels (`MIN_SHEET_DIM..=MAX_SHEET_DIM`).
    pub height: u32,
    /// Number of swatch columns (`1..=MAX_COLUMNS`, `<= swatches.len()`).
    pub columns: u32,
    /// Outer margin around the swatch grid in pixels (`MIN_MARGIN_PX..=MAX_MARGIN_PX`).
    pub margin_px: u32,
    /// Gap between adjacent swatch cells in pixels (`0..=MAX_CELL_GAP_PX`).
    pub cell_gap_px: u32,
    /// Display sRGB8 background color of the proof sheet canvas.
    pub background_srgb: [u8; 3],
    /// Display sRGB8 reference color against which WCAG contrast ratios are evaluated.
    pub contrast_reference_srgb: [u8; 3],
    /// Scene working color space fed into `color::ColorPipeline`.
    pub working_space: WorkingSpace,
    /// Display view transform executed by `color::ColorPipeline`.
    pub view_transform: ViewTransform,
    /// Exposure offset in stops applied by `color::ColorPipeline` (`[-8.0, 8.0]`).
    pub exposure_stops: f64,
    /// Linear brightness offset applied via `raster::adjust::Adjustment` (`[-1.0, 1.0]`).
    pub raster_brightness: f32,
    /// Linear contrast multiplier applied via `raster::adjust::Adjustment` (`[0.0, 4.0]`).
    pub raster_contrast: f32,
    /// Primary Delta-E metric checked against `max_delta_e`.
    pub delta_e_metric: DeltaEMetric,
    /// Maximum acceptable primary Delta-E value (`(0.0, MAX_DELTA_E_THRESHOLD]`).
    pub max_delta_e: f64,
    /// Minimum acceptable WCAG 2.x contrast ratio (`[1.0, 21.0]`).
    pub min_wcag_contrast: f64,
    /// WCAG 2.x text size tier used to classify conformance.
    pub wcag_text_size: TextSize,
    /// When `true`, out-of-sRGB-gamut swatches fail overall compliance.
    pub require_in_gamut: bool,
    /// Vector overlay stroke width in pixels (`[MIN_STROKE_WIDTH, MAX_STROKE_WIDTH]`).
    pub overlay_stroke_width: f32,
    /// Ordered list of swatches to render and audit (`1..=MAX_SWATCHES`).
    pub swatches: Vec<SwatchSpec>,
}

impl Default for ImageColorSheetSpec {
    fn default() -> Self {
        let swatches = vec![
            SwatchSpec::from_srgb8("deep_crimson", 0x9E, 0x1B, 0x32),
            SwatchSpec::from_srgb8("forest_green", 0x1B, 0x6B, 0x3A),
            SwatchSpec::from_srgb8("cobalt_blue", 0x1D, 0x4E, 0x89),
            SwatchSpec::from_srgb8("burnt_ochre", 0x9A, 0x5B, 0x13),
            SwatchSpec::from_srgb8("royal_plum", 0x64, 0x2B, 0x73),
            SwatchSpec::from_srgb8("deep_teal", 0x0F, 0x6B, 0x72),
            SwatchSpec::from_srgb8("slate_neutral", 0x4B, 0x55, 0x63),
            SwatchSpec::from_srgb8("obsidian_black", 0x18, 0x1A, 0x1E),
        ];
        Self {
            sheet_name: "studio_proof_v1".to_owned(),
            width: 320,
            height: 224,
            columns: 4,
            margin_px: 20,
            cell_gap_px: 8,
            background_srgb: [24, 26, 30],
            contrast_reference_srgb: [255, 255, 255],
            working_space: WorkingSpace::LinearSrgb,
            view_transform: ViewTransform::IdentityDisplaySrgb,
            exposure_stops: 0.0,
            raster_brightness: 0.0,
            raster_contrast: 1.0,
            delta_e_metric: DeltaEMetric::Ciede2000,
            max_delta_e: 2.0,
            min_wcag_contrast: 4.5,
            wcag_text_size: TextSize::Normal,
            require_in_gamut: true,
            overlay_stroke_width: 1.5,
            swatches,
        }
    }
}

/// Fail-closed error returned by [`run_image_color_sheet_bridge`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageColorSheetError {
    /// Sheet name is empty, too long, or not a safe single path component.
    InvalidSheetName(String),
    /// A swatch name is empty, too long, or contains disallowed characters.
    InvalidSwatchName { index: usize, reason: String },
    /// Two swatches share the same identifier.
    DuplicateSwatchName(String),
    /// Sheet dimensions or layout leave invalid/undersized swatch cells.
    InvalidDimensions {
        width: u32,
        height: u32,
        reason: String,
    },
    /// A numeric or structural parameter is non-finite or out of bounds.
    InvalidParameter { field: &'static str, reason: String },
    /// Raster tile composition, adjustment, or histogram evaluation failed.
    Raster(String),
    /// Color pipeline or metric evaluation failed.
    Color(String),
    /// Vector2D SVG parse or render failed.
    Vector(String),
    /// PNG encoding failed.
    Encode(String),
    /// JSON compliance report serialization failed.
    Report(String),
    /// Filesystem validation, staging, or atomic rename failed.
    Io(String),
    /// AssetDb registration or dependency graph validation failed.
    AssetDb(String),
}

impl fmt::Display for ImageColorSheetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSheetName(m) => write!(f, "invalid sheet name: {m}"),
            Self::InvalidSwatchName { index, reason } => {
                write!(f, "invalid swatch name at index {index}: {reason}")
            }
            Self::DuplicateSwatchName(n) => write!(f, "duplicate swatch name: '{n}'"),
            Self::InvalidDimensions {
                width,
                height,
                reason,
            } => write!(
                f,
                "invalid proof sheet dimensions {width}x{height}: {reason}"
            ),
            Self::InvalidParameter { field, reason } => {
                write!(f, "invalid parameter {field}: {reason}")
            }
            Self::Raster(m) => write!(f, "raster processing error: {m}"),
            Self::Color(m) => write!(f, "color validation error: {m}"),
            Self::Vector(m) => write!(f, "vector2d overlay error: {m}"),
            Self::Encode(m) => write!(f, "PNG encode error: {m}"),
            Self::Report(m) => write!(f, "report serialization error: {m}"),
            Self::Io(m) => write!(f, "I/O error: {m}"),
            Self::AssetDb(m) => write!(f, "asset database error: {m}"),
        }
    }
}

impl std::error::Error for ImageColorSheetError {}

/// Bounding rectangle of a swatch cell on the proof sheet canvas.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SwatchRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// Summary statistics computed from a 256-bin `raster::histogram::Histogram`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ChannelHistogramSummary {
    pub min: u8,
    pub max: u8,
    pub mean: f64,
    pub p05: u8,
    pub median: u8,
    pub p95: u8,
}

/// Luminance and RGB channel statistics for the color-managed raster chart.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RasterHistogramStats {
    pub pixel_count: u64,
    pub luma: ChannelHistogramSummary,
    pub otsu_threshold: u8,
    pub red: ChannelHistogramSummary,
    pub green: ChannelHistogramSummary,
    pub blue: ChannelHistogramSummary,
}

/// Per-swatch color validation and compliance record.
#[derive(Debug, Clone, PartialEq)]
pub struct SwatchAudit {
    pub index: usize,
    pub name: String,
    pub rect: SwatchRect,
    pub reference_linear_rgb: [f32; 3],
    pub reference_srgb8: [u8; 3],
    pub sample_srgb8: [u8; 3],
    pub reference_lab: [f64; 3],
    pub sample_lab: [f64; 3],
    pub in_srgb_gamut: bool,
    pub gamut_clip_distance: f64,
    pub delta_e76: f64,
    pub delta_e94: f64,
    pub delta_e2000: f64,
    pub delta_e_primary: f64,
    pub delta_e_pass: bool,
    pub relative_luminance: f64,
    pub wcag_contrast: f64,
    pub wcag_conformance: Conformance,
    pub wcag_pass: bool,
    pub compliant: bool,
    pub used_measured_override: bool,
}

/// Aggregate compliance summary across all swatches.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ComplianceSummary {
    pub total_swatches: usize,
    pub passed_swatches: usize,
    pub failed_swatches: usize,
    pub delta_e_pass_count: usize,
    pub wcag_pass_count: usize,
    pub in_gamut_count: usize,
    pub max_observed_delta_e: f64,
    pub mean_delta_e: f64,
    pub min_observed_wcag_contrast: f64,
    pub mean_wcag_contrast: f64,
    pub all_compliant: bool,
}

/// Metadata for one written and registered proof-sheet artifact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SheetArtifactRecord {
    pub kind: SheetArtifactKind,
    pub file_name: String,
    pub path: PathBuf,
    pub uri: String,
    pub asset_id: AssetId,
    pub sha256: String,
    pub byte_len: usize,
}

/// Structured result returned by [`run_image_color_sheet_bridge`].
#[derive(Debug, Clone, PartialEq)]
pub struct ImageColorSheetReport {
    pub sheet_name: String,
    pub width: u32,
    pub height: u32,
    pub sheet_dir: PathBuf,
    pub pipeline_view_id: String,
    pub pipeline_config_hash: String,
    pub delta_e_metric: DeltaEMetric,
    pub raster_histogram: RasterHistogramStats,
    pub proof_luma_histogram: ChannelHistogramSummary,
    pub swatches: Vec<SwatchAudit>,
    pub compliance: ComplianceSummary,
    pub artifacts: Vec<SheetArtifactRecord>,
    pub proof_png: Vec<u8>,
    pub proof_pixel_sha256: String,
    pub overlay_svg: String,
    pub audit_csv: String,
    pub report_json: String,
}

impl ImageColorSheetReport {
    /// Returns the registered artifact record for `kind`.
    #[must_use]
    pub fn artifact(&self, kind: SheetArtifactKind) -> Option<&SheetArtifactRecord> {
        self.artifacts.iter().find(|a| a.kind == kind)
    }
}

/// `AssetDb` URI prefix for all artifacts emitted for `sheet_name`.
#[must_use]
pub fn sheet_uri_prefix(sheet_name: &str) -> String {
    format!("color_sheet://proof/{sheet_name}")
}

fn artifact_uri(prefix: &str, kind: SheetArtifactKind) -> String {
    format!("{prefix}/{}", kind.file_name())
}

fn validate_safe_identifier(name: &str, max_len: usize, check_windows: bool) -> Result<(), String> {
    if name.is_empty() {
        return Err("must not be empty".to_owned());
    }
    if name.len() > max_len {
        return Err(format!("longer than {max_len} bytes"));
    }
    if name.starts_with('.') {
        return Err("must not start with '.' (hidden files, '.', '..')".to_owned());
    }
    if name.contains("..") {
        return Err("must not contain '..'".to_owned());
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    {
        return Err("only ASCII letters, digits, '_', '-' and '.' are allowed".to_owned());
    }
    if name.ends_with('.') {
        return Err("must not end with '.' (Windows strips trailing dots)".to_owned());
    }
    if check_windows {
        let stem = name.split('.').next().unwrap_or(name);
        if WINDOWS_RESERVED_NAMES
            .iter()
            .any(|r| r.eq_ignore_ascii_case(stem))
        {
            return Err(
                "must not be a Windows reserved device name (CON, PRN, AUX, NUL, COM1-9, LPT1-9)"
                    .to_owned(),
            );
        }
    }
    Ok(())
}

/// Validates a proof sheet name as a safe single path component across Linux and Windows.
pub fn validate_sheet_name(name: &str) -> Result<(), ImageColorSheetError> {
    validate_safe_identifier(name, MAX_SHEET_NAME_LEN, true)
        .map_err(ImageColorSheetError::InvalidSheetName)
}

/// Validated grid layout computed from [`ImageColorSheetSpec`].
struct GridLayout {
    rows: u32,
    origin_x: u32,
    origin_y: u32,
    grid_w: u32,
    grid_h: u32,
    cell_w: u32,
    cell_h: u32,
    rects: Vec<SwatchRect>,
}

fn compute_grid_layout(spec: &ImageColorSheetSpec) -> Result<GridLayout, ImageColorSheetError> {
    if !(MIN_SHEET_DIM..=MAX_SHEET_DIM).contains(&spec.width)
        || !(MIN_SHEET_DIM..=MAX_SHEET_DIM).contains(&spec.height)
    {
        return Err(ImageColorSheetError::InvalidDimensions {
            width: spec.width,
            height: spec.height,
            reason: format!("width and height must be in {MIN_SHEET_DIM}..={MAX_SHEET_DIM}"),
        });
    }
    if !(MIN_MARGIN_PX..=MAX_MARGIN_PX).contains(&spec.margin_px) {
        return Err(ImageColorSheetError::InvalidParameter {
            field: "margin_px",
            reason: format!(
                "{} must be in {MIN_MARGIN_PX}..={MAX_MARGIN_PX}",
                spec.margin_px
            ),
        });
    }
    if spec.cell_gap_px > MAX_CELL_GAP_PX {
        return Err(ImageColorSheetError::InvalidParameter {
            field: "cell_gap_px",
            reason: format!("{} must be in 0..={MAX_CELL_GAP_PX}", spec.cell_gap_px),
        });
    }
    if spec.swatches.is_empty() || spec.swatches.len() > MAX_SWATCHES {
        return Err(ImageColorSheetError::InvalidParameter {
            field: "swatches",
            reason: format!(
                "count {} must be in 1..={MAX_SWATCHES}",
                spec.swatches.len()
            ),
        });
    }
    let swatch_count = spec.swatches.len() as u32;
    if spec.columns == 0 || spec.columns > MAX_COLUMNS || spec.columns > swatch_count {
        return Err(ImageColorSheetError::InvalidParameter {
            field: "columns",
            reason: format!(
                "{} must be in 1..={} (and <= {MAX_COLUMNS})",
                spec.columns, swatch_count
            ),
        });
    }
    let rows = swatch_count.div_ceil(spec.columns);
    let twice_margin = spec.margin_px.saturating_mul(2);
    let Some(inner_w) = spec.width.checked_sub(twice_margin) else {
        return Err(ImageColorSheetError::InvalidDimensions {
            width: spec.width,
            height: spec.height,
            reason: "margin_px leaves no horizontal interior space".to_owned(),
        });
    };
    let Some(inner_h) = spec.height.checked_sub(twice_margin) else {
        return Err(ImageColorSheetError::InvalidDimensions {
            width: spec.width,
            height: spec.height,
            reason: "margin_px leaves no vertical interior space".to_owned(),
        });
    };
    let total_gap_x = spec.cell_gap_px.saturating_mul(spec.columns - 1);
    let total_gap_y = spec.cell_gap_px.saturating_mul(rows - 1);
    let Some(avail_w) = inner_w.checked_sub(total_gap_x) else {
        return Err(ImageColorSheetError::InvalidDimensions {
            width: spec.width,
            height: spec.height,
            reason: "horizontal gaps exceed available inner width".to_owned(),
        });
    };
    let Some(avail_h) = inner_h.checked_sub(total_gap_y) else {
        return Err(ImageColorSheetError::InvalidDimensions {
            width: spec.width,
            height: spec.height,
            reason: "vertical gaps exceed available inner height".to_owned(),
        });
    };
    let cell_w = avail_w / spec.columns;
    let cell_h = avail_h / rows;
    if cell_w < MIN_CELL_PX || cell_h < MIN_CELL_PX {
        return Err(ImageColorSheetError::InvalidDimensions {
            width: spec.width,
            height: spec.height,
            reason: format!(
                "grid {}x{} leaves {}x{} px per swatch, minimum is {MIN_CELL_PX}x{MIN_CELL_PX}",
                spec.columns, rows, cell_w, cell_h
            ),
        });
    }
    let grid_w = cell_w * spec.columns + total_gap_x;
    let grid_h = cell_h * rows + total_gap_y;
    let origin_x = spec.margin_px + (inner_w - grid_w) / 2;
    let origin_y = spec.margin_px + (inner_h - grid_h) / 2;
    let mut rects = Vec::with_capacity(spec.swatches.len());
    for i in 0..swatch_count {
        let col = i % spec.columns;
        let row = i / spec.columns;
        rects.push(SwatchRect {
            x: origin_x + col * (cell_w + spec.cell_gap_px),
            y: origin_y + row * (cell_h + spec.cell_gap_px),
            width: cell_w,
            height: cell_h,
        });
    }
    Ok(GridLayout {
        rows,
        origin_x,
        origin_y,
        grid_w,
        grid_h,
        cell_w,
        cell_h,
        rects,
    })
}

fn check_f64_range(
    field: &'static str,
    v: f64,
    min: f64,
    min_exclusive: bool,
    max: f64,
) -> Result<(), ImageColorSheetError> {
    let lower_ok = if min_exclusive { v > min } else { v >= min };
    if v.is_finite() && lower_ok && v <= max {
        Ok(())
    } else {
        let open = if min_exclusive { "(" } else { "[" };
        Err(ImageColorSheetError::InvalidParameter {
            field,
            reason: format!("{v} must be finite and in {open}{min}, {max}]"),
        })
    }
}

fn check_f32_range(
    field: &'static str,
    v: f32,
    min: f32,
    max: f32,
) -> Result<(), ImageColorSheetError> {
    if v.is_finite() && (min..=max).contains(&v) {
        Ok(())
    } else {
        Err(ImageColorSheetError::InvalidParameter {
            field,
            reason: format!("{v} must be finite and in [{min}, {max}]"),
        })
    }
}

/// Fail-closed validation of every field in [`ImageColorSheetSpec`].
pub fn validate_spec(spec: &ImageColorSheetSpec) -> Result<(), ImageColorSheetError> {
    validate_sheet_name(&spec.sheet_name)?;
    let _layout = compute_grid_layout(spec)?;

    check_f64_range(
        "exposure_stops",
        spec.exposure_stops,
        MIN_EXPOSURE_STOPS,
        false,
        MAX_EXPOSURE_STOPS,
    )?;
    check_f32_range(
        "raster_brightness",
        spec.raster_brightness,
        MIN_RASTER_BRIGHTNESS,
        MAX_RASTER_BRIGHTNESS,
    )?;
    check_f32_range(
        "raster_contrast",
        spec.raster_contrast,
        0.0,
        MAX_RASTER_CONTRAST,
    )?;
    check_f64_range(
        "max_delta_e",
        spec.max_delta_e,
        0.0,
        true,
        MAX_DELTA_E_THRESHOLD,
    )?;
    check_f64_range(
        "min_wcag_contrast",
        spec.min_wcag_contrast,
        MIN_CONTRAST_RATIO,
        false,
        MAX_CONTRAST_RATIO,
    )?;
    check_f32_range(
        "overlay_stroke_width",
        spec.overlay_stroke_width,
        MIN_STROKE_WIDTH,
        MAX_STROKE_WIDTH,
    )?;

    let mut seen = BTreeSet::new();
    for (index, swatch) in spec.swatches.iter().enumerate() {
        validate_safe_identifier(&swatch.name, MAX_SWATCH_NAME_LEN, false)
            .map_err(|reason| ImageColorSheetError::InvalidSwatchName { index, reason })?;
        if !seen.insert(swatch.name.as_str()) {
            return Err(ImageColorSheetError::DuplicateSwatchName(
                swatch.name.clone(),
            ));
        }
        for c in swatch.reference_linear_rgb {
            check_f32_range(
                "swatches.reference_linear_rgb",
                c,
                MIN_LINEAR_RGB,
                MAX_LINEAR_RGB,
            )?;
        }
        if let Some(measured) = swatch.measured_srgb {
            for c in measured {
                check_f32_range("swatches.measured_srgb", c, 0.0, 1.0)?;
            }
        }
    }
    Ok(())
}

fn working_to_linear_srgb(rgb: [f32; 3], ws: WorkingSpace) -> [f64; 3] {
    let r = f64::from(rgb[0]);
    let g = f64::from(rgb[1]);
    let b = f64::from(rgb[2]);
    match ws {
        WorkingSpace::LinearSrgb => [r, g, b],
        WorkingSpace::AcesCg => [
            ACESCG_TO_LIN_SRGB[0][0] * r
                + ACESCG_TO_LIN_SRGB[0][1] * g
                + ACESCG_TO_LIN_SRGB[0][2] * b,
            ACESCG_TO_LIN_SRGB[1][0] * r
                + ACESCG_TO_LIN_SRGB[1][1] * g
                + ACESCG_TO_LIN_SRGB[1][2] * b,
            ACESCG_TO_LIN_SRGB[2][0] * r
                + ACESCG_TO_LIN_SRGB[2][1] * g
                + ACESCG_TO_LIN_SRGB[2][2] * b,
        ],
    }
}

fn quantize_unit_f64(v: f64) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round().clamp(0.0, 255.0) as u8
}

fn quantize_unit_f32(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round().clamp(0.0, 255.0) as u8
}

fn clean_zero(v: f64) -> f64 {
    if v.abs() < 1e-12 { 0.0 } else { v }
}

fn clean_zero_f32(v: f32) -> f32 {
    if v.abs() < 1e-6 { 0.0 } else { v }
}

/// Builds the tiled `raster::layer::Document` with a linear background layer and swatch chart layer,
/// optionally runs `raster::adjust::Adjustment::BrightnessContrast`, and composites it into a flat
/// linear `RGBA32F` buffer ready for `color::ColorPipeline`.
fn build_raster_chart_linear(
    spec: &ImageColorSheetSpec,
    layout: &GridLayout,
) -> Result<Vec<[f32; 4]>, ImageColorSheetError> {
    let width = spec.width;
    let height = spec.height;
    let tile_cols = width.div_ceil(TILE_SIZE as u32);
    let tile_rows = height.div_ceil(TILE_SIZE as u32);

    let bg_lin = [
        srgb_to_linear_f32(f32::from(spec.background_srgb[0]) / 255.0).clamp(0.0, 1.0),
        srgb_to_linear_f32(f32::from(spec.background_srgb[1]) / 255.0).clamp(0.0, 1.0),
        srgb_to_linear_f32(f32::from(spec.background_srgb[2]) / 255.0).clamp(0.0, 1.0),
        1.0_f32,
    ];

    let mut bg_store = TileStore::new();
    let mut swatch_store = TileStore::new();

    let needs_adjust =
        spec.raster_brightness != 0.0 || (spec.raster_contrast - 1.0).abs() > f32::EPSILON;
    let adjustment = Adjustment::BrightnessContrast {
        brightness: spec.raster_brightness,
        contrast: spec.raster_contrast,
    };

    for ty in 0..tile_rows {
        let base_y = ty * (TILE_SIZE as u32);
        for tx in 0..tile_cols {
            let base_x = tx * (TILE_SIZE as u32);
            let mut bg_pixels = vec![[0.0_f32; 4]; TILE_PIXEL_COUNT];
            let mut sw_pixels = vec![[0.0_f32; 4]; TILE_PIXEL_COUNT];
            let mut has_swatch = false;

            let max_ly = (height - base_y).min(TILE_SIZE as u32) as usize;
            let max_lx = (width - base_x).min(TILE_SIZE as u32) as usize;
            for ly in 0..max_ly {
                let row_off = ly * TILE_SIZE;
                for lx in 0..max_lx {
                    bg_pixels[row_off + lx] = bg_lin;
                }
            }

            for (swatch, rect) in spec.swatches.iter().zip(&layout.rects) {
                let x0 = rect.x.max(base_x);
                let y0 = rect.y.max(base_y);
                let x1 = (rect.x + rect.width)
                    .min(base_x + TILE_SIZE as u32)
                    .min(width);
                let y1 = (rect.y + rect.height)
                    .min(base_y + TILE_SIZE as u32)
                    .min(height);
                if x0 >= x1 || y0 >= y1 {
                    continue;
                }
                has_swatch = true;
                let clamped = [
                    swatch.reference_linear_rgb[0].clamp(0.0, 1.0),
                    swatch.reference_linear_rgb[1].clamp(0.0, 1.0),
                    swatch.reference_linear_rgb[2].clamp(0.0, 1.0),
                    1.0_f32,
                ];
                for py in y0..y1 {
                    let row_off = ((py - base_y) as usize) * TILE_SIZE;
                    for px in x0..x1 {
                        sw_pixels[row_off + (px - base_x) as usize] = clamped;
                    }
                }
            }

            let bg_tile = Tile::from_pixels(bg_pixels)
                .map_err(|e| ImageColorSheetError::Raster(format!("background tile: {e}")))?;
            bg_store.write_tile(tx as i32, ty as i32, bg_tile);

            if has_swatch {
                let sw_tile = Tile::from_pixels(sw_pixels)
                    .map_err(|e| ImageColorSheetError::Raster(format!("swatch tile: {e}")))?;
                let final_tile = if needs_adjust {
                    adjustment.apply(&sw_tile).map_err(|e| {
                        ImageColorSheetError::Raster(format!("brightness/contrast adjust: {e}"))
                    })?
                } else {
                    sw_tile
                };
                swatch_store.write_tile(tx as i32, ty as i32, final_tile);
            }
        }
    }

    let mut doc = Document::new(width, height)
        .map_err(|e| ImageColorSheetError::Raster(format!("document init: {e}")))?;
    let bg_layer = Layer::new(bg_store, 1.0, BlendMode::Normal, None)
        .map_err(|e| ImageColorSheetError::Raster(format!("background layer: {e}")))?;
    let sw_layer = Layer::new(swatch_store, 1.0, BlendMode::Normal, None)
        .map_err(|e| ImageColorSheetError::Raster(format!("swatch layer: {e}")))?;
    doc.push_layer(bg_layer);
    doc.push_layer(sw_layer);

    let composited = composite_document(&doc)
        .map_err(|e| ImageColorSheetError::Raster(format!("composite document: {e}")))?;

    let pixel_count = (width as usize)
        .checked_mul(height as usize)
        .ok_or_else(|| ImageColorSheetError::Raster("canvas pixel count overflow".to_owned()))?;
    let mut out = vec![bg_lin; pixel_count];

    for ty in 0..tile_rows {
        let base_y = ty * (TILE_SIZE as u32);
        let max_ly = (height - base_y).min(TILE_SIZE as u32) as usize;
        for tx in 0..tile_cols {
            let base_x = tx * (TILE_SIZE as u32);
            let max_lx = (width - base_x).min(TILE_SIZE as u32) as usize;
            let Some(tile) = composited.tile_at(tx as i32, ty as i32) else {
                continue;
            };
            let tile_px = tile.pixels();
            for ly in 0..max_ly {
                let dst_y = base_y as usize + ly;
                let dst_row = dst_y * (width as usize) + base_x as usize;
                let src_row = ly * TILE_SIZE;
                for lx in 0..max_lx {
                    let p = tile_px[src_row + lx];
                    // Unpremultiply safely (alpha is 1.0 across opaque canvas).
                    let a = p[3];
                    out[dst_row + lx] = if a > 0.0 {
                        [p[0] / a, p[1] / a, p[2] / a, a]
                    } else {
                        [0.0, 0.0, 0.0, 0.0]
                    };
                }
            }
        }
    }

    Ok(out)
}

fn summarize_histogram(h: &Histogram) -> Result<ChannelHistogramSummary, ImageColorSheetError> {
    let (min, max) = h.min_max();
    let p05 = h
        .percentile(5.0)
        .map_err(|e| ImageColorSheetError::Raster(format!("histogram p05: {e}")))?;
    let median = h
        .percentile(50.0)
        .map_err(|e| ImageColorSheetError::Raster(format!("histogram median: {e}")))?;
    let p95 = h
        .percentile(95.0)
        .map_err(|e| ImageColorSheetError::Raster(format!("histogram p95: {e}")))?;
    Ok(ChannelHistogramSummary {
        min,
        max,
        mean: clean_zero(h.mean()),
        p05,
        median,
        p95,
    })
}

fn compute_raster_histograms(rgba: &[u8]) -> Result<RasterHistogramStats, ImageColorSheetError> {
    let luma_hist = Histogram::from_rgba8_luma(rgba)
        .map_err(|e| ImageColorSheetError::Raster(format!("luma histogram: {e}")))?;
    let pixel_count = luma_hist.total;
    let mut r_ch = Vec::with_capacity(pixel_count as usize);
    let mut g_ch = Vec::with_capacity(pixel_count as usize);
    let mut b_ch = Vec::with_capacity(pixel_count as usize);
    for px in rgba.as_chunks::<4>().0 {
        r_ch.push(px[0]);
        g_ch.push(px[1]);
        b_ch.push(px[2]);
    }
    let r_hist = Histogram::from_u8(&r_ch)
        .map_err(|e| ImageColorSheetError::Raster(format!("red histogram: {e}")))?;
    let g_hist = Histogram::from_u8(&g_ch)
        .map_err(|e| ImageColorSheetError::Raster(format!("green histogram: {e}")))?;
    let b_hist = Histogram::from_u8(&b_ch)
        .map_err(|e| ImageColorSheetError::Raster(format!("blue histogram: {e}")))?;

    Ok(RasterHistogramStats {
        pixel_count,
        luma: summarize_histogram(&luma_hist)?,
        otsu_threshold: otsu_threshold(&luma_hist),
        red: summarize_histogram(&r_hist)?,
        green: summarize_histogram(&g_hist)?,
        blue: summarize_histogram(&b_hist)?,
    })
}

fn conformance_str(c: Conformance) -> &'static str {
    match c {
        Conformance::Fail => "Fail",
        Conformance::AaLarge => "AA_Large",
        Conformance::Aa => "AA",
        Conformance::Aaa => "AAA",
    }
}

fn working_space_str(ws: WorkingSpace) -> &'static str {
    match ws {
        WorkingSpace::LinearSrgb => "linear_srgb",
        WorkingSpace::AcesCg => "acescg",
    }
}

fn view_transform_str(vt: ViewTransform) -> &'static str {
    match vt {
        ViewTransform::IdentityDisplaySrgb => "identity_display_srgb",
        ViewTransform::KhronosPbrNeutral => "khronos_pbr_neutral",
        ViewTransform::AgxPunchy => "agx_punchy",
    }
}

fn text_size_str(ts: TextSize) -> &'static str {
    match ts {
        TextSize::Normal => "normal",
        TextSize::Large => "large",
    }
}

fn evaluate_swatches(
    spec: &ImageColorSheetSpec,
    layout: &GridLayout,
    managed_srgb_f32: &[[f32; 4]],
    managed_rgba8: &mut [u8],
) -> Result<(Vec<SwatchAudit>, ComplianceSummary), ImageColorSheetError> {
    let contrast_ref = Srgb8::new(
        spec.contrast_reference_srgb[0],
        spec.contrast_reference_srgb[1],
        spec.contrast_reference_srgb[2],
    );
    let width = spec.width as usize;

    let mut audits = Vec::with_capacity(spec.swatches.len());
    let mut passed_swatches = 0usize;
    let mut delta_e_pass_count = 0usize;
    let mut wcag_pass_count = 0usize;
    let mut in_gamut_count = 0usize;
    let mut max_observed_delta_e = 0.0_f64;
    let mut sum_delta_e = 0.0_f64;
    let mut min_observed_wcag_contrast = MAX_CONTRAST_RATIO;
    let mut sum_wcag_contrast = 0.0_f64;

    for (index, (swatch, &rect)) in spec.swatches.iter().zip(&layout.rects).enumerate() {
        let lin_srgb = working_to_linear_srgb(swatch.reference_linear_rgb, spec.working_space);
        let in_srgb_gamut = lin_srgb.iter().all(|&c| (0.0..=1.0).contains(&c));
        let clip_dx = lin_srgb[0] - lin_srgb[0].clamp(0.0, 1.0);
        let clip_dy = lin_srgb[1] - lin_srgb[1].clamp(0.0, 1.0);
        let clip_dz = lin_srgb[2] - lin_srgb[2].clamp(0.0, 1.0);
        let gamut_clip_distance =
            clean_zero((clip_dx * clip_dx + clip_dy * clip_dy + clip_dz * clip_dz).sqrt());

        let ref_srgb_f64 = [
            linear_to_srgb_f64(lin_srgb[0].clamp(0.0, 1.0)),
            linear_to_srgb_f64(lin_srgb[1].clamp(0.0, 1.0)),
            linear_to_srgb_f64(lin_srgb[2].clamp(0.0, 1.0)),
        ];
        let ref_srgb8 = [
            quantize_unit_f64(ref_srgb_f64[0]),
            quantize_unit_f64(ref_srgb_f64[1]),
            quantize_unit_f64(ref_srgb_f64[2]),
        ];

        let (sample_srgb_f64, sample_srgb8, used_measured_override) =
            if let Some(measured) = swatch.measured_srgb {
                let srgb8 = [
                    quantize_unit_f32(measured[0]),
                    quantize_unit_f32(measured[1]),
                    quantize_unit_f32(measured[2]),
                ];
                // Paint split right half of the swatch cell with the externally measured color.
                let split_x = rect.x + rect.width / 2;
                for py in rect.y..(rect.y + rect.height) {
                    for px in split_x..(rect.x + rect.width) {
                        let off = (py as usize * width + px as usize) * 4;
                        managed_rgba8[off] = srgb8[0];
                        managed_rgba8[off + 1] = srgb8[1];
                        managed_rgba8[off + 2] = srgb8[2];
                        managed_rgba8[off + 3] = 255;
                    }
                }
                (
                    [
                        f64::from(measured[0]),
                        f64::from(measured[1]),
                        f64::from(measured[2]),
                    ],
                    srgb8,
                    true,
                )
            } else {
                let cx = (rect.x + rect.width / 2) as usize;
                let cy = (rect.y + rect.height / 2) as usize;
                let px_f = managed_srgb_f32[cy * width + cx];
                let off = (cy * width + cx) * 4;
                let srgb8 = [
                    managed_rgba8[off],
                    managed_rgba8[off + 1],
                    managed_rgba8[off + 2],
                ];
                (
                    [
                        f64::from(px_f[0].clamp(0.0, 1.0)),
                        f64::from(px_f[1].clamp(0.0, 1.0)),
                        f64::from(px_f[2].clamp(0.0, 1.0)),
                    ],
                    srgb8,
                    false,
                )
            };

        let ref_lab: Lab = srgb_to_lab_d65(ref_srgb_f64);
        let sample_lab: Lab = srgb_to_lab_d65(sample_srgb_f64);
        if !ref_lab.is_finite() || !sample_lab.is_finite() {
            return Err(ImageColorSheetError::Color(format!(
                "non-finite CIELAB coordinate for swatch '{}'",
                swatch.name
            )));
        }
        let de76 = delta_e76(ref_lab, sample_lab);
        let cie94_app = match spec.delta_e_metric {
            DeltaEMetric::Cie94Textiles => Cie94App::Textiles,
            _ => Cie94App::Graphics,
        };
        let de94 = delta_e94(ref_lab, sample_lab, cie94_app);
        let de2000 = delta_e2000(ref_lab, sample_lab, 1.0, 1.0, 1.0);
        if !de76.is_finite() || !de94.is_finite() || !de2000.is_finite() {
            return Err(ImageColorSheetError::Color(format!(
                "non-finite Delta-E for swatch '{}'",
                swatch.name
            )));
        }
        let delta_e_primary = clean_zero(match spec.delta_e_metric {
            DeltaEMetric::Cie76 => de76,
            DeltaEMetric::Cie94Graphics | DeltaEMetric::Cie94Textiles => de94,
            DeltaEMetric::Ciede2000 => de2000,
        });
        let delta_e_pass = delta_e_primary <= spec.max_delta_e;

        let sample_wcag_rgb = Srgb8::new(sample_srgb8[0], sample_srgb8[1], sample_srgb8[2]);
        let rel_lum = clean_zero(relative_luminance(sample_wcag_rgb));
        let wcag_ratio = contrast_ratio(sample_wcag_rgb, contrast_ref);
        let wcag_conf = conformance(wcag_ratio, spec.wcag_text_size).map_err(|e| {
            ImageColorSheetError::Color(format!(
                "WCAG conformance error for swatch '{}': {e}",
                swatch.name
            ))
        })?;
        let wcag_pass = wcag_ratio >= spec.min_wcag_contrast;

        let compliant = delta_e_pass && wcag_pass && (!spec.require_in_gamut || in_srgb_gamut);
        if compliant {
            passed_swatches += 1;
        }
        if delta_e_pass {
            delta_e_pass_count += 1;
        }
        if wcag_pass {
            wcag_pass_count += 1;
        }
        if in_srgb_gamut {
            in_gamut_count += 1;
        }
        if delta_e_primary > max_observed_delta_e {
            max_observed_delta_e = delta_e_primary;
        }
        sum_delta_e += delta_e_primary;
        if wcag_ratio < min_observed_wcag_contrast {
            min_observed_wcag_contrast = wcag_ratio;
        }
        sum_wcag_contrast += wcag_ratio;

        audits.push(SwatchAudit {
            index,
            name: swatch.name.clone(),
            rect,
            reference_linear_rgb: swatch.reference_linear_rgb,
            reference_srgb8: ref_srgb8,
            sample_srgb8,
            reference_lab: [
                clean_zero(ref_lab.l),
                clean_zero(ref_lab.a),
                clean_zero(ref_lab.b),
            ],
            sample_lab: [
                clean_zero(sample_lab.l),
                clean_zero(sample_lab.a),
                clean_zero(sample_lab.b),
            ],
            in_srgb_gamut,
            gamut_clip_distance,
            delta_e76: clean_zero(de76),
            delta_e94: clean_zero(de94),
            delta_e2000: clean_zero(de2000),
            delta_e_primary,
            delta_e_pass,
            relative_luminance: rel_lum,
            wcag_contrast: wcag_ratio,
            wcag_conformance: wcag_conf,
            wcag_pass,
            compliant,
            used_measured_override,
        });
    }

    let total = audits.len();
    let failed_swatches = total - passed_swatches;
    let denom = total.max(1) as f64;
    let summary = ComplianceSummary {
        total_swatches: total,
        passed_swatches,
        failed_swatches,
        delta_e_pass_count,
        wcag_pass_count,
        in_gamut_count,
        max_observed_delta_e: clean_zero(max_observed_delta_e),
        mean_delta_e: clean_zero(sum_delta_e / denom),
        min_observed_wcag_contrast,
        mean_wcag_contrast: sum_wcag_contrast / denom,
        all_compliant: failed_swatches == 0,
    };

    Ok((audits, summary))
}

fn fmt_svg_f32(v: f32) -> String {
    format!("{:.2}", clean_zero_f32(v))
}

/// Emits a deterministic SVG 1.1 subset vector overlay compatible with `vector2d::svg::parse_svg`.
fn build_overlay_svg(
    spec: &ImageColorSheetSpec,
    layout: &GridLayout,
    audits: &[SwatchAudit],
    compliance: &ComplianceSummary,
    pipeline_view_id: &str,
    pipeline_config_hash: &str,
) -> String {
    let w = spec.width as f32;
    let h = spec.height as f32;
    let sw = spec.overlay_stroke_width;
    let margin = spec.margin_px as f32;

    // Pick contrasting frame ink based on background luminance.
    let bg_lum = relative_luminance(Srgb8::new(
        spec.background_srgb[0],
        spec.background_srgb[1],
        spec.background_srgb[2],
    ));
    let frame_hex = if bg_lum < 0.35 { "#D1D5DB" } else { "#1F2937" };
    let subtle_hex = if bg_lum < 0.35 { "#6B7280" } else { "#9CA3AF" };
    let pass_hex = "#22C55E";
    let fail_hex = "#EF4444";
    let warn_hex = "#F59E0B";
    let gamut_ok_hex = "#38BDF8";

    let mut svg = String::with_capacity(4096);
    svg.push_str(&format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" version=\"1.1\" width=\"{}\" height=\"{}\" viewBox=\"0 0 {} {}\">\n",
        spec.width, spec.height, spec.width, spec.height
    ));
    svg.push_str(&format!(
        "  <!-- sheet={} view={} hash={} metric={} compliant={}/{} -->\n",
        spec.sheet_name,
        pipeline_view_id,
        &pipeline_config_hash[..16.min(pipeline_config_hash.len())],
        spec.delta_e_metric.as_str(),
        compliance.passed_swatches,
        compliance.total_swatches
    ));

    // Outer proof border & grid enclosure.
    let border_inset = (margin * 0.25).clamp(1.0, 8.0);
    svg.push_str("  <g id=\"proof_frame\">\n");
    svg.push_str(&format!(
        "    <rect id=\"outer_border\" x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" fill=\"none\" stroke=\"{frame_hex}\" stroke-width=\"{}\"/>\n",
        fmt_svg_f32(border_inset),
        fmt_svg_f32(border_inset),
        fmt_svg_f32((w - 2.0 * border_inset).max(1.0)),
        fmt_svg_f32((h - 2.0 * border_inset).max(1.0)),
        fmt_svg_f32(sw),
    ));

    let grid_pad = (spec.cell_gap_px as f32 * 0.5).clamp(1.0, (margin * 0.35).max(1.0));
    let gx = (layout.origin_x as f32 - grid_pad).max(border_inset + 1.0);
    let gy = (layout.origin_y as f32 - grid_pad).max(border_inset + 1.0);
    let gw = (layout.grid_w as f32 + 2.0 * grid_pad)
        .min(w - 2.0 * gx)
        .max(1.0);
    let gh = (layout.grid_h as f32 + 2.0 * grid_pad)
        .min(h - 2.0 * gy)
        .max(1.0);
    svg.push_str(&format!(
        "    <rect id=\"grid_border\" x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" fill=\"none\" stroke=\"{subtle_hex}\" stroke-width=\"{}\" stroke-dasharray=\"4,2\"/>\n",
        fmt_svg_f32(gx),
        fmt_svg_f32(gy),
        fmt_svg_f32(gw),
        fmt_svg_f32(gh),
        fmt_svg_f32((sw * 0.75).max(0.5)),
    ));

    // Top overall compliance status bar inside the top margin.
    let banner_h = (margin * 0.28).clamp(2.0, 6.0);
    let banner_y = (border_inset + 1.5).min((layout.origin_y as f32 - banner_h - 1.0).max(1.0));
    let banner_hex = if compliance.all_compliant {
        pass_hex
    } else {
        fail_hex
    };
    svg.push_str(&format!(
        "    <rect id=\"status_banner\" x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" fill=\"{banner_hex}\" stroke=\"none\"/>\n",
        fmt_svg_f32(layout.origin_x as f32),
        fmt_svg_f32(banner_y),
        fmt_svg_f32(layout.grid_w as f32),
        fmt_svg_f32(banner_h),
    ));
    svg.push_str("  </g>\n");

    // Four corner registration crosshairs.
    let reg_offset = (margin * 0.5).clamp(3.0, 14.0);
    let reg_arm = (margin * 0.28).clamp(2.0, 7.0);
    let reg_r = (reg_arm * 0.55).clamp(1.2, 3.5);
    let reg_sw = (sw * 0.75).max(0.5);
    let corners = [
        ("tl", reg_offset, reg_offset),
        ("tr", w - reg_offset, reg_offset),
        ("bl", reg_offset, h - reg_offset),
        ("br", w - reg_offset, h - reg_offset),
    ];
    svg.push_str("  <g id=\"registration_marks\">\n");
    for (tag, cx, cy) in corners {
        svg.push_str(&format!(
            "    <circle id=\"reg_{tag}_ring\" cx=\"{}\" cy=\"{}\" r=\"{}\" fill=\"none\" stroke=\"{frame_hex}\" stroke-width=\"{}\"/>\n",
            fmt_svg_f32(cx),
            fmt_svg_f32(cy),
            fmt_svg_f32(reg_r),
            fmt_svg_f32(reg_sw),
        ));
        svg.push_str(&format!(
            "    <line id=\"reg_{tag}_h\" x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"{frame_hex}\" stroke-width=\"{}\"/>\n",
            fmt_svg_f32((cx - reg_arm).max(0.0)),
            fmt_svg_f32(cy),
            fmt_svg_f32((cx + reg_arm).min(w)),
            fmt_svg_f32(cy),
            fmt_svg_f32(reg_sw),
        ));
        svg.push_str(&format!(
            "    <line id=\"reg_{tag}_v\" x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"{frame_hex}\" stroke-width=\"{}\"/>\n",
            fmt_svg_f32(cx),
            fmt_svg_f32((cy - reg_arm).max(0.0)),
            fmt_svg_f32(cx),
            fmt_svg_f32((cy + reg_arm).min(h)),
            fmt_svg_f32(reg_sw),
        ));
    }
    svg.push_str("  </g>\n");

    // Per-swatch frames, split dividers, compliance glyphs, indicator dots, and Delta-E meters.
    let cell_min = (layout.cell_w.min(layout.cell_h)) as f32;
    let badge_r = (cell_min * 0.14).clamp(1.8, 6.5);
    let glyph_sw = (badge_r * 0.35).clamp(0.7, 1.8);
    let dot_r = (cell_min * 0.06).clamp(1.0, 2.5);
    let meter_h = (layout.cell_h as f32 * 0.08).clamp(1.5, 3.5);

    svg.push_str("  <g id=\"swatch_annotations\">\n");
    for audit in audits {
        let rx = audit.rect.x as f32;
        let ry = audit.rect.y as f32;
        let rw = audit.rect.width as f32;
        let rh = audit.rect.height as f32;
        let status_hex = if audit.compliant { pass_hex } else { fail_hex };
        let status_tag = if audit.compliant { "pass" } else { "fail" };

        svg.push_str(&format!(
            "    <!-- swatch={} de={:.4} wcag={:.2} gamut={} status={status_tag} -->\n",
            audit.name, audit.delta_e_primary, audit.wcag_contrast, audit.in_srgb_gamut
        ));
        svg.push_str(&format!(
            "    <g id=\"swatch_{}_{}_{status_tag}\">\n",
            audit.index, audit.name
        ));

        // Swatch cell border.
        svg.push_str(&format!(
            "      <rect id=\"cell_{}\" x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" fill=\"none\" stroke=\"{}\" stroke-width=\"{}\"/>\n",
            audit.index,
            fmt_svg_f32(rx),
            fmt_svg_f32(ry),
            fmt_svg_f32(rw),
            fmt_svg_f32(rh),
            if audit.compliant { frame_hex } else { fail_hex },
            fmt_svg_f32(sw),
        ));

        // Split center line when external measured override is rendered on the right half.
        if audit.used_measured_override {
            let mid_x = rx + rw * 0.5;
            svg.push_str(&format!(
                "      <line id=\"split_{}\" x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"{frame_hex}\" stroke-width=\"{}\" stroke-dasharray=\"2,2\"/>\n",
                audit.index,
                fmt_svg_f32(mid_x),
                fmt_svg_f32(ry),
                fmt_svg_f32(mid_x),
                fmt_svg_f32(ry + rh),
                fmt_svg_f32((sw * 0.7).max(0.5)),
            ));
        }

        // Top-right pass/fail badge circle + geometric checkmark or cross glyph.
        let bcx = (rx + rw - badge_r - 2.0).max(rx + badge_r);
        let bcy = (ry + badge_r + 2.0).min(ry + rh - badge_r);
        svg.push_str(&format!(
            "      <circle id=\"badge_{}\" cx=\"{}\" cy=\"{}\" r=\"{}\" fill=\"{status_hex}\" stroke=\"#111827\" stroke-width=\"0.6\"/>\n",
            audit.index,
            fmt_svg_f32(bcx),
            fmt_svg_f32(bcy),
            fmt_svg_f32(badge_r),
        ));

        let g = badge_r * 0.55;
        if audit.compliant {
            let d = format!(
                "M {} {} L {} {} L {} {}",
                fmt_svg_f32(bcx - g),
                fmt_svg_f32(bcy),
                fmt_svg_f32(bcx - g * 0.2),
                fmt_svg_f32(bcy + g * 0.75),
                fmt_svg_f32(bcx + g),
                fmt_svg_f32(bcy - g * 0.7),
            );
            svg.push_str(&format!(
                "      <path id=\"glyph_{}\" d=\"{d}\" fill=\"none\" stroke=\"#FFFFFF\" stroke-width=\"{}\" stroke-linecap=\"round\" stroke-linejoin=\"round\"/>\n",
                audit.index,
                fmt_svg_f32(glyph_sw),
            ));
        } else {
            let d = format!(
                "M {} {} L {} {} M {} {} L {} {}",
                fmt_svg_f32(bcx - g * 0.7),
                fmt_svg_f32(bcy - g * 0.7),
                fmt_svg_f32(bcx + g * 0.7),
                fmt_svg_f32(bcy + g * 0.7),
                fmt_svg_f32(bcx + g * 0.7),
                fmt_svg_f32(bcy - g * 0.7),
                fmt_svg_f32(bcx - g * 0.7),
                fmt_svg_f32(bcy + g * 0.7),
            );
            svg.push_str(&format!(
                "      <path id=\"glyph_{}\" d=\"{d}\" fill=\"none\" stroke=\"#FFFFFF\" stroke-width=\"{}\" stroke-linecap=\"round\"/>\n",
                audit.index,
                fmt_svg_f32(glyph_sw),
            ));
        }

        // Bottom-edge Delta-E tolerance meter bar + indicator dots (when cell is tall enough).
        if rw >= 14.0 && rh >= 14.0 {
            let meter_x = rx + 2.0;
            let meter_w = (rw - 4.0).max(2.0);
            let meter_y = ry + rh - meter_h - 1.5;
            let ratio = (audit.delta_e_primary / spec.max_delta_e).clamp(0.0, 1.0) as f32;
            let fill_w = (meter_w * ratio).max(0.5);
            let bar_hex = if audit.delta_e_pass {
                pass_hex
            } else {
                fail_hex
            };
            svg.push_str(&format!(
                "      <rect id=\"meter_bg_{}\" x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" fill=\"#111827\" fill-opacity=\"0.65\" stroke=\"none\"/>\n",
                audit.index,
                fmt_svg_f32(meter_x),
                fmt_svg_f32(meter_y),
                fmt_svg_f32(meter_w),
                fmt_svg_f32(meter_h),
            ));
            svg.push_str(&format!(
                "      <rect id=\"meter_fill_{}\" x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" fill=\"{bar_hex}\" stroke=\"none\"/>\n",
                audit.index,
                fmt_svg_f32(meter_x),
                fmt_svg_f32(meter_y),
                fmt_svg_f32(fill_w),
                fmt_svg_f32(meter_h),
            ));

            let dot_y = (meter_y - dot_r - 2.0).max(ry + dot_r + 1.0);
            let de_dot_hex = if audit.delta_e_pass {
                pass_hex
            } else {
                fail_hex
            };
            let wcag_dot_hex = if audit.wcag_pass { pass_hex } else { warn_hex };
            let gamut_dot_hex = if audit.in_srgb_gamut {
                gamut_ok_hex
            } else {
                fail_hex
            };
            let spacing = (dot_r * 2.8).max(3.0);
            for (d_idx, (kind, hex)) in [
                ("de", de_dot_hex),
                ("wcag", wcag_dot_hex),
                ("gamut", gamut_dot_hex),
            ]
            .into_iter()
            .enumerate()
            {
                let dcx = rx + 2.5 + dot_r + spacing * (d_idx as f32);
                if dcx + dot_r < rx + rw - 1.0 {
                    svg.push_str(&format!(
                        "      <circle id=\"dot_{}_{kind}\" cx=\"{}\" cy=\"{}\" r=\"{}\" fill=\"{hex}\" stroke=\"#111827\" stroke-width=\"0.5\"/>\n",
                        audit.index,
                        fmt_svg_f32(dcx),
                        fmt_svg_f32(dot_y),
                        fmt_svg_f32(dot_r),
                    ));
                }
            }
        }

        svg.push_str("    </g>\n");
    }
    svg.push_str("  </g>\n");

    // Bottom margin row-count tick marks for deterministic visual calibration.
    let tick_y0 = (h - border_inset - 1.0).max(0.0);
    let tick_y1 = (h - margin * 0.65).max(0.0);
    svg.push_str("  <g id=\"calibration_ticks\">\n");
    let tick_count = spec.columns.max(layout.rows);
    for t in 0..=tick_count {
        let frac = (t as f32) / (tick_count as f32);
        let tx = layout.origin_x as f32 + layout.grid_w as f32 * frac;
        svg.push_str(&format!(
            "    <line id=\"tick_{t}\" x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"{subtle_hex}\" stroke-width=\"{}\"/>\n",
            fmt_svg_f32(tx),
            fmt_svg_f32(tick_y0),
            fmt_svg_f32(tx),
            fmt_svg_f32(tick_y1),
            fmt_svg_f32(reg_sw),
        ));
    }
    svg.push_str("  </g>\n");

    svg.push_str("</svg>\n");
    svg
}

/// Composites a premultiplied `vector2d::image::Rgba8Image` over an opaque straight RGBA8 canvas.
fn composite_overlay_over_rgba8(
    base: &[u8],
    overlay: &Rgba8Image,
) -> Result<Vec<u8>, ImageColorSheetError> {
    if base.len() != overlay.data.len() {
        return Err(ImageColorSheetError::Vector(format!(
            "overlay buffer size {} does not match raster buffer size {}",
            overlay.data.len(),
            base.len()
        )));
    }
    let mut out = base.to_vec();
    for (dst, src) in out
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(overlay.data.as_chunks::<4>().0)
    {
        let sa = src[3];
        if sa == 0 {
            continue;
        }
        if sa == 255 {
            dst[0] = src[0];
            dst[1] = src[1];
            dst[2] = src[2];
            dst[3] = 255;
            continue;
        }
        let a = f32::from(sa) / 255.0;
        let inv = 1.0 - a;
        let blend_ch = |s_premul: u8, d: u8| -> u8 {
            let v = f32::from(s_premul) / 255.0 + (f32::from(d) / 255.0) * inv;
            quantize_unit_f32(v)
        };
        dst[0] = blend_ch(src[0], dst[0]);
        dst[1] = blend_ch(src[1], dst[1]);
        dst[2] = blend_ch(src[2], dst[2]);
        dst[3] = 255;
    }
    Ok(out)
}

fn build_audit_csv(audits: &[SwatchAudit]) -> String {
    let mut csv = String::with_capacity(256 + audits.len() * 140);
    csv.push_str(
        "index,name,ref_r,ref_g,ref_b,sample_r,sample_g,sample_b,ref_l,ref_a,ref_b_lab,\
         sample_l,sample_a,sample_b_lab,in_srgb_gamut,gamut_clip_distance,delta_e76,\
         delta_e94,delta_e2000,delta_e_primary,delta_e_pass,relative_luminance,\
         wcag_contrast,wcag_conformance,wcag_pass,compliant,used_measured_override\n",
    );
    for a in audits {
        csv.push_str(&format!(
            "{},{},{},{},{},{},{},{},{:.6},{:.6},{:.6},{:.6},{:.6},{:.6},{},{:.6},{:.6},{:.6},{:.6},{:.6},{},{:.6},{:.6},{},{},{},{}\n",
            a.index,
            a.name,
            a.reference_srgb8[0],
            a.reference_srgb8[1],
            a.reference_srgb8[2],
            a.sample_srgb8[0],
            a.sample_srgb8[1],
            a.sample_srgb8[2],
            clean_zero(a.reference_lab[0]),
            clean_zero(a.reference_lab[1]),
            clean_zero(a.reference_lab[2]),
            clean_zero(a.sample_lab[0]),
            clean_zero(a.sample_lab[1]),
            clean_zero(a.sample_lab[2]),
            a.in_srgb_gamut,
            clean_zero(a.gamut_clip_distance),
            clean_zero(a.delta_e76),
            clean_zero(a.delta_e94),
            clean_zero(a.delta_e2000),
            clean_zero(a.delta_e_primary),
            a.delta_e_pass,
            clean_zero(a.relative_luminance),
            clean_zero(a.wcag_contrast),
            conformance_str(a.wcag_conformance),
            a.wcag_pass,
            a.compliant,
            a.used_measured_override,
        ));
    }
    csv
}

fn jstr(s: &str) -> JsonValue {
    JsonValue::String(s.to_owned())
}

fn jint(v: usize) -> JsonValue {
    JsonValue::Int(i64::try_from(v).unwrap_or(i64::MAX))
}

fn ju64(v: u64) -> JsonValue {
    JsonValue::Int(i64::try_from(v).unwrap_or(i64::MAX))
}

fn jf(v: f64) -> JsonValue {
    let rounded = (v * 1e6).round() / 1e6;
    JsonValue::Float(clean_zero(rounded))
}

fn jrgb_u8(rgb: [u8; 3]) -> JsonValue {
    JsonValue::Array(rgb.iter().map(|&c| jint(usize::from(c))).collect())
}

fn jrgb_f32(rgb: [f32; 3]) -> JsonValue {
    JsonValue::Array(rgb.iter().map(|&c| jf(f64::from(c))).collect())
}

fn jlab(lab: [f64; 3]) -> JsonValue {
    JsonValue::Array(lab.iter().map(|&c| jf(c)).collect())
}

fn obj(entries: Vec<(&str, JsonValue)>) -> JsonValue {
    JsonValue::Object(
        entries
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v))
            .collect(),
    )
}

fn hist_json(h: ChannelHistogramSummary) -> JsonValue {
    obj(vec![
        ("min", jint(usize::from(h.min))),
        ("max", jint(usize::from(h.max))),
        ("mean", jf(h.mean)),
        ("p05", jint(usize::from(h.p05))),
        ("median", jint(usize::from(h.median))),
        ("p95", jint(usize::from(h.p95))),
    ])
}

#[allow(clippy::too_many_arguments)]
fn build_compliance_report_json(
    spec: &ImageColorSheetSpec,
    prefix: &str,
    pipeline_view_id: &str,
    pipeline_config_hash: &str,
    raster_hist: &RasterHistogramStats,
    proof_luma_hist: ChannelHistogramSummary,
    audits: &[SwatchAudit],
    compliance: &ComplianceSummary,
    proof_png_bytes: usize,
    proof_png_sha256: &str,
    proof_pixel_sha256: &str,
    overlay_svg_bytes: usize,
    overlay_svg_sha256: &str,
    audit_csv_bytes: usize,
    audit_csv_sha256: &str,
) -> Result<String, ImageColorSheetError> {
    let swatch_entries = audits
        .iter()
        .map(|a| {
            obj(vec![
                ("index", jint(a.index)),
                ("name", jstr(&a.name)),
                (
                    "rect",
                    obj(vec![
                        ("x", jint(a.rect.x as usize)),
                        ("y", jint(a.rect.y as usize)),
                        ("width", jint(a.rect.width as usize)),
                        ("height", jint(a.rect.height as usize)),
                    ]),
                ),
                ("reference_linear_rgb", jrgb_f32(a.reference_linear_rgb)),
                ("reference_srgb8", jrgb_u8(a.reference_srgb8)),
                ("sample_srgb8", jrgb_u8(a.sample_srgb8)),
                ("reference_lab", jlab(a.reference_lab)),
                ("sample_lab", jlab(a.sample_lab)),
                ("in_srgb_gamut", JsonValue::Bool(a.in_srgb_gamut)),
                ("gamut_clip_distance", jf(a.gamut_clip_distance)),
                ("delta_e76", jf(a.delta_e76)),
                ("delta_e94", jf(a.delta_e94)),
                ("delta_e2000", jf(a.delta_e2000)),
                ("delta_e_primary", jf(a.delta_e_primary)),
                ("delta_e_pass", JsonValue::Bool(a.delta_e_pass)),
                ("relative_luminance", jf(a.relative_luminance)),
                ("wcag_contrast", jf(a.wcag_contrast)),
                (
                    "wcag_conformance",
                    jstr(conformance_str(a.wcag_conformance)),
                ),
                ("wcag_pass", JsonValue::Bool(a.wcag_pass)),
                ("compliant", JsonValue::Bool(a.compliant)),
                (
                    "used_measured_override",
                    JsonValue::Bool(a.used_measured_override),
                ),
            ])
        })
        .collect();

    let doc = obj(vec![
        ("schema", jstr(REPORT_SCHEMA)),
        ("sheet_name", jstr(&spec.sheet_name)),
        ("width", jint(spec.width as usize)),
        ("height", jint(spec.height as usize)),
        ("columns", jint(spec.columns as usize)),
        ("margin_px", jint(spec.margin_px as usize)),
        ("cell_gap_px", jint(spec.cell_gap_px as usize)),
        (
            "color_pipeline",
            obj(vec![
                ("working_space", jstr(working_space_str(spec.working_space))),
                (
                    "view_transform",
                    jstr(view_transform_str(spec.view_transform)),
                ),
                ("view_id", jstr(pipeline_view_id)),
                ("config_hash", jstr(pipeline_config_hash)),
                ("exposure_stops", jf(spec.exposure_stops)),
                ("raster_brightness", jf(f64::from(spec.raster_brightness))),
                ("raster_contrast", jf(f64::from(spec.raster_contrast))),
            ]),
        ),
        (
            "thresholds",
            obj(vec![
                ("delta_e_metric", jstr(spec.delta_e_metric.as_str())),
                ("max_delta_e", jf(spec.max_delta_e)),
                ("min_wcag_contrast", jf(spec.min_wcag_contrast)),
                ("wcag_text_size", jstr(text_size_str(spec.wcag_text_size))),
                ("require_in_gamut", JsonValue::Bool(spec.require_in_gamut)),
                ("background_srgb", jrgb_u8(spec.background_srgb)),
                (
                    "contrast_reference_srgb",
                    jrgb_u8(spec.contrast_reference_srgb),
                ),
            ]),
        ),
        (
            "compliance",
            obj(vec![
                ("all_compliant", JsonValue::Bool(compliance.all_compliant)),
                ("total_swatches", jint(compliance.total_swatches)),
                ("passed_swatches", jint(compliance.passed_swatches)),
                ("failed_swatches", jint(compliance.failed_swatches)),
                ("delta_e_pass_count", jint(compliance.delta_e_pass_count)),
                ("wcag_pass_count", jint(compliance.wcag_pass_count)),
                ("in_gamut_count", jint(compliance.in_gamut_count)),
                ("max_observed_delta_e", jf(compliance.max_observed_delta_e)),
                ("mean_delta_e", jf(compliance.mean_delta_e)),
                (
                    "min_observed_wcag_contrast",
                    jf(compliance.min_observed_wcag_contrast),
                ),
                ("mean_wcag_contrast", jf(compliance.mean_wcag_contrast)),
            ]),
        ),
        (
            "histograms",
            obj(vec![
                (
                    "raster_chart",
                    obj(vec![
                        ("pixel_count", ju64(raster_hist.pixel_count)),
                        (
                            "otsu_threshold",
                            jint(usize::from(raster_hist.otsu_threshold)),
                        ),
                        ("luma", hist_json(raster_hist.luma)),
                        ("red", hist_json(raster_hist.red)),
                        ("green", hist_json(raster_hist.green)),
                        ("blue", hist_json(raster_hist.blue)),
                    ]),
                ),
                ("proof_sheet_luma", hist_json(proof_luma_hist)),
            ]),
        ),
        (
            "artifacts",
            obj(vec![
                (
                    SheetArtifactKind::ProofPng.as_str(),
                    obj(vec![
                        ("file", jstr(PROOF_PNG_FILE_NAME)),
                        (
                            "uri",
                            jstr(&artifact_uri(prefix, SheetArtifactKind::ProofPng)),
                        ),
                        ("bytes", jint(proof_png_bytes)),
                        ("sha256", jstr(proof_png_sha256)),
                        ("pixel_sha256", jstr(proof_pixel_sha256)),
                    ]),
                ),
                (
                    SheetArtifactKind::OverlaySvg.as_str(),
                    obj(vec![
                        ("file", jstr(OVERLAY_SVG_FILE_NAME)),
                        (
                            "uri",
                            jstr(&artifact_uri(prefix, SheetArtifactKind::OverlaySvg)),
                        ),
                        ("bytes", jint(overlay_svg_bytes)),
                        ("sha256", jstr(overlay_svg_sha256)),
                    ]),
                ),
                (
                    SheetArtifactKind::AuditCsv.as_str(),
                    obj(vec![
                        ("file", jstr(AUDIT_CSV_FILE_NAME)),
                        (
                            "uri",
                            jstr(&artifact_uri(prefix, SheetArtifactKind::AuditCsv)),
                        ),
                        ("bytes", jint(audit_csv_bytes)),
                        ("sha256", jstr(audit_csv_sha256)),
                    ]),
                ),
            ]),
        ),
        ("swatches", JsonValue::Array(swatch_entries)),
    ]);

    to_json_canonical(&doc).map_err(|e| ImageColorSheetError::Report(format!("{e:?}")))
}

fn io_err(path: &Path, e: &std::io::Error) -> ImageColorSheetError {
    ImageColorSheetError::Io(format!("{}: {e}", path.display()))
}

/// Fails if `path` exists as a symlink (`lstat`). Returns its metadata when it exists.
fn reject_symlink(path: &Path) -> Result<Option<fs::Metadata>, ImageColorSheetError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(ImageColorSheetError::Io(format!(
            "{}: refusing to follow a symlink",
            path.display()
        ))),
        Ok(meta) => Ok(Some(meta)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io_err(path, &e)),
    }
}

/// Creates `<out_dir>/<sheet_name>` as a real directory, refusing symlinks at `out_dir`
/// and `sheet_dir`. Returns `true` if `sheet_dir` was newly created by this call.
fn prepare_sheet_dir(out_dir: &Path, sheet_dir: &Path) -> Result<bool, ImageColorSheetError> {
    if out_dir.as_os_str().is_empty() {
        return Err(ImageColorSheetError::Io(
            "output directory path must not be empty".to_owned(),
        ));
    }
    let existed_before = reject_symlink(sheet_dir)?.is_some();
    for dir in [out_dir, sheet_dir] {
        if let Some(meta) = reject_symlink(dir)?
            && !meta.is_dir()
        {
            return Err(ImageColorSheetError::Io(format!(
                "{}: exists and is not a directory",
                dir.display()
            )));
        }
    }
    fs::create_dir_all(sheet_dir).map_err(|e| io_err(sheet_dir, &e))?;
    // Re-check after creation: a symlink planted in between must still be refused.
    for dir in [out_dir, sheet_dir] {
        match reject_symlink(dir)? {
            Some(meta) if meta.is_dir() => {}
            _ => {
                return Err(ImageColorSheetError::Io(format!(
                    "{}: is not a real directory",
                    dir.display()
                )));
            }
        }
    }
    Ok(!existed_before)
}

static STAGING_COUNTER: AtomicU64 = AtomicU64::new(0);

fn remove_staged(staged: &[(PathBuf, TrackedFile)]) {
    for (tmp, original) in staged {
        if TrackedFile::from_path(tmp).is_ok_and(|now| same_artifact(&now, original)) {
            let _ = fs::remove_file(tmp);
        }
    }
}

fn write_staging(
    dest: &Path,
    bytes: &[u8],
) -> Result<(PathBuf, TrackedFile), ImageColorSheetError> {
    let dir = dest.parent().unwrap_or_else(|| Path::new("."));
    let file_name = dest
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let n = STAGING_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(".{file_name}.{}.{n}.staging", std::process::id()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .map_err(|e| io_err(&tmp, &e))?;
    let written = file.write_all(bytes).and_then(|()| file.sync_all());
    let identity = TrackedFile::from_file(&file).map_err(|e| io_err(&tmp, &e))?;
    drop(file);
    let current = TrackedFile::from_path(&tmp).map_err(|e| io_err(&tmp, &e))?;
    if !same_file(&current, &identity) {
        return Err(ImageColorSheetError::Io(format!(
            "{}: staged artifact replaced",
            tmp.display()
        )));
    }
    if let Err(e) = written {
        let _ = fs::remove_file(&tmp);
        return Err(io_err(&tmp, &e));
    }
    Ok((tmp, current))
}

// Keep the original inode until registration succeeds. The backup must also
// be tracked when installation of its replacement has not yet succeeded.
#[derive(Clone)]
struct TrackedFile {
    id: foundation::file_id::FileId,
    meta: fs::Metadata,
}

impl TrackedFile {
    fn from_path(path: &Path) -> std::io::Result<Self> {
        let meta = fs::symlink_metadata(path)?;
        let id = foundation::file_id::FileId::from_path(path)?;
        Ok(Self { id, meta })
    }

    fn from_file(file: &fs::File) -> std::io::Result<Self> {
        let meta = file.metadata()?;
        let id = foundation::file_id::FileId::from_file(file)?;
        Ok(Self { id, meta })
    }
}

struct SheetSwap<'a> {
    target: PathBuf,
    backup: Option<(PathBuf, TrackedFile)>,
    installed: Option<(&'a [u8], TrackedFile)>,
}

fn same_file(a: &TrackedFile, b: &TrackedFile) -> bool {
    a.id == b.id && a.meta.is_file() && b.meta.is_file()
}

fn same_artifact(a: &TrackedFile, b: &TrackedFile) -> bool {
    same_file(a, b)
        && a.meta.len() == b.meta.len()
        && a.meta.permissions() == b.meta.permissions()
        && a.meta.modified().ok() == b.meta.modified().ok()
}

fn capture_renamed(path: &Path, owner: &mut TrackedFile) -> std::io::Result<()> {
    let current = TrackedFile::from_path(path)?;
    if !same_artifact(&current, owner) {
        return Err(std::io::Error::other("artifact changed during rename"));
    }
    *owner = current;
    Ok(())
}

// Exclusively reserve the recovery name before moving the old file. A collision
// with an earlier recovery file must never overwrite that earlier version.
fn save_original(target: &Path, bak: &Path) -> std::io::Result<()> {
    let reserved = TrackedFile::from_file(&fs::File::create_new(bak)?)?;
    if let Err(error) = fs::rename(target, bak) {
        if TrackedFile::from_path(bak).is_ok_and(|meta| same_artifact(&meta, &reserved)) {
            let _ = fs::remove_file(bak);
        }
        return Err(error);
    }
    Ok(())
}

impl SheetSwap<'_> {
    fn restore(&self) -> std::io::Result<()> {
        let path = &self.target;
        let present = match TrackedFile::from_path(path) {
            Ok(meta) => {
                let Some((bytes, installed)) = &self.installed else {
                    return Err(std::io::Error::other("a new occupant appeared"));
                };
                if !same_artifact(&meta, installed) || fs::read(path)?.as_slice() != *bytes {
                    return Err(std::io::Error::other("the installed artifact changed"));
                }
                true
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
            Err(err) => return Err(err),
        };
        if let Some((backup, original)) = &self.backup {
            if !same_artifact(&TrackedFile::from_path(backup)?, original) {
                return Err(std::io::Error::other("the backup changed"));
            }
            fs::rename(backup, path)?;
        } else if present {
            fs::remove_file(path)?;
        }
        Ok(())
    }
}

struct WriteRollback<'a> {
    placed: Vec<SheetSwap<'a>>,
    sheet_dir: PathBuf,
    created_sheet_dir: bool,
    finalized: bool,
}

impl WriteRollback<'_> {
    fn finalize(mut self) {
        self.finalized = true;
        for entry in self.placed.drain(..) {
            if let Some((path, original)) = entry.backup {
                let cleanup = TrackedFile::from_path(&path).and_then(|meta| {
                    if !same_artifact(&meta, &original) {
                        return Err(std::io::Error::other("backup changed"));
                    }
                    fs::remove_file(&path)
                });
                if let Err(e) = cleanup {
                    let _ = writeln!(
                        std::io::stderr(),
                        "color sheet published, backup cleanup failed at {}: {e}",
                        path.display()
                    );
                }
            }
        }
    }

    fn rollback(&mut self) -> Vec<String> {
        self.finalized = true;
        let mut errors = Vec::new();
        for entry in self.placed.drain(..).rev() {
            if let Err(err) = entry.restore() {
                let mut detail = format!("could not restore {}: {err}", entry.target.display());
                if let Some((backup, _)) = &entry.backup {
                    detail.push_str(&format!(". Recover the original at {}", backup.display()));
                }
                errors.push(detail);
            }
        }
        if self.created_sheet_dir
            && let Err(err) = fs::remove_dir(&self.sheet_dir)
            && err.kind() != std::io::ErrorKind::NotFound
        {
            errors.push(format!(
                "could not remove {}: {err}",
                self.sheet_dir.display()
            ));
        }
        errors
    }

    fn failed(mut self, mut error: ImageColorSheetError) -> ImageColorSheetError {
        let failures = self.rollback();
        if !failures.is_empty() {
            let detail = format!(". Rollback incomplete. {}", failures.join(". "));
            match &mut error {
                ImageColorSheetError::Io(message) | ImageColorSheetError::AssetDb(message) => {
                    message.push_str(&detail)
                }
                _ => {
                    let _ = writeln!(std::io::stderr(), "{error}{detail}");
                }
            }
        }
        error
    }
}

impl Drop for WriteRollback<'_> {
    fn drop(&mut self) {
        if !self.finalized {
            for error in self.rollback() {
                let _ = writeln!(std::io::stderr(), "color sheet rollback: {error}");
            }
        }
    }
}

/// Keep the original files in the sheet directory until all four records and
/// their edges are ready. Renaming the originals also preserves their modes.
fn write_files_atomically<'a>(
    sheet_dir: &Path,
    created_sheet_dir: bool,
    files: &[(PathBuf, &'a [u8])],
) -> Result<WriteRollback<'a>, ImageColorSheetError> {
    let mut rollback = WriteRollback {
        sheet_dir: sheet_dir.to_path_buf(),
        created_sheet_dir,
        placed: Vec::with_capacity(files.len()),
        finalized: false,
    };
    let mut originals = Vec::with_capacity(files.len());
    for (dest, _) in files {
        let old = match reject_symlink(dest)? {
            Some(meta) => {
                if !meta.is_file() {
                    return Err(ImageColorSheetError::Io(format!(
                        "{}: exists and is not a regular file",
                        dest.display()
                    )));
                }
                Some(TrackedFile {
                    id: foundation::file_id::FileId::from_path(dest)
                        .map_err(|e| io_err(dest, &e))?,
                    meta,
                })
            }
            None => None,
        };
        originals.push(old);
    }

    let mut staged = Vec::with_capacity(files.len());
    let mut placed = 0;
    let result = (|| {
        for (dest, bytes) in files {
            staged.push(write_staging(dest, bytes)?);
        }
        for (((dest, bytes), (tmp, staged_meta)), original) in
            files.iter().zip(&staged).zip(originals)
        {
            let backup = if let Some(old) = original {
                if !reject_symlink(dest)?.is_some_and(|meta| {
                    foundation::file_id::FileId::from_path(dest)
                        .is_ok_and(|id| same_artifact(&TrackedFile { id, meta }, &old))
                }) {
                    return Err(ImageColorSheetError::Io(format!(
                        "{}: existing artifact changed before backup",
                        dest.display()
                    )));
                }
                let n = STAGING_COUNTER.fetch_add(1, Ordering::Relaxed);
                let name = dest.file_name().unwrap_or_default().to_string_lossy();
                let bak = sheet_dir.join(format!(".{name}.{}.{n}.backup", std::process::id()));
                save_original(dest, &bak).map_err(|err| {
                    ImageColorSheetError::Io(format!(
                        "{}: failed to back up to {}: {err}",
                        dest.display(),
                        bak.display()
                    ))
                })?;
                Some((bak, old))
            } else {
                None
            };
            rollback.placed.push(SheetSwap {
                target: dest.clone(),
                backup,
                installed: None,
            });
            let swap = rollback.placed.last_mut().expect("tracked swap");
            if let Some((path, owner)) = &mut swap.backup {
                capture_renamed(path, owner).map_err(|e| io_err(path, &e))?;
            }
            if reject_symlink(dest)?.is_some() {
                return Err(ImageColorSheetError::Io(format!(
                    "{}: target appeared before commit",
                    dest.display()
                )));
            }
            let meta = TrackedFile::from_path(tmp).map_err(|e| io_err(tmp, &e))?;
            if !same_artifact(&meta, staged_meta) {
                return Err(ImageColorSheetError::Io(format!(
                    "{}: staged artifact changed",
                    tmp.display()
                )));
            }
            fs::rename(tmp, dest).map_err(|e| io_err(dest, &e))?;
            placed += 1;
            let (_, owner) = swap.installed.insert((*bytes, staged_meta.clone()));
            capture_renamed(dest, owner).map_err(|e| io_err(dest, &e))?;
        }
        Ok(())
    })();
    if let Err(error) = result {
        remove_staged(&staged[placed..]);
        return Err(rollback.failed(error));
    }
    Ok(rollback)
}

/// Checks upfront that adding the proof-sheet dependency edges will not close a cycle
/// with edges already present in `db`.
///
/// Edges added on success:
/// - `proof_sheet.png -> overlay.svg`
/// - `compliance_report.json -> proof_sheet.png`
/// - `compliance_report.json -> overlay.svg`
/// - `compliance_report.json -> swatch_audit.csv`
fn check_graph(db: &AssetDb, prefix: &str) -> Result<(), ImageColorSheetError> {
    let planned_edges = [
        (SheetArtifactKind::ProofPng, SheetArtifactKind::OverlaySvg),
        (
            SheetArtifactKind::ComplianceJson,
            SheetArtifactKind::ProofPng,
        ),
        (
            SheetArtifactKind::ComplianceJson,
            SheetArtifactKind::OverlaySvg,
        ),
        (
            SheetArtifactKind::ComplianceJson,
            SheetArtifactKind::AuditCsv,
        ),
    ];
    for (dependent_kind, target_kind) in planned_edges {
        let dep_uri = artifact_uri(prefix, dependent_kind);
        let target_uri = artifact_uri(prefix, target_kind);
        let Some(dep_rec) = db.get_by_uri(&dep_uri) else {
            continue;
        };
        let Some(target_rec) = db.get_by_uri(&target_uri) else {
            continue;
        };
        let dependents = db.transitive_dependents(dep_rec.id);
        if dependents.contains(&target_rec.id) {
            return Err(ImageColorSheetError::AssetDb(format!(
                "{target_uri} already depends on {dep_uri}; linking would create a cycle"
            )));
        }
    }
    Ok(())
}

/// Runs the deterministic Image/Color Management <-> Vector2D Proof Sheet Bridge.
///
/// Generates and color-manages the raster swatch chart, evaluates Delta-E and WCAG 2.x
/// compliance plus histogram statistics, emits and renders the Vector2D SVG overlay,
/// writes all four artifacts atomically under `<out_dir>/<sheet_name>/`, and registers
/// them with dependency edges in `db` (rolling back on error).
pub fn run_image_color_sheet_bridge(
    spec: &ImageColorSheetSpec,
    out_dir: &Path,
    db: &mut AssetDb,
) -> Result<ImageColorSheetReport, ImageColorSheetError> {
    validate_spec(spec)?;
    let layout = compute_grid_layout(spec)?;
    let prefix = sheet_uri_prefix(&spec.sheet_name);
    check_graph(db, &prefix)?;
    publish_sheet(spec, out_dir, db, layout, prefix)
}

fn publish_sheet(
    spec: &ImageColorSheetSpec,
    out_dir: &Path,
    db: &mut AssetDb,
    layout: GridLayout,
    prefix: String,
) -> Result<ImageColorSheetReport, ImageColorSheetError> {

    // 1. Author, optionally adjust, and composite the linear raster swatch chart via `raster`.
    let mut managed_linear = build_raster_chart_linear(spec, &layout)?;

    // 2. Compile and execute `color::ColorPipeline` (working space, exposure, view transform, sRGB OETF).
    let ocio_cfg = OcioViewConfig {
        config_id: format!("proof_sheet_{}", spec.sheet_name),
        working_space: spec.working_space,
        view: spec.view_transform,
        exposure_stops: spec.exposure_stops,
        look_lut: None,
    };
    let pipeline = ColorPipeline::from_spec(&ColorPipelineSpec::rust_view(ocio_cfg))
        .map_err(|e| ImageColorSheetError::Color(format!("pipeline build: {e}")))?;
    pipeline
        .apply_rgba_f32(spec.width, spec.height, &mut managed_linear)
        .map_err(|e| ImageColorSheetError::Color(format!("pipeline apply: {e}")))?;

    if managed_linear.iter().flatten().any(|v| !v.is_finite()) {
        return Err(ImageColorSheetError::Color(
            "color pipeline produced a non-finite pixel sample".to_owned(),
        ));
    }

    // Quantize display-referred sRGB float buffer to RGBA8.
    let mut managed_rgba8 = Vec::with_capacity(managed_linear.len() * 4);
    for px in &managed_linear {
        managed_rgba8.push(quantize_unit_f32(px[0]));
        managed_rgba8.push(quantize_unit_f32(px[1]));
        managed_rgba8.push(quantize_unit_f32(px[2]));
        managed_rgba8.push(255);
    }

    // 3. Evaluate per-swatch gamut, Delta-E, and WCAG 2.x contrast (updating split measured halves).
    let (swatches, compliance) =
        evaluate_swatches(spec, &layout, &managed_linear, &mut managed_rgba8)?;

    // 4. Compute luminance & per-channel histogram stats on the color-managed raster chart.
    let raster_histogram = compute_raster_histograms(&managed_rgba8)?;

    // 5. Build SVG 1.1 vector overlay, parse via `vector2d::svg::parse_svg`, render via `vector2d`.
    let pipeline_view_id = pipeline.view_id().to_owned();
    let pipeline_config_hash = pipeline.config_hash().to_owned();
    let overlay_svg = build_overlay_svg(
        spec,
        &layout,
        &swatches,
        &compliance,
        &pipeline_view_id,
        &pipeline_config_hash,
    );
    let overlay_scene = parse_svg(&overlay_svg)
        .map_err(|e| ImageColorSheetError::Vector(format!("parse overlay SVG: {e}")))?;
    let overlay_image = render_vector_scene(&overlay_scene, spec.width, spec.height)
        .map_err(|e| ImageColorSheetError::Vector(format!("render overlay SVG: {e}")))?;

    // Composite vector overlay onto the color-managed raster chart and encode PNG.
    let proof_rgba8 = composite_overlay_over_rgba8(&managed_rgba8, &overlay_image)?;
    let proof_luma_hist = Histogram::from_rgba8_luma(&proof_rgba8)
        .map_err(|e| ImageColorSheetError::Raster(format!("proof luma histogram: {e}")))?;
    let proof_luma_histogram = summarize_histogram(&proof_luma_hist)?;
    let proof_pixel_sha256 = sha256_hex(&proof_rgba8);
    let proof_png = export_rgba_png_bytes(spec.width, spec.height, &proof_rgba8)
        .map_err(ImageColorSheetError::Encode)?;

    // 6. Build deterministic audit CSV and canonical compliance report JSON.
    let audit_csv = build_audit_csv(&swatches);
    let proof_png_sha256 = sha256_hex(&proof_png);
    let overlay_svg_sha256 = sha256_hex(overlay_svg.as_bytes());
    let audit_csv_sha256 = sha256_hex(audit_csv.as_bytes());
    let report_json = build_compliance_report_json(
        spec,
        &prefix,
        &pipeline_view_id,
        &pipeline_config_hash,
        &raster_histogram,
        proof_luma_histogram,
        &swatches,
        &compliance,
        proof_png.len(),
        &proof_png_sha256,
        &proof_pixel_sha256,
        overlay_svg.len(),
        &overlay_svg_sha256,
        audit_csv.len(),
        &audit_csv_sha256,
    )?;
    let report_json_sha256 = sha256_hex(report_json.as_bytes());

    // 7. Write all four files atomically (compliance report JSON last).
    let sheet_dir = out_dir.join(&spec.sheet_name);
    let created_sheet_dir = prepare_sheet_dir(out_dir, &sheet_dir)?;
    let overlay_path = sheet_dir.join(OVERLAY_SVG_FILE_NAME);
    let proof_path = sheet_dir.join(PROOF_PNG_FILE_NAME);
    let csv_path = sheet_dir.join(AUDIT_CSV_FILE_NAME);
    let report_path = sheet_dir.join(REPORT_JSON_FILE_NAME);
    let files: Vec<(PathBuf, &[u8])> = vec![
        (overlay_path.clone(), overlay_svg.as_bytes()),
        (proof_path.clone(), proof_png.as_slice()),
        (csv_path.clone(), audit_csv.as_bytes()),
        (report_path.clone(), report_json.as_bytes()),
    ];
    let write_rollback = write_files_atomically(&sheet_dir, created_sheet_dir, &files)?;

    // 8. Register all four artifacts and dependency edges in `AssetDb` with rollback on error.
    let mut staged_db = db.clone();
    let register_result: Result<Vec<SheetArtifactRecord>, ImageColorSheetError> = (|| {
        let db = &mut staged_db;
        let overlay_uri = artifact_uri(&prefix, SheetArtifactKind::OverlaySvg);
        let overlay_meta: BTreeMap<String, String> = [
            ("format", "svg".to_owned()),
            ("height", spec.height.to_string()),
            ("sha256", overlay_svg_sha256.clone()),
            ("sheet_name", spec.sheet_name.clone()),
            ("swatch_count", swatches.len().to_string()),
            ("width", spec.width.to_string()),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect();
        let overlay_id = db.upsert(
            overlay_uri.clone(),
            SheetArtifactKind::OverlaySvg.asset_kind(),
            overlay_svg.as_bytes().to_vec(),
            overlay_meta,
        );

        let proof_uri = artifact_uri(&prefix, SheetArtifactKind::ProofPng);
        let proof_meta: BTreeMap<String, String> = [
            ("color_space", "srgb".to_owned()),
            ("format", "png".to_owned()),
            ("height", spec.height.to_string()),
            ("pipeline_config_hash", pipeline_config_hash.clone()),
            ("pipeline_view_id", pipeline_view_id.clone()),
            ("pixel_sha256", proof_pixel_sha256.clone()),
            ("sha256", proof_png_sha256.clone()),
            ("sheet_name", spec.sheet_name.clone()),
            ("width", spec.width.to_string()),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect();
        let proof_id = db.upsert(
            proof_uri.clone(),
            SheetArtifactKind::ProofPng.asset_kind(),
            proof_png.clone(),
            proof_meta,
        );

        let csv_uri = artifact_uri(&prefix, SheetArtifactKind::AuditCsv);
        let csv_meta: BTreeMap<String, String> = [
            ("delta_e_metric", spec.delta_e_metric.as_str().to_owned()),
            ("format", "csv".to_owned()),
            ("sha256", audit_csv_sha256.clone()),
            ("sheet_name", spec.sheet_name.clone()),
            ("swatch_count", swatches.len().to_string()),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect();
        let csv_id = db.upsert(
            csv_uri.clone(),
            SheetArtifactKind::AuditCsv.asset_kind(),
            audit_csv.as_bytes().to_vec(),
            csv_meta,
        );

        let report_uri = artifact_uri(&prefix, SheetArtifactKind::ComplianceJson);
        let report_meta: BTreeMap<String, String> = [
            ("all_compliant", compliance.all_compliant.to_string()),
            ("failed_swatches", compliance.failed_swatches.to_string()),
            ("format", "json".to_owned()),
            ("passed_swatches", compliance.passed_swatches.to_string()),
            ("schema", REPORT_SCHEMA.to_owned()),
            ("sha256", report_json_sha256.clone()),
            ("sheet_name", spec.sheet_name.clone()),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect();
        let report_id = db.upsert(
            report_uri.clone(),
            SheetArtifactKind::ComplianceJson.asset_kind(),
            report_json.as_bytes().to_vec(),
            report_meta,
        );

        db.add_dependency(proof_id, overlay_id).map_err(|e| {
            ImageColorSheetError::AssetDb(format!("{proof_uri} -> {overlay_uri}: {e}"))
        })?;
        for (target_id, target_uri) in [
            (proof_id, &proof_uri),
            (overlay_id, &overlay_uri),
            (csv_id, &csv_uri),
        ] {
            db.add_dependency(report_id, target_id).map_err(|e| {
                ImageColorSheetError::AssetDb(format!("{report_uri} -> {target_uri}: {e}"))
            })?;
        }

        Ok(vec![
            SheetArtifactRecord {
                kind: SheetArtifactKind::OverlaySvg,
                file_name: OVERLAY_SVG_FILE_NAME.to_owned(),
                path: overlay_path,
                uri: overlay_uri,
                asset_id: overlay_id,
                sha256: overlay_svg_sha256,
                byte_len: overlay_svg.len(),
            },
            SheetArtifactRecord {
                kind: SheetArtifactKind::ProofPng,
                file_name: PROOF_PNG_FILE_NAME.to_owned(),
                path: proof_path,
                uri: proof_uri,
                asset_id: proof_id,
                sha256: proof_png_sha256,
                byte_len: proof_png.len(),
            },
            SheetArtifactRecord {
                kind: SheetArtifactKind::AuditCsv,
                file_name: AUDIT_CSV_FILE_NAME.to_owned(),
                path: csv_path,
                uri: csv_uri,
                asset_id: csv_id,
                sha256: audit_csv_sha256,
                byte_len: audit_csv.len(),
            },
            SheetArtifactRecord {
                kind: SheetArtifactKind::ComplianceJson,
                file_name: REPORT_JSON_FILE_NAME.to_owned(),
                path: report_path,
                uri: report_uri,
                asset_id: report_id,
                sha256: report_json_sha256,
                byte_len: report_json.len(),
            },
        ])
    })();

    let artifacts = match register_result {
        Ok(arts) => {
            *db = staged_db;
            write_rollback.finalize();
            arts
        }
        Err(err) => return Err(write_rollback.failed(err)),
    };

    Ok(ImageColorSheetReport {
        sheet_name: spec.sheet_name.clone(),
        width: spec.width,
        height: spec.height,
        sheet_dir,
        pipeline_view_id,
        pipeline_config_hash,
        delta_e_metric: spec.delta_e_metric,
        raster_histogram,
        proof_luma_histogram,
        swatches,
        compliance,
        artifacts,
        proof_png,
        proof_pixel_sha256,
        overlay_svg,
        audit_csv,
        report_json,
    })
}

#[cfg(test)]
mod unit_tests {
    use super::*;

    #[test]
    fn default_spec_validates_and_lays_out_non_overlapping_cells() {
        let spec = ImageColorSheetSpec::default();
        validate_spec(&spec).expect("default spec valid");
        let layout = compute_grid_layout(&spec).expect("layout");
        assert_eq!(layout.rects.len(), spec.swatches.len());
        for (i, a) in layout.rects.iter().enumerate() {
            assert!(a.width >= MIN_CELL_PX && a.height >= MIN_CELL_PX);
            assert!(a.x + a.width <= spec.width);
            assert!(a.y + a.height <= spec.height);
            for b in &layout.rects[i + 1..] {
                let disjoint = a.x + a.width <= b.x
                    || b.x + b.width <= a.x
                    || a.y + a.height <= b.y
                    || b.y + b.height <= a.y;
                assert!(disjoint, "cells overlap: {a:?} vs {b:?}");
            }
        }
    }

    #[test]
    fn swatch_from_hex_parses_and_rejects_bad_hex() {
        let sw = SwatchSpec::from_hex("navy", "#1D4E89").expect("valid hex");
        assert_eq!(sw.name, "navy");
        assert!(
            sw.reference_linear_rgb
                .iter()
                .all(|c| (0.0..=1.0).contains(c))
        );
        assert!(SwatchSpec::from_hex("bad", "#ZZZZZZ").is_err());
        assert!(SwatchSpec::from_hex("empty", "").is_err());
    }

    #[test]
    fn artifact_kinds_have_distinct_names_and_files() {
        let names: BTreeSet<&str> = SheetArtifactKind::ALL.iter().map(|k| k.as_str()).collect();
        let files: BTreeSet<&str> = SheetArtifactKind::ALL
            .iter()
            .map(|k| k.file_name())
            .collect();
        assert_eq!(names.len(), SheetArtifactKind::ALL.len());
        assert_eq!(files.len(), SheetArtifactKind::ALL.len());
    }
}

#[cfg(test)]
mod publication_recovery_tests {
    use super::*;

    #[test]
    fn rollback_retains_the_original_beside_a_late_occupant() {
        let dir = std::env::temp_dir().join(format!(
            "forge-sheet-restore-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&dir).unwrap();
        let target = dir.join("conflict");
        let sibling = dir.join("sibling");
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        options
            .open(&target)
            .unwrap()
            .write_all(b"private old")
            .unwrap();
        options
            .open(&sibling)
            .unwrap()
            .write_all(b"sibling old")
            .unwrap();
        #[cfg(windows)]
        {
            use std::os::windows::fs::FileTimesExt;
            // Give the old file a distinct creation time so NTFS tunneling can
            // make it observably different from the fresh staged file.
            fs::OpenOptions::new()
                .write(true)
                .open(&sibling)
                .unwrap()
                .set_times(fs::FileTimes::new().set_created(
                    std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000),
                ))
                .unwrap();
        }
        let perms = fs::metadata(&target).unwrap().permissions();
        let files = [
            (target.clone(), b"new".as_slice()),
            (sibling.clone(), b"next".as_slice()),
        ];
        let guard = write_files_atomically(&dir, false, &files).unwrap();
        for swap in &guard.placed {
            let (path, old) = swap.backup.as_ref().unwrap();
            assert!(same_artifact(old, &TrackedFile::from_path(path).unwrap()));
            let (_, new) = swap.installed.as_ref().unwrap();
            assert!(same_artifact(
                new,
                &TrackedFile::from_path(&swap.target).unwrap()
            ));
        }
        fs::write(&target, b"late edit").unwrap();
        let mut db = AssetDb::new();
        let asset = db.upsert(
            "test://self",
            AssetKind::Generic,
            vec![],
            Default::default(),
        );
        let source = db.add_dependency(asset, asset).unwrap_err();
        let error = guard.failed(ImageColorSheetError::AssetDb(source.to_string()));
        assert!(matches!(error, ImageColorSheetError::AssetDb(_)));
        assert!(error.to_string().contains(&target.display().to_string()));
        assert!(error.to_string().contains(&source.to_string()));
        assert_eq!(fs::read(&target).unwrap(), b"late edit");
        assert_eq!(fs::read(&sibling).unwrap(), b"sibling old");
        assert_eq!(fs::metadata(&sibling).unwrap().permissions(), perms);
        let recovery = fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| fs::read(path).is_ok_and(|bytes| bytes == b"private old"))
            .expect("previous bytes must remain recoverable");
        assert_eq!(fs::metadata(&recovery).unwrap().permissions(), perms);
        assert!(error.to_string().contains(&recovery.display().to_string()));

        // A blocked post-commit cleanup must leave the published bytes in place.
        let guard = write_files_atomically(&dir, false, &files).unwrap();
        let backup = &guard.placed[0].backup.as_ref().unwrap().0;
        let held = dir.join("held");
        fs::rename(backup, &held).unwrap();
        fs::create_dir(backup).unwrap();
        let occupant = backup.join("unrelated");
        fs::write(&occupant, b"keep").unwrap();
        guard.finalize();
        assert_eq!(fs::read(&occupant).unwrap(), b"keep");
        assert_eq!(fs::read(&held).unwrap(), b"late edit");
        assert_eq!(fs::read(&recovery).unwrap(), b"private old");
        assert_eq!(fs::read(&target).unwrap(), b"new");
        assert_eq!(fs::read(&sibling).unwrap(), b"next");
        fs::remove_dir_all(&dir).unwrap();
    }
    #[test]
    fn graph_changed_after_preflight_restores_the_original_sheet() {
        let spec = ImageColorSheetSpec::default();
        let prefix = sheet_uri_prefix(&spec.sheet_name);
        let mut db = AssetDb::new();
        let events = db.subscribe("proof", None);
        let dir = std::env::temp_dir().join(format!(
            "forge-sheet-cycle-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let sheet = dir.join(&spec.sheet_name);
        fs::create_dir_all(&sheet).unwrap();
        let target = sheet.join(OVERLAY_SVG_FILE_NAME);
        fs::write(&target, b"old overlay").unwrap();
        let layout = compute_grid_layout(&spec).unwrap();
        check_graph(&db, &prefix).unwrap();
        let overlay = db.upsert(
            artifact_uri(&prefix, SheetArtifactKind::OverlaySvg),
            AssetKind::Scene,
            b"old overlay".to_vec(),
            Default::default(),
        );
        let proof = db.upsert(
            artifact_uri(&prefix, SheetArtifactKind::ProofPng),
            AssetKind::Texture,
            b"old proof".to_vec(),
            Default::default(),
        );
        db.add_dependency(overlay, proof).unwrap();
        db.drain_events(events);
        let error = publish_sheet(&spec, &dir, &mut db, layout, prefix).unwrap_err();
        assert!(matches!(error, ImageColorSheetError::AssetDb(_)));
        assert_eq!(fs::read(&target).unwrap(), b"old overlay");
        assert_eq!(fs::read_dir(&sheet).unwrap().count(), 1);
        assert_eq!(db.asset_count(), 2);
        assert_eq!(db.get(proof).unwrap().payload.as_slice(), b"old proof");
        assert_eq!(db.get(overlay).unwrap().payload.as_slice(), b"old overlay");
        assert_eq!(db.dependencies(overlay), vec![proof]);
        assert!(db.drain_events(events).is_empty());
        assert!(db.remove_dependency(overlay, proof));
        let report = run_image_color_sheet_bridge(&spec, &dir, &mut db).unwrap();
        assert_eq!(report.artifacts.len(), 4);
        assert_eq!(fs::read(&target).unwrap(), report.overlay_svg.as_bytes());
        assert_eq!(db.dependencies(proof), vec![overlay]);
        fs::remove_dir_all(dir).unwrap();
    }
}
