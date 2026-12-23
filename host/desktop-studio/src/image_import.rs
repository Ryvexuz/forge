//! Picture import (PNG, JPEG, OpenEXR) for Image Studio.
//!
//! Decodes images through `mediaio` within caller-supplied [`DecodeLimits`]
//! (defaulting to [`DecodeLimits::standard_4k`]), preserves alpha channels and
//! top-to-bottom orientation (applying EXIF orientation tags when present in
//! JPEG `APP1` or PNG `eXIf` segments), streams pixels straight into sparse
//! premultiplied linear RGBA32F `raster::tile::TileStore`s, appends the result
//! as a new [`ImageLayer`] on [`ImageDocument`], and supports clean LIFO undo
//! removal of imported layers.

use std::fmt;
use std::fs::File;
use std::io::Read;
use std::path::Path;

use mediaio::exr::{ExrChannel, ExrError, ExrSamples, decode_exr};
use mediaio::image::{Image, SampleFormat};
use mediaio::jpeg::{JpegError, decode_jpeg};
use mediaio::limits::DecodeLimits;
use mediaio::png::{DecodedPng, PngColorType, PngError, decode_png_raw};
use raster::layer::BlendMode;
use raster::tile::{TILE_PIXEL_COUNT, TILE_SIZE, Tile, TileStore};

use crate::DesktopStudioApp;
use crate::studio_shell::image_doc::srgb_u8_to_linear;
use crate::studio_shell::{ImageDocError, ImageDocument, ImageLayer};

const PNG_SIG: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
const JPEG_SOI: &[u8; 2] = &[0xFF, 0xD8];
const EXR_MAGIC: &[u8; 4] = &[0x76, 0x2F, 0x31, 0x01];

const TIFF_TAG_ORIENTATION: u16 = 0x0112;
const TIFF_TYPE_SHORT: u16 = 3;
const DEFAULT_LAYER_NAME: &str = "Imported Image";

/// Returns the existing workspace default decode limits (`DecodeLimits::standard_4k`).
#[must_use]
pub const fn default_decode_limits() -> DecodeLimits {
    DecodeLimits::standard_4k()
}

/// Supported picture formats for Image Studio import.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PictureFormat {
    Png,
    Jpeg,
    Exr,
}

impl PictureFormat {
    /// Lowercase format name for diagnostics and metadata.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpeg",
            Self::Exr => "exr",
        }
    }

    /// Detects the picture format from leading magic bytes.
    #[must_use]
    pub fn detect(bytes: &[u8]) -> Option<Self> {
        if bytes.starts_with(PNG_SIG) {
            Some(Self::Png)
        } else if bytes.starts_with(JPEG_SOI) {
            Some(Self::Jpeg)
        } else if bytes.starts_with(EXR_MAGIC) {
            Some(Self::Exr)
        } else {
            None
        }
    }

    /// Maps a file extension (case-insensitive, without leading dot) to a format.
    #[must_use]
    pub fn from_extension(ext: &str) -> Option<Self> {
        if ext.eq_ignore_ascii_case("png") {
            Some(Self::Png)
        } else if ext.eq_ignore_ascii_case("jpg") || ext.eq_ignore_ascii_case("jpeg") {
            Some(Self::Jpeg)
        } else if ext.eq_ignore_ascii_case("exr") {
            Some(Self::Exr)
        } else {
            None
        }
    }
}

/// EXIF Orientation tag (`0x0112`) values 1..=8.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[repr(u16)]
pub enum ExifOrientation {
    /// 1: Normal top-to-bottom, left-to-right orientation.
    #[default]
    Normal = 1,
    /// 2: Mirrored horizontally.
    FlipHorizontal = 2,
    /// 3: Rotated 180 degrees.
    Rotate180 = 3,
    /// 4: Mirrored vertically.
    FlipVertical = 4,
    /// 5: Transposed (mirrored across main diagonal).
    Transpose = 5,
    /// 6: Rotated 90 degrees clockwise.
    Rotate90Cw = 6,
    /// 7: Transversed (mirrored across anti-diagonal).
    Transverse = 7,
    /// 8: Rotated 270 degrees clockwise (90 degrees counter-clockwise).
    Rotate270Cw = 8,
}

impl ExifOrientation {
    /// Parses a numeric EXIF orientation tag value (`1..=8`).
    #[must_use]
    pub const fn from_exif_value(value: u16) -> Option<Self> {
        match value {
            1 => Some(Self::Normal),
            2 => Some(Self::FlipHorizontal),
            3 => Some(Self::Rotate180),
            4 => Some(Self::FlipVertical),
            5 => Some(Self::Transpose),
            6 => Some(Self::Rotate90Cw),
            7 => Some(Self::Transverse),
            8 => Some(Self::Rotate270Cw),
            _ => None,
        }
    }

    /// Returns the numeric EXIF orientation value (`1..=8`).
    #[must_use]
    pub const fn as_u16(self) -> u16 {
        self as u16
    }

    /// Returns output `(width, height)` after applying this orientation transform.
    #[must_use]
    pub const fn output_dimensions(self, width: u32, height: u32) -> (u32, u32) {
        match self {
            Self::Normal | Self::FlipHorizontal | Self::Rotate180 | Self::FlipVertical => {
                (width, height)
            }
            Self::Transpose | Self::Rotate90Cw | Self::Transverse | Self::Rotate270Cw => {
                (height, width)
            }
        }
    }

    /// Maps an upright destination pixel `(dx, dy)` back to the encoded source `(sx, sy)`.
    #[must_use]
    pub const fn map_dst_to_src(
        self,
        dx: usize,
        dy: usize,
        src_w: usize,
        src_h: usize,
    ) -> (usize, usize) {
        match self {
            Self::Normal => (dx, dy),
            Self::FlipHorizontal => (src_w - 1 - dx, dy),
            Self::Rotate180 => (src_w - 1 - dx, src_h - 1 - dy),
            Self::FlipVertical => (dx, src_h - 1 - dy),
            Self::Transpose => (dy, dx),
            Self::Rotate90Cw => (dy, src_h - 1 - dx),
            Self::Transverse => (src_w - 1 - dy, src_h - 1 - dx),
            Self::Rotate270Cw => (src_w - 1 - dy, dx),
        }
    }
}

/// Errors produced when decoding, importing, or undoing an imported picture layer.
#[derive(Debug, Clone, PartialEq)]
pub enum ImageImportError {
    UnsupportedFormat,
    LimitsExceeded(String),
    Decode(String),
    Io(String),
    Document(ImageDocError),
    UndoEmpty,
    UndoMismatch {
        expected_index: usize,
        actual_layers: usize,
    },
}

impl fmt::Display for ImageImportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedFormat => {
                f.write_str("unsupported image format (expected PNG, JPEG, or OpenEXR)")
            }
            Self::LimitsExceeded(msg) => write!(f, "image decode limits exceeded: {msg}"),
            Self::Decode(msg) => write!(f, "image decode failed: {msg}"),
            Self::Io(msg) => write!(f, "image I/O failed: {msg}"),
            Self::Document(err) => write!(f, "image document error: {err}"),
            Self::UndoEmpty => f.write_str("no imported layer available to undo"),
            Self::UndoMismatch {
                expected_index,
                actual_layers,
            } => write!(
                f,
                "cannot undo imported layer at index {expected_index} (document has {actual_layers} layers)"
            ),
        }
    }
}

impl std::error::Error for ImageImportError {}

impl From<ImageDocError> for ImageImportError {
    fn from(value: ImageDocError) -> Self {
        Self::Document(value)
    }
}

impl From<PngError> for ImageImportError {
    fn from(value: PngError) -> Self {
        match value {
            PngError::LimitsExceeded(msg) => Self::LimitsExceeded(msg),
            other => Self::Decode(other.to_string()),
        }
    }
}

impl From<JpegError> for ImageImportError {
    fn from(value: JpegError) -> Self {
        match value {
            JpegError::LimitsExceeded(msg) => Self::LimitsExceeded(msg),
            other => Self::Decode(other.to_string()),
        }
    }
}

impl From<ExrError> for ImageImportError {
    fn from(value: ExrError) -> Self {
        match value {
            ExrError::LimitsExceeded(msg) => Self::LimitsExceeded(msg),
            other => Self::Decode(other.to_string()),
        }
    }
}

/// Decoded picture in top-to-bottom premultiplied linear RGBA32F sparse tiles.
#[derive(Debug, Clone)]
pub struct DecodedPicture {
    pub format: PictureFormat,
    pub width: u32,
    pub height: u32,
    pub has_alpha: bool,
    pub orientation: ExifOrientation,
    pub tiles: TileStore,
}

impl DecodedPicture {
    /// Returns the premultiplied linear RGBA32F pixel at `(x, y)` (top-left origin).
    #[must_use]
    pub fn pixel(&self, x: u32, y: u32) -> Option<[f32; 4]> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let side = TILE_SIZE as u32;
        let tx = (x / side) as i32;
        let ty = (y / side) as i32;
        let lx = (x % side) as usize;
        let ly = (y % side) as usize;
        Some(
            self.tiles
                .tile_at(tx, ty)
                .map_or([0.0; 4], |t| t.pixels()[ly * TILE_SIZE + lx]),
        )
    }

    /// Consumes this decoded picture into an [`ImageLayer`].
    pub fn into_layer(
        self,
        name: impl Into<String>,
        blend_mode: BlendMode,
        opacity: f32,
    ) -> Result<ImageLayer, ImageImportError> {
        let mut layer = ImageLayer::new(name, blend_mode, opacity)?;
        layer.tiles = self.tiles;
        Ok(layer)
    }
}

/// Summary returned when a picture is imported as a new layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportedLayer {
    pub layer_index: usize,
    pub layer_name: String,
    pub format: PictureFormat,
    pub width: u32,
    pub height: u32,
    pub has_alpha: bool,
    pub orientation: ExifOrientation,
}

#[derive(Debug, Clone, Copy)]
struct ImportUndoEntry {
    layer_index: usize,
    previous_active_layer: usize,
}

/// LIFO undo stack for layers added via picture import.
#[derive(Debug, Default, Clone)]
pub struct ImportHistory {
    entries: Vec<ImportUndoEntry>,
}

impl ImportHistory {
    /// Number of undoable imported layers currently recorded.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` when there are no imported layers to undo.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Clears recorded import undo entries.
    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

/// Per-app state held by `DesktopStudioApp::image_import`.
#[derive(Debug, Default)]
pub(crate) struct State {
    history: ImportHistory,
}

/// Parses EXIF orientation from JPEG `APP1` or PNG `eXIf` metadata segments.
///
/// Always bounds-checked and panic-free; returns [`ExifOrientation::Normal`] if
/// absent, malformed, or unsupported for the given format.
#[must_use]
pub fn parse_exif_orientation(bytes: &[u8], format: PictureFormat) -> ExifOrientation {
    match format {
        PictureFormat::Jpeg => parse_jpeg_exif_orientation(bytes),
        PictureFormat::Png => parse_png_exif_orientation(bytes),
        PictureFormat::Exr => Some(ExifOrientation::Normal),
    }
    .unwrap_or(ExifOrientation::Normal)
}

fn parse_jpeg_exif_orientation(bytes: &[u8]) -> Option<ExifOrientation> {
    if !bytes.starts_with(JPEG_SOI) {
        return None;
    }
    let mut i = 2usize;
    while i < bytes.len() {
        if bytes[i] != 0xFF {
            return None;
        }
        while i < bytes.len() && bytes[i] == 0xFF {
            i += 1;
        }
        let marker = *bytes.get(i)?;
        i += 1;
        // Stop at Start of Scan or End of Image.
        if marker == 0xDA || marker == 0xD9 {
            return None;
        }
        // Standalone markers carry no length field.
        if marker == 0x00 || marker == 0x01 || (0xD0..=0xD7).contains(&marker) || marker == 0xD8 {
            continue;
        }
        let len_bytes = bytes.get(i..i.checked_add(2)?)?;
        let seg_len = usize::from(u16::from_be_bytes([len_bytes[0], len_bytes[1]]));
        if seg_len < 2 {
            return None;
        }
        let seg_end = i.checked_add(seg_len)?;
        let payload = bytes.get(i + 2..seg_end)?;
        if marker == 0xE1
            && let Some(tiff) = payload.strip_prefix(b"Exif\0\0")
            && let Some(orientation) = parse_tiff_orientation(tiff)
        {
            return Some(orientation);
        }
        i = seg_end;
    }
    None
}

fn parse_png_exif_orientation(bytes: &[u8]) -> Option<ExifOrientation> {
    if !bytes.starts_with(PNG_SIG) {
        return None;
    }
    let mut offset = PNG_SIG.len();
    while offset.checked_add(12)? <= bytes.len() {
        let len = u32::from_be_bytes([
            bytes[offset],
            bytes[offset + 1],
            bytes[offset + 2],
            bytes[offset + 3],
        ]) as usize;
        let chunk_type = &bytes[offset + 4..offset + 8];
        let data_start = offset.checked_add(8)?;
        let data_end = data_start.checked_add(len)?;
        let next = data_end.checked_add(4)?;
        if next > bytes.len() {
            return None;
        }
        if chunk_type == b"eXIf"
            && let Some(orientation) = parse_tiff_orientation(&bytes[data_start..data_end])
        {
            return Some(orientation);
        }
        if chunk_type == b"IEND" {
            return None;
        }
        offset = next;
    }
    None
}

fn parse_tiff_orientation(tiff: &[u8]) -> Option<ExifOrientation> {
    let bo = tiff.get(0..2)?;
    let little_endian = match bo {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let read_u16 = |off: usize| -> Option<u16> {
        let b = tiff.get(off..off.checked_add(2)?)?;
        Some(if little_endian {
            u16::from_le_bytes([b[0], b[1]])
        } else {
            u16::from_be_bytes([b[0], b[1]])
        })
    };
    let read_u32 = |off: usize| -> Option<u32> {
        let b = tiff.get(off..off.checked_add(4)?)?;
        Some(if little_endian {
            u32::from_le_bytes([b[0], b[1], b[2], b[3]])
        } else {
            u32::from_be_bytes([b[0], b[1], b[2], b[3]])
        })
    };

    if read_u16(2)? != 42 {
        return None;
    }
    let ifd_offset = usize::try_from(read_u32(4)?).ok()?;
    let entry_count = usize::from(read_u16(ifd_offset)?);
    let entries_start = ifd_offset.checked_add(2)?;

    for idx in 0..entry_count {
        let entry_off = entries_start.checked_add(idx.checked_mul(12)?)?;
        // Ensure full 12-byte IFD entry is inside slice.
        if entry_off.checked_add(12)? > tiff.len() {
            return None;
        }
        let tag = read_u16(entry_off)?;
        if tag != TIFF_TAG_ORIENTATION {
            continue;
        }
        let field_type = read_u16(entry_off + 2)?;
        let count = read_u32(entry_off + 4)?;
        if field_type != TIFF_TYPE_SHORT || count != 1 {
            return None;
        }
        let value = read_u16(entry_off + 8)?;
        return ExifOrientation::from_exif_value(value);
    }
    None
}

/// Decodes PNG, JPEG, or OpenEXR bytes into top-to-bottom sparse premultiplied
/// linear RGBA32F tiles while enforcing `limits`.
pub fn decode_picture_bytes(
    bytes: &[u8],
    limits: &DecodeLimits,
) -> Result<DecodedPicture, ImageImportError> {
    if bytes.len() > limits.max_bytes {
        return Err(ImageImportError::LimitsExceeded(format!(
            "encoded input size {} bytes exceeds DecodeLimits max_bytes {}",
            bytes.len(),
            limits.max_bytes
        )));
    }
    let format = PictureFormat::detect(bytes).ok_or(ImageImportError::UnsupportedFormat)?;
    match format {
        PictureFormat::Png => decode_png_picture(bytes, limits),
        PictureFormat::Jpeg => decode_jpeg_picture(bytes, limits),
        PictureFormat::Exr => decode_exr_picture(bytes, limits),
    }
}

/// Reads and decodes a picture file within `limits`.
///
/// Checks `metadata.len()` before allocating and caps the read at
/// `limits.max_bytes + 1` bytes so growing files cannot cause unbounded allocation.
pub fn decode_picture_file(
    path: &Path,
    limits: &DecodeLimits,
) -> Result<DecodedPicture, ImageImportError> {
    let file = File::open(path).map_err(|e| ImageImportError::Io(e.to_string()))?;
    let meta = file
        .metadata()
        .map_err(|e| ImageImportError::Io(e.to_string()))?;
    let max_bytes_u64 = u64::try_from(limits.max_bytes).unwrap_or(u64::MAX);
    if meta.len() > max_bytes_u64 {
        return Err(ImageImportError::LimitsExceeded(format!(
            "file size {} bytes exceeds DecodeLimits max_bytes {}",
            meta.len(),
            limits.max_bytes
        )));
    }

    let cap = max_bytes_u64.saturating_add(1);
    let mut buf = Vec::new();
    file.take(cap)
        .read_to_end(&mut buf)
        .map_err(|e| ImageImportError::Io(e.to_string()))?;
    if buf.len() > limits.max_bytes {
        return Err(ImageImportError::LimitsExceeded(format!(
            "file grew past DecodeLimits max_bytes {}",
            limits.max_bytes
        )));
    }
    decode_picture_bytes(&buf, limits)
}

/// Decodes `bytes` and appends the picture as a new layer on top of `doc`,
/// recording an undo entry in `history`.
pub fn import_picture_bytes_as_layer(
    doc: &mut ImageDocument,
    history: &mut ImportHistory,
    name: impl Into<String>,
    bytes: &[u8],
    limits: &DecodeLimits,
) -> Result<ImportedLayer, ImageImportError> {
    let picture = decode_picture_bytes(bytes, limits)?;
    push_decoded_layer(doc, history, name, picture, 0)
}

/// Reads `path`, decodes it within `limits`, and appends the picture as a new
/// layer on top of `doc`, recording an undo entry in `history`.
pub fn import_picture_file_as_layer(
    doc: &mut ImageDocument,
    history: &mut ImportHistory,
    path: &Path,
    limits: &DecodeLimits,
) -> Result<ImportedLayer, ImageImportError> {
    let picture = decode_picture_file(path, limits)?;
    let name = layer_name_from_path(path);
    push_decoded_layer(doc, history, name, picture, 0)
}

/// Undoes the most recent picture import by removing the imported layer from `doc`.
pub fn undo_imported_layer(
    doc: &mut ImageDocument,
    history: &mut ImportHistory,
) -> Result<ImageLayer, ImageImportError> {
    let Some(entry) = history.entries.last().copied() else {
        return Err(ImageImportError::UndoEmpty);
    };
    if entry.layer_index >= doc.layer_count() || doc.layer_count() <= 1 {
        return Err(ImageImportError::UndoMismatch {
            expected_index: entry.layer_index,
            actual_layers: doc.layer_count(),
        });
    }
    let removed = doc.remove_layer(entry.layer_index)?;
    let _ = history.entries.pop();
    Ok(removed)
}

fn layer_name_from_path(path: &Path) -> String {
    path.file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_LAYER_NAME)
        .to_string()
}

fn push_decoded_layer(
    doc: &mut ImageDocument,
    history: &mut ImportHistory,
    name: impl Into<String>,
    picture: DecodedPicture,
    previous_active_layer: usize,
) -> Result<ImportedLayer, ImageImportError> {
    let layer_name = name.into();
    let format = picture.format;
    let width = picture.width;
    let height = picture.height;
    let has_alpha = picture.has_alpha;
    let orientation = picture.orientation;
    let layer = picture.into_layer(layer_name.clone(), BlendMode::Normal, 1.0)?;

    let mut layers = doc.layers().to_vec();
    let layer_index = layers.len();
    layers.push(layer);
    *doc =
        ImageDocument::from_restored_parts(doc.width(), doc.height(), layers, doc.stroke_count())?;
    history.entries.push(ImportUndoEntry {
        layer_index,
        previous_active_layer,
    });

    Ok(ImportedLayer {
        layer_index,
        layer_name,
        format,
        width,
        height,
        has_alpha,
        orientation,
    })
}

impl DesktopStudioApp {
    /// Imports PNG, JPEG, or OpenEXR bytes as a new layer in the active Image Studio document.
    ///
    /// If no multi-layer `ImageDocument` is active yet, initializes one sized to the
    /// imported picture (with a `"Base"` layer beneath the imported layer so undo can
    /// remove the imported layer cleanly).
    pub fn import_image_bytes(
        &mut self,
        name: impl Into<String>,
        bytes: &[u8],
        limits: &DecodeLimits,
    ) -> Result<ImportedLayer, ImageImportError> {
        let picture = decode_picture_bytes(bytes, limits)?;
        let previous_active = self.workspace.interactive.active_image_layer_index();
        if self.workspace.interactive.image_doc.is_none() {
            self.workspace.interactive.image_doc =
                Some(ImageDocument::new(picture.width, picture.height)?);
        }
        let doc = self
            .workspace
            .interactive
            .image_doc
            .as_mut()
            .expect("initialized");
        if doc.has_active_stroke() {
            let _ = doc.finish_interactive_stroke();
        }
        let imported = push_decoded_layer(
            doc,
            &mut self.image_import.history,
            name,
            picture,
            previous_active,
        )?;
        self.workspace.interactive.image_active_layer = imported.layer_index;
        self.workspace.interactive.image_preview_cache.invalidate();
        Ok(imported)
    }

    /// Imports a PNG, JPEG, or OpenEXR file as a new layer in the active Image Studio document.
    pub fn import_image_file(
        &mut self,
        path: &Path,
        limits: &DecodeLimits,
    ) -> Result<ImportedLayer, ImageImportError> {
        let picture = decode_picture_file(path, limits)?;
        let previous_active = self.workspace.interactive.active_image_layer_index();
        if self.workspace.interactive.image_doc.is_none() {
            self.workspace.interactive.image_doc =
                Some(ImageDocument::new(picture.width, picture.height)?);
        }
        let doc = self
            .workspace
            .interactive
            .image_doc
            .as_mut()
            .expect("initialized");
        if doc.has_active_stroke() {
            let _ = doc.finish_interactive_stroke();
        }
        let imported = push_decoded_layer(
            doc,
            &mut self.image_import.history,
            layer_name_from_path(path),
            picture,
            previous_active,
        )?;
        self.workspace.interactive.image_active_layer = imported.layer_index;
        self.workspace.interactive.image_preview_cache.invalidate();
        Ok(imported)
    }

    /// Undoes the most recent picture import, removing the imported layer from the active document.
    pub fn undo_image_import(&mut self) -> Result<ImageLayer, ImageImportError> {
        let Some(entry) = self.image_import.history.entries.last().copied() else {
            return Err(ImageImportError::UndoEmpty);
        };
        let Some(doc) = self.workspace.interactive.image_doc.as_mut() else {
            return Err(ImageImportError::UndoMismatch {
                expected_index: entry.layer_index,
                actual_layers: 0,
            });
        };
        if doc.has_active_stroke() {
            let _ = doc.finish_interactive_stroke();
        }
        let removed = undo_imported_layer(doc, &mut self.image_import.history)?;
        self.workspace.interactive.image_active_layer = entry
            .previous_active_layer
            .min(doc.layer_count().saturating_sub(1));
        self.workspace.interactive.image_preview_cache.invalidate();
        Ok(removed)
    }
}

fn check_output_orientation_limits(
    src_w: u32,
    src_h: u32,
    orientation: ExifOrientation,
    limits: &DecodeLimits,
) -> Result<(u32, u32), ImageImportError> {
    let (out_w, out_h) = orientation.output_dimensions(src_w, src_h);
    if out_w == 0 || out_h == 0 || out_w > limits.max_width || out_h > limits.max_height {
        return Err(ImageImportError::LimitsExceeded(format!(
            "oriented dimensions {out_w}x{out_h} exceed DecodeLimits {}x{}",
            limits.max_width, limits.max_height
        )));
    }
    Ok((out_w, out_h))
}

#[inline]
fn srgb_f32_to_linear(s: f32) -> f32 {
    let s = s.clamp(0.0, 1.0);
    if s <= 0.04045 {
        s / 12.92
    } else {
        ((s + 0.055) / 1.055).powf(2.4)
    }
}

#[inline]
fn straight_linear_to_premul(r: f32, g: f32, b: f32, a: f32) -> [f32; 4] {
    let a = a.clamp(0.0, 1.0);
    if a == 0.0 {
        return [0.0; 4];
    }
    [
        (r * a).clamp(0.0, a),
        (g * a).clamp(0.0, a),
        (b * a).clamp(0.0, a),
        a,
    ]
}

#[inline]
fn sanitize_premul_linear(r: f32, g: f32, b: f32, a: f32) -> [f32; 4] {
    let a = if a.is_finite() {
        a.clamp(0.0, 1.0)
    } else {
        0.0
    };
    if a == 0.0 {
        return [0.0; 4];
    }
    let clamp_ch = |v: f32| {
        if v.is_finite() { v.clamp(0.0, a) } else { 0.0 }
    };
    [clamp_ch(r), clamp_ch(g), clamp_ch(b), a]
}

fn build_tile_store<F>(
    src_w: u32,
    src_h: u32,
    orientation: ExifOrientation,
    mut sample_src: F,
) -> Result<TileStore, ImageImportError>
where
    F: FnMut(usize, usize) -> [f32; 4],
{
    let (out_w, out_h) = orientation.output_dimensions(src_w, src_h);
    let src_w_us = src_w as usize;
    let src_h_us = src_h as usize;
    let side = TILE_SIZE as u32;

    let mut store = TileStore::new();
    let mut tile_buf = vec![[0.0_f32; 4]; TILE_PIXEL_COUNT];

    for ty in 0..out_h.div_ceil(side) {
        let y0 = ty * side;
        let max_ly = side.min(out_h - y0);
        for tx in 0..out_w.div_ceil(side) {
            let x0 = tx * side;
            let max_lx = side.min(out_w - x0);
            let mut non_empty = false;

            for ly in 0..max_ly {
                let dy = (y0 + ly) as usize;
                let dst_row = (ly as usize) * TILE_SIZE;
                for lx in 0..max_lx {
                    let dx = (x0 + lx) as usize;
                    let (sx, sy) = orientation.map_dst_to_src(dx, dy, src_w_us, src_h_us);
                    let px = sample_src(sx, sy);
                    if px != [0.0; 4] {
                        non_empty = true;
                    }
                    tile_buf[dst_row + (lx as usize)] = px;
                }
            }

            if non_empty {
                let filled = std::mem::replace(&mut tile_buf, vec![[0.0_f32; 4]; TILE_PIXEL_COUNT]);
                let tile = Tile::from_pixels(filled).map_err(ImageDocError::from)?;
                store.write_tile(tx as i32, ty as i32, tile);
            } else {
                // Ensure the reused buffer stays clean for the next tile.
                tile_buf.fill([0.0; 4]);
            }
        }
    }

    Ok(store)
}

fn validate_png_payload_len(raw: &DecodedPng) -> Result<usize, ImageImportError> {
    let w = raw.width as usize;
    let h = raw.height as usize;
    let row_bytes = match &raw.color_type {
        PngColorType::Grey => match raw.bit_depth {
            1 | 2 | 4 | 8 => w
                .checked_mul(usize::from(raw.bit_depth))
                .ok_or_else(|| ImageImportError::Decode("PNG row size overflow".into()))?
                .div_ceil(8),
            16 => w
                .checked_mul(2)
                .ok_or_else(|| ImageImportError::Decode("PNG row size overflow".into()))?,
            d => {
                return Err(ImageImportError::Decode(format!(
                    "unsupported PNG bit depth {d}"
                )));
            }
        },
        PngColorType::GreyAlpha => match raw.bit_depth {
            8 => w
                .checked_mul(2)
                .ok_or_else(|| ImageImportError::Decode("PNG row size overflow".into()))?,
            16 => w
                .checked_mul(4)
                .ok_or_else(|| ImageImportError::Decode("PNG row size overflow".into()))?,
            d => {
                return Err(ImageImportError::Decode(format!(
                    "unsupported PNG bit depth {d}"
                )));
            }
        },
        PngColorType::Rgb => match raw.bit_depth {
            8 => w
                .checked_mul(3)
                .ok_or_else(|| ImageImportError::Decode("PNG row size overflow".into()))?,
            16 => w
                .checked_mul(6)
                .ok_or_else(|| ImageImportError::Decode("PNG row size overflow".into()))?,
            d => {
                return Err(ImageImportError::Decode(format!(
                    "unsupported PNG bit depth {d}"
                )));
            }
        },
        PngColorType::Rgba => match raw.bit_depth {
            8 => w
                .checked_mul(4)
                .ok_or_else(|| ImageImportError::Decode("PNG row size overflow".into()))?,
            16 => w
                .checked_mul(8)
                .ok_or_else(|| ImageImportError::Decode("PNG row size overflow".into()))?,
            d => {
                return Err(ImageImportError::Decode(format!(
                    "unsupported PNG bit depth {d}"
                )));
            }
        },
        PngColorType::Indexed { palette_rgb, .. } => {
            if !matches!(raw.bit_depth, 1 | 2 | 4 | 8) {
                return Err(ImageImportError::Decode(format!(
                    "unsupported indexed PNG bit depth {}",
                    raw.bit_depth
                )));
            }
            if palette_rgb.is_empty() || !palette_rgb.len().is_multiple_of(3) {
                return Err(ImageImportError::Decode(
                    "invalid PNG palette length".into(),
                ));
            }
            w.checked_mul(usize::from(raw.bit_depth))
                .ok_or_else(|| ImageImportError::Decode("PNG row size overflow".into()))?
                .div_ceil(8)
        }
    };
    let expected = row_bytes
        .checked_mul(h)
        .ok_or_else(|| ImageImportError::Decode("PNG payload size overflow".into()))?;
    if raw.data.len() != expected {
        return Err(ImageImportError::Decode(format!(
            "PNG payload length {} != expected {expected}",
            raw.data.len()
        )));
    }
    Ok(row_bytes)
}

#[inline]
fn sample_packed(row: &[u8], x: usize, bit_depth: u8) -> u8 {
    let bpp = usize::from(bit_depth);
    let bit_idx = x * bpp;
    let byte = row[bit_idx / 8];
    let shift = 8 - bpp - (bit_idx % 8);
    let mask = ((1_u16 << bit_depth) - 1) as u8;
    (byte >> shift) & mask
}

#[inline]
fn sub_byte_to_u8(bit_depth: u8, sample: u8) -> u8 {
    match bit_depth {
        1 => sample * 255,
        2 => sample * 85,
        4 => sample * 17,
        _ => sample,
    }
}

fn decode_png_picture(
    bytes: &[u8],
    limits: &DecodeLimits,
) -> Result<DecodedPicture, ImageImportError> {
    let orientation = parse_exif_orientation(bytes, PictureFormat::Png);
    let raw = decode_png_raw(bytes, limits)?;
    let (out_w, out_h) =
        check_output_orientation_limits(raw.width, raw.height, orientation, limits)?;
    let row_bytes = validate_png_payload_len(&raw)?;
    let has_alpha = match &raw.color_type {
        PngColorType::Rgba | PngColorType::GreyAlpha => true,
        PngColorType::Indexed { trns_alpha, .. } => {
            trns_alpha.as_ref().is_some_and(|t| !t.is_empty())
        }
        PngColorType::Grey | PngColorType::Rgb => false,
    };

    let data = &raw.data;
    let bit_depth = raw.bit_depth;
    let tiles = build_tile_store(raw.width, raw.height, orientation, |sx, sy| {
        let row = &data[sy * row_bytes..(sy + 1) * row_bytes];
        match &raw.color_type {
            PngColorType::Rgba if bit_depth == 8 => {
                let i = sx * 4;
                straight_linear_to_premul(
                    srgb_u8_to_linear(row[i]),
                    srgb_u8_to_linear(row[i + 1]),
                    srgb_u8_to_linear(row[i + 2]),
                    f32::from(row[i + 3]) / 255.0,
                )
            }
            PngColorType::Rgba => {
                let i = sx * 8;
                let r = f32::from(u16::from_be_bytes([row[i], row[i + 1]])) / 65535.0;
                let g = f32::from(u16::from_be_bytes([row[i + 2], row[i + 3]])) / 65535.0;
                let b = f32::from(u16::from_be_bytes([row[i + 4], row[i + 5]])) / 65535.0;
                let a = f32::from(u16::from_be_bytes([row[i + 6], row[i + 7]])) / 65535.0;
                straight_linear_to_premul(
                    srgb_f32_to_linear(r),
                    srgb_f32_to_linear(g),
                    srgb_f32_to_linear(b),
                    a,
                )
            }
            PngColorType::Rgb if bit_depth == 8 => {
                let i = sx * 3;
                straight_linear_to_premul(
                    srgb_u8_to_linear(row[i]),
                    srgb_u8_to_linear(row[i + 1]),
                    srgb_u8_to_linear(row[i + 2]),
                    1.0,
                )
            }
            PngColorType::Rgb => {
                let i = sx * 6;
                let r = f32::from(u16::from_be_bytes([row[i], row[i + 1]])) / 65535.0;
                let g = f32::from(u16::from_be_bytes([row[i + 2], row[i + 3]])) / 65535.0;
                let b = f32::from(u16::from_be_bytes([row[i + 4], row[i + 5]])) / 65535.0;
                straight_linear_to_premul(
                    srgb_f32_to_linear(r),
                    srgb_f32_to_linear(g),
                    srgb_f32_to_linear(b),
                    1.0,
                )
            }
            PngColorType::GreyAlpha if bit_depth == 8 => {
                let i = sx * 2;
                let g = srgb_u8_to_linear(row[i]);
                let a = f32::from(row[i + 1]) / 255.0;
                straight_linear_to_premul(g, g, g, a)
            }
            PngColorType::GreyAlpha => {
                let i = sx * 4;
                let g = srgb_f32_to_linear(
                    f32::from(u16::from_be_bytes([row[i], row[i + 1]])) / 65535.0,
                );
                let a = f32::from(u16::from_be_bytes([row[i + 2], row[i + 3]])) / 65535.0;
                straight_linear_to_premul(g, g, g, a)
            }
            PngColorType::Grey if bit_depth == 16 => {
                let i = sx * 2;
                let g = srgb_f32_to_linear(
                    f32::from(u16::from_be_bytes([row[i], row[i + 1]])) / 65535.0,
                );
                straight_linear_to_premul(g, g, g, 1.0)
            }
            PngColorType::Grey => {
                let raw_g = if bit_depth == 8 {
                    row[sx]
                } else {
                    sub_byte_to_u8(bit_depth, sample_packed(row, sx, bit_depth))
                };
                let g = srgb_u8_to_linear(raw_g);
                straight_linear_to_premul(g, g, g, 1.0)
            }
            PngColorType::Indexed {
                palette_rgb,
                trns_alpha,
            } => {
                let idx = usize::from(if bit_depth == 8 {
                    row[sx]
                } else {
                    sample_packed(row, sx, bit_depth)
                });
                let base = idx * 3;
                if base + 2 >= palette_rgb.len() {
                    return [0.0; 4];
                }
                let a = trns_alpha
                    .as_ref()
                    .and_then(|t| t.get(idx).copied())
                    .unwrap_or(255);
                straight_linear_to_premul(
                    srgb_u8_to_linear(palette_rgb[base]),
                    srgb_u8_to_linear(palette_rgb[base + 1]),
                    srgb_u8_to_linear(palette_rgb[base + 2]),
                    f32::from(a) / 255.0,
                )
            }
        }
    })?;

    Ok(DecodedPicture {
        format: PictureFormat::Png,
        width: out_w,
        height: out_h,
        has_alpha,
        orientation,
        tiles,
    })
}

fn decode_jpeg_picture(
    bytes: &[u8],
    limits: &DecodeLimits,
) -> Result<DecodedPicture, ImageImportError> {
    let orientation = parse_exif_orientation(bytes, PictureFormat::Jpeg);
    let img: Image = decode_jpeg(bytes, limits)?;
    if img.sample != SampleFormat::U8 {
        return Err(ImageImportError::Decode(
            "unexpected non-U8 JPEG sample format".into(),
        ));
    }
    let (out_w, out_h) =
        check_output_orientation_limits(img.width, img.height, orientation, limits)?;
    let ch = usize::from(img.channels);
    if ch != 1 && ch != 3 {
        return Err(ImageImportError::Decode(format!(
            "unsupported JPEG channel count {ch}"
        )));
    }
    let src_w = img.width as usize;
    let data = &img.data;
    let tiles = build_tile_store(img.width, img.height, orientation, |sx, sy| {
        let base = (sy * src_w + sx) * ch;
        if ch == 1 {
            let g = srgb_u8_to_linear(data[base]);
            straight_linear_to_premul(g, g, g, 1.0)
        } else {
            straight_linear_to_premul(
                srgb_u8_to_linear(data[base]),
                srgb_u8_to_linear(data[base + 1]),
                srgb_u8_to_linear(data[base + 2]),
                1.0,
            )
        }
    })?;

    Ok(DecodedPicture {
        format: PictureFormat::Jpeg,
        width: out_w,
        height: out_h,
        has_alpha: false,
        orientation,
        tiles,
    })
}

#[inline]
fn f16_bits_to_f32(bits: u16) -> f32 {
    let sign = u32::from(bits >> 15) << 31;
    let exp = u32::from((bits >> 10) & 0x1F);
    let frac = u32::from(bits & 0x03FF);
    let f32_bits = if exp == 0 {
        if frac == 0 {
            sign
        } else {
            let mut m = frac;
            let mut e = -14_i32;
            while (m & 0x0400) == 0 {
                m <<= 1;
                e -= 1;
            }
            m &= 0x03FF;
            let f32_exp = ((e + 127) as u32) << 23;
            sign | f32_exp | (m << 13)
        }
    } else if exp == 31 {
        sign | 0x7F80_0000 | (frac << 13)
    } else {
        let f32_exp = (exp + 112) << 23;
        sign | f32_exp | (frac << 13)
    };
    f32::from_bits(f32_bits)
}

#[inline]
fn sample_exr_channel(ch: Option<&ExrChannel>, idx: usize, default: f32) -> f32 {
    let Some(channel) = ch else {
        return default;
    };
    match &channel.samples {
        ExrSamples::F16Bits(v) => v.get(idx).copied().map_or(default, f16_bits_to_f32),
        ExrSamples::F32Bits(v) => v.get(idx).copied().map_or(default, f32::from_bits),
        ExrSamples::U32(v) => v
            .get(idx)
            .copied()
            .map_or(default, |u| (u as f64 / f64::from(u32::MAX)) as f32),
    }
}

fn decode_exr_picture(
    bytes: &[u8],
    limits: &DecodeLimits,
) -> Result<DecodedPicture, ImageImportError> {
    let exr = decode_exr(bytes, limits)?;
    let layer = exr
        .layers
        .first()
        .ok_or_else(|| ImageImportError::Decode("EXR contains no layers".into()))?;
    if layer.width == 0 || layer.height == 0 {
        return Err(ImageImportError::Decode(
            "EXR layer has zero dimensions".into(),
        ));
    }

    let find_ch = |name: &str| layer.channels.iter().find(|c| c.name == name);
    let r_ch = find_ch("R");
    let g_ch = find_ch("G");
    let b_ch = find_ch("B");
    let a_ch = find_ch("A");
    let y_ch = find_ch("Y");

    let has_rgb = r_ch.is_some() || g_ch.is_some() || b_ch.is_some();
    if !has_rgb && y_ch.is_none() && a_ch.is_none() {
        return Err(ImageImportError::Decode(
            "EXR layer has no supported color/alpha channels (R, G, B, A, Y)".into(),
        ));
    }

    let src_w = layer.width as usize;
    let has_alpha = a_ch.is_some();
    // OpenEXR stores linear premultiplied (associated) RGBA in top-to-bottom order.
    let tiles = build_tile_store(
        layer.width,
        layer.height,
        ExifOrientation::Normal,
        |sx, sy| {
            let idx = sy * src_w + sx;
            let a = sample_exr_channel(a_ch, idx, 1.0);
            if has_rgb {
                let r = sample_exr_channel(r_ch, idx, 0.0);
                let g = sample_exr_channel(g_ch, idx, 0.0);
                let b = sample_exr_channel(b_ch, idx, 0.0);
                sanitize_premul_linear(r, g, b, a)
            } else if y_ch.is_some() {
                let y = sample_exr_channel(y_ch, idx, 0.0);
                sanitize_premul_linear(y, y, y, a)
            } else {
                sanitize_premul_linear(0.0, 0.0, 0.0, a)
            }
        },
    )?;

    Ok(DecodedPicture {
        format: PictureFormat::Exr,
        width: layer.width,
        height: layer.height,
        has_alpha,
        orientation: ExifOrientation::Normal,
        tiles,
    })
}
