//! Multilayer [`ImageDocument`] persistence for `StudioSessionData::studio_docs`.
//!
//! Format `BSIMG 1` is a deterministic, pure-ASCII UTF-8 text envelope containing
//! document dimensions, active layer / preview / stabilizer controls, per-layer
//! metadata (name, visibility, exact IEEE-754 opacity/roughness/metallic bits,
//! W3C blend mode), and sparse 256×256 RGBA32F pixel tiles and f32 mask tiles
//! compressed with a lossless row-aware RLE codec and canonical RFC 4648 base64.
//!
//! Parsing (`prepare`) is completely pure and fail-closed: it validates versions,
//! dimensions, bounds, canonical tile ordering, strict base64/hex, finite values,
//! premultiplied pixel invariants, mask invariants, zip-bomb tile caps, and
//! trailing data without mutating [`DesktopStudioApp`] or panicking.

use std::fmt::Write as _;

use raster::layer::BlendMode;
use raster::mask::Mask;
use raster::tile::{TILE_PIXEL_COUNT, TILE_SIZE, Tile, TileStore};

use crate::DesktopStudioApp;
use crate::studio_shell::{ImageDocument, ImageLayer, ImagePreviewChannel};

/// Stable key in `StudioSessionData::studio_docs` (matches `StudioDoc::ImageDoc::doc_name()`).
pub const DOC_KEY: &str = "image_doc";

const FORMAT_HEADER: &str = "BSIMG 1";
const MAX_PAYLOAD_BYTES: usize = 8 << 20;
const MAX_DIM: u32 = 4096;
const MAX_LAYERS: usize = 64;
const MAX_LAYER_NAME_BYTES: usize = 1024;
/// Caps total decompressed tile memory across all layers to prevent zip-bomb DoS.
pub(crate) const MAX_TOTAL_PIXEL_TILES: usize = 256;
pub(crate) const MAX_TOTAL_MASK_TILES: usize = 256;
/// Upper bounds on compressed binary tile size before base64 decoding.
pub(crate) const MAX_COMPRESSED_RGBA_TILE_BYTES: usize = 1_200_000;
pub(crate) const MAX_COMPRESSED_MASK_TILE_BYTES: usize = 350_000;

/// Upper bound on the length of any `BSIMG 1` text that satisfies the format's
/// dimension, layer, name, tile-count and per-tile limits. An archive stores the
/// document outside the session text, so only these limits apply to it.
pub(crate) const ARCHIVE_BYTES: usize = max_header_bytes()
    + MAX_LAYERS * max_layer_bytes()
    + MAX_TOTAL_PIXEL_TILES * max_tile_line_bytes("tile=", MAX_COMPRESSED_RGBA_TILE_BYTES)
    + MAX_TOTAL_MASK_TILES * max_tile_line_bytes("mtile=", MAX_COMPRESSED_MASK_TILE_BYTES)
    + "end".len();

const fn decimal_len(mut n: u64) -> usize {
    let mut len = 1;
    while n >= 10 {
        n /= 10;
        len += 1;
    }
    len
}

const fn max_header_bytes() -> usize {
    FORMAT_HEADER.len()
        + "\nwidth=\nheight=\n".len()
        + 2 * decimal_len(MAX_DIM as u64)
        + "active_layer=\n".len()
        + decimal_len(MAX_LAYERS as u64 - 1)
        + "preview_channel=\n".len()
        + ImagePreviewChannel::ActiveLayer.as_key().len()
        + "stabilize=0\nstroke_count=\n".len()
        + decimal_len(u64::MAX)
        + "layers=\n".len()
        + decimal_len(MAX_LAYERS as u64)
}

const fn max_layer_bytes() -> usize {
    "layer_start\nname=\nvisible=0\n".len()
        + 2 * MAX_LAYER_NAME_BYTES
        + "opacity=00000000\nblend=\n".len()
        + blend_mode_key(BlendMode::ColorDodge).len()
        + "roughness=00000000\nmetallic=00000000\n".len()
        + "tiles=\n".len()
        + decimal_len(MAX_TOTAL_PIXEL_TILES as u64)
        + "mask=some \n".len()
        + decimal_len(MAX_TOTAL_MASK_TILES as u64)
        + "layer_end\n".len()
}

const fn max_tile_line_bytes(prefix: &str, compressed: usize) -> usize {
    let last_coord = MAX_DIM.div_ceil(TILE_SIZE as u32) - 1;
    prefix.len() + 2 * decimal_len(last_coord as u64) + ", \n".len() + compressed.div_ceil(3) * 4
}

const OP_REPEAT_SHORT_BASE: u8 = 0x80;
const OP_REPEAT_SHORT_MAX: usize = 65;
const OP_REPEAT_LONG: u8 = 0xC0;
const OP_REPEAT_ZERO: u8 = 0xC1;
const OP_REPEAT_ROW: u8 = 0xC2;

const BASE64_TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Fully validated multilayer image document and interactive view state ready for
/// infallible installation into [`DesktopStudioApp`].
#[derive(Clone, Debug)]
pub struct PreparedImageDoc {
    document: ImageDocument,
    active_layer: usize,
    preview_channel: ImagePreviewChannel,
    stabilize: bool,
}

impl PreparedImageDoc {
    #[must_use]
    pub fn document(&self) -> &ImageDocument {
        &self.document
    }

    #[must_use]
    pub fn active_layer(&self) -> usize {
        self.active_layer
    }

    #[must_use]
    pub fn preview_channel(&self) -> ImagePreviewChannel {
        self.preview_channel
    }

    #[must_use]
    pub fn stabilize(&self) -> bool {
        self.stabilize
    }
}

/// Captures the editable multilayer [`ImageDocument`] and its interactive layer/channel
/// settings into a compact deterministic text payload.
///
/// Returns `Ok(None)` when there is no document in either view.
pub fn capture(app: &DesktopStudioApp) -> Result<Option<String>, String> {
    capture_within(app, MAX_PAYLOAD_BYTES)
}

/// Captures the same canonical text as [`capture`] for storage outside the
/// session text, where the embedded payload size does not apply.
pub(crate) fn capture_archive(app: &DesktopStudioApp) -> Result<Option<String>, String> {
    capture_within(app, ARCHIVE_BYTES)
}

fn capture_within(app: &DesktopStudioApp, max_bytes: usize) -> Result<Option<String>, String> {
    let interactive = &app.workspace.interactive;
    let Some(doc) = interactive.editable_image_doc() else {
        return Ok(None);
    };
    let active_layer = interactive.editable_image_layer_index();
    let encoded = encode_document_within(
        doc,
        active_layer,
        interactive.image_preview_channel,
        interactive.image_stabilize,
        max_bytes,
    )?;
    Ok(Some(encoded))
}

/// Validates that `doc` encodes into a `BSIMG 1` payload within the 8 MiB
/// project-save limit using the real encoder, returning the encoded byte length.
pub(crate) fn validate_encoded_size(
    doc: &ImageDocument,
    active_layer: usize,
    preview_channel: ImagePreviewChannel,
    stabilize: bool,
) -> Result<usize, String> {
    encode_document(doc, active_layer, preview_channel, stabilize).map(|encoded| encoded.len())
}

/// Parses and fully validates a serialized `BSIMG 1` document payload without
/// mutating any application state.
pub fn prepare(payload: &str) -> Result<PreparedImageDoc, String> {
    prepare_within(payload, MAX_PAYLOAD_BYTES)
}

/// Validates text from [`capture_archive`] exactly as [`prepare`] does, apart
/// from the embedded payload size.
pub(crate) fn prepare_archive(payload: &str) -> Result<PreparedImageDoc, String> {
    prepare_within(payload, ARCHIVE_BYTES)
}

fn prepare_within(payload: &str, max_bytes: usize) -> Result<PreparedImageDoc, String> {
    if payload.len() > max_bytes {
        return Err(format!(
            "image_doc payload exceeds maximum size ({} > {max_bytes} bytes)",
            payload.len()
        ));
    }
    if payload.is_empty() {
        return Err("image_doc payload is empty".into());
    }

    let mut lines = payload.split('\n');
    let header = lines.next().ok_or("missing image_doc header")?;
    if header != FORMAT_HEADER {
        return Err(format!(
            "unsupported image_doc header '{header}' (expected '{FORMAT_HEADER}')"
        ));
    }

    let width = parse_u32_strict(expect_field(&mut lines, "width=")?)?;
    let height = parse_u32_strict(expect_field(&mut lines, "height=")?)?;
    if width == 0 || height == 0 || width > MAX_DIM || height > MAX_DIM {
        return Err(format!(
            "image_doc dimensions out of range: {width}x{height} (must be 1..={MAX_DIM})"
        ));
    }

    let active_layer = parse_usize_strict(expect_field(&mut lines, "active_layer=")?)?;
    let preview_channel_raw = expect_field(&mut lines, "preview_channel=")?;
    let preview_channel = ImagePreviewChannel::from_key(preview_channel_raw)
        .ok_or_else(|| format!("unknown image_doc preview_channel '{preview_channel_raw}'"))?;
    let stabilize = parse_bool_strict(expect_field(&mut lines, "stabilize=")?)?;
    let stroke_count = parse_u64_strict(expect_field(&mut lines, "stroke_count=")?)?;
    let layer_count = parse_usize_strict(expect_field(&mut lines, "layers=")?)?;
    if layer_count == 0 || layer_count > MAX_LAYERS {
        return Err(format!(
            "image_doc layer count out of range: {layer_count} (must be 1..={MAX_LAYERS})"
        ));
    }
    if active_layer >= layer_count {
        return Err(format!(
            "image_doc active_layer {active_layer} out of range for {layer_count} layers"
        ));
    }

    let side = TILE_SIZE as u32;
    let tiles_x = width.div_ceil(side) as i32;
    let tiles_y = height.div_ceil(side) as i32;
    let max_canvas_tiles = (tiles_x as usize)
        .checked_mul(tiles_y as usize)
        .ok_or("image_doc tile grid overflow")?;

    let mut layers = Vec::with_capacity(layer_count);
    let mut total_pixel_tiles = 0usize;
    let mut total_mask_tiles = 0usize;

    for layer_idx in 0..layer_count {
        let start = lines
            .next()
            .ok_or_else(|| format!("truncated image_doc before layer {layer_idx}"))?;
        if start != "layer_start" {
            return Err(format!(
                "expected 'layer_start' for layer {layer_idx}, got '{start}'"
            ));
        }

        let name = decode_hex_utf8(expect_field(&mut lines, "name=")?, MAX_LAYER_NAME_BYTES)?;
        let visible = parse_bool_strict(expect_field(&mut lines, "visible=")?)?;
        let opacity = parse_unit_f32_hex(expect_field(&mut lines, "opacity=")?, "opacity")?;
        let blend_raw = expect_field(&mut lines, "blend=")?;
        let blend_mode = blend_mode_from_key(blend_raw)
            .ok_or_else(|| format!("unknown image_doc blend mode '{blend_raw}'"))?;
        let default_roughness =
            parse_unit_f32_hex(expect_field(&mut lines, "roughness=")?, "roughness")?;
        let default_metallic =
            parse_unit_f32_hex(expect_field(&mut lines, "metallic=")?, "metallic")?;

        let tile_count = parse_usize_strict(expect_field(&mut lines, "tiles=")?)?;
        if tile_count > max_canvas_tiles {
            return Err(format!(
                "layer {layer_idx} tile count {tile_count} exceeds canvas grid ({max_canvas_tiles})"
            ));
        }
        total_pixel_tiles = total_pixel_tiles
            .checked_add(tile_count)
            .filter(|&n| n <= MAX_TOTAL_PIXEL_TILES)
            .ok_or_else(|| {
                format!("image_doc pixel tile count exceeds limit ({MAX_TOTAL_PIXEL_TILES})")
            })?;

        let mut tiles = TileStore::new();
        let mut prev_coord: Option<(i32, i32)> = None;
        for _ in 0..tile_count {
            let line = expect_field(&mut lines, "tile=")?;
            let (coord, b64) = parse_tile_header(line, tiles_x, tiles_y, prev_coord)?;
            prev_coord = Some(coord);
            let compressed = decode_base64_strict(b64, MAX_COMPRESSED_RGBA_TILE_BYTES)?;
            let raw_pixels = decode_rle_rgba_tile(&compressed)?;
            let tile = Tile::from_pixels(raw_pixels).map_err(|e| format!("invalid tile: {e}"))?;
            if tile.is_empty() {
                return Err(format!(
                    "non-canonical empty pixel tile at ({}, {})",
                    coord.0, coord.1
                ));
            }
            tiles.write_tile(coord.0, coord.1, tile);
        }

        let mask_field = expect_field(&mut lines, "mask=")?;
        let mask = if mask_field == "none" {
            None
        } else if let Some(count_str) = mask_field.strip_prefix("some ") {
            let mask_tile_count = parse_usize_strict(count_str)?;
            if mask_tile_count > max_canvas_tiles {
                return Err(format!(
                    "layer {layer_idx} mask tile count {mask_tile_count} exceeds canvas grid ({max_canvas_tiles})"
                ));
            }
            total_mask_tiles = total_mask_tiles
                .checked_add(mask_tile_count)
                .filter(|&n| n <= MAX_TOTAL_MASK_TILES)
                .ok_or_else(|| {
                    format!("image_doc mask tile count exceeds limit ({MAX_TOTAL_MASK_TILES})")
                })?;

            let mut mask = Mask::new();
            let mut prev_mcoord: Option<(i32, i32)> = None;
            for _ in 0..mask_tile_count {
                let line = expect_field(&mut lines, "mtile=")?;
                let (coord, b64) = parse_tile_header(line, tiles_x, tiles_y, prev_mcoord)?;
                prev_mcoord = Some(coord);
                let compressed = decode_base64_strict(b64, MAX_COMPRESSED_MASK_TILE_BYTES)?;
                let values = decode_rle_mask_tile(&compressed)?;
                if values.iter().all(|&v| v == 0.0) {
                    return Err(format!(
                        "non-canonical empty mask tile at ({}, {})",
                        coord.0, coord.1
                    ));
                }
                mask.write_tile(coord.0, coord.1, values)
                    .map_err(|e| format!("invalid mask tile: {e}"))?;
            }
            Some(mask)
        } else {
            return Err(format!("invalid image_doc mask header '{mask_field}'"));
        };

        let end_layer = lines
            .next()
            .ok_or_else(|| format!("truncated image_doc before layer_end {layer_idx}"))?;
        if end_layer != "layer_end" {
            return Err(format!(
                "expected 'layer_end' for layer {layer_idx}, got '{end_layer}'"
            ));
        }

        layers.push(ImageLayer {
            name,
            visible,
            opacity,
            blend_mode,
            tiles,
            mask,
            default_roughness,
            default_metallic,
        });
    }

    let trailer = lines.next().ok_or("truncated image_doc before 'end'")?;
    if trailer != "end" {
        return Err(format!("expected 'end' trailer, got '{trailer}'"));
    }
    if lines.next().is_some() {
        return Err("trailing data after image_doc 'end'".into());
    }

    let document = ImageDocument::from_restored_parts(width, height, layers, stroke_count)
        .map_err(|e| format!("failed to construct image_doc: {e}"))?;

    Ok(PreparedImageDoc {
        document,
        active_layer,
        preview_channel,
        stabilize,
    })
}

/// Infallibly installs a validated [`PreparedImageDoc`] into [`DesktopStudioApp`],
/// keeping active layer, preview channel, stabilizer, and preview cache invariants
/// consistent with [`crate::studio_shell::StudioInteractiveState`].
pub fn install(app: &mut DesktopStudioApp, prepared: PreparedImageDoc) {
    app.image_import = Default::default();
    let interactive = &mut app.workspace.interactive;
    interactive.inactive_image_doc = None;
    interactive.image_doc = Some(prepared.document);
    interactive.image_active_layer = prepared.active_layer;
    interactive.image_preview_channel = prepared.preview_channel;
    interactive.image_stabilize = prepared.stabilize;
    interactive.image_preview_cache.invalidate();
}

/// Resets multi-layer Image Studio state to its clean inactive default (e.g. when
/// applying a session that contains no `image_doc` entry).
pub fn reset(app: &mut DesktopStudioApp) {
    app.image_import = Default::default();
    let interactive = &mut app.workspace.interactive;
    interactive.inactive_image_doc = None;
    interactive.image_doc = None;
    interactive.image_active_layer = 0;
    interactive.image_preview_channel = ImagePreviewChannel::default();
    interactive.image_stabilize = false;
    interactive.image_preview_cache.invalidate();
}

fn encode_document(
    doc: &ImageDocument,
    active_layer: usize,
    preview_channel: ImagePreviewChannel,
    stabilize: bool,
) -> Result<String, String> {
    encode_document_within(
        doc,
        active_layer,
        preview_channel,
        stabilize,
        MAX_PAYLOAD_BYTES,
    )
}

fn encode_document_within(
    doc: &ImageDocument,
    active_layer: usize,
    preview_channel: ImagePreviewChannel,
    stabilize: bool,
    max_bytes: usize,
) -> Result<String, String> {
    let width = doc.width();
    let height = doc.height();
    if width == 0 || height == 0 || width > MAX_DIM || height > MAX_DIM {
        return Err(format!(
            "cannot serialize image_doc with dimensions {width}x{height} (max {MAX_DIM}x{MAX_DIM})"
        ));
    }
    let layers = doc.layers();
    if layers.is_empty() || layers.len() > MAX_LAYERS {
        return Err(format!(
            "cannot serialize image_doc with {} layers (must be 1..={MAX_LAYERS})",
            layers.len()
        ));
    }
    let active_layer = active_layer.min(layers.len() - 1);

    let side = TILE_SIZE as u32;
    let tiles_x = width.div_ceil(side) as i32;
    let tiles_y = height.div_ceil(side) as i32;

    let mut out = String::new();
    let _ = writeln!(out, "{FORMAT_HEADER}");
    let _ = writeln!(out, "width={width}");
    let _ = writeln!(out, "height={height}");
    let _ = writeln!(out, "active_layer={active_layer}");
    let _ = writeln!(out, "preview_channel={}", preview_channel.as_key());
    let _ = writeln!(out, "stabilize={}", u8::from(stabilize));
    let _ = writeln!(out, "stroke_count={}", doc.stroke_count());
    let _ = writeln!(out, "layers={}", layers.len());

    let mut total_pixel_tiles = 0usize;
    let mut total_mask_tiles = 0usize;

    for (layer_idx, layer) in layers.iter().enumerate() {
        if layer.name.len() > MAX_LAYER_NAME_BYTES {
            return Err(format!(
                "layer {layer_idx} name exceeds {MAX_LAYER_NAME_BYTES} bytes"
            ));
        }
        if !layer.opacity.is_finite() || !(0.0..=1.0).contains(&layer.opacity) {
            return Err(format!(
                "layer {layer_idx} has invalid opacity {}",
                layer.opacity
            ));
        }
        if !layer.default_roughness.is_finite() || !(0.0..=1.0).contains(&layer.default_roughness) {
            return Err(format!(
                "layer {layer_idx} has invalid roughness {}",
                layer.default_roughness
            ));
        }
        if !layer.default_metallic.is_finite() || !(0.0..=1.0).contains(&layer.default_metallic) {
            return Err(format!(
                "layer {layer_idx} has invalid metallic {}",
                layer.default_metallic
            ));
        }

        out.push_str("layer_start\n");
        out.push_str("name=");
        encode_hex(&mut out, layer.name.as_bytes());
        out.push('\n');
        let _ = writeln!(out, "visible={}", u8::from(layer.visible));
        let _ = writeln!(out, "opacity={:08x}", layer.opacity.to_bits());
        let _ = writeln!(out, "blend={}", blend_mode_key(layer.blend_mode));
        let _ = writeln!(out, "roughness={:08x}", layer.default_roughness.to_bits());
        let _ = writeln!(out, "metallic={:08x}", layer.default_metallic.to_bits());

        let mut pixel_tiles = Vec::new();
        for ty in 0..tiles_y {
            for tx in 0..tiles_x {
                if let Some(tile) = layer.tiles.tile_at(tx, ty)
                    && !tile.is_empty()
                {
                    pixel_tiles.push(((tx, ty), tile));
                }
            }
        }
        total_pixel_tiles = total_pixel_tiles
            .checked_add(pixel_tiles.len())
            .filter(|&n| n <= MAX_TOTAL_PIXEL_TILES)
            .ok_or_else(|| {
                format!("image_doc pixel tile count exceeds limit ({MAX_TOTAL_PIXEL_TILES})")
            })?;

        let _ = writeln!(out, "tiles={}", pixel_tiles.len());
        for ((tx, ty), tile) in pixel_tiles {
            let compressed = encode_rle_rgba_tile(tile.pixels());
            let b64 = encode_base64(&compressed);
            if out.len().saturating_add(b64.len()) > max_bytes {
                return Err(format!(
                    "serialized image_doc exceeds maximum size ({max_bytes} bytes)"
                ));
            }
            let _ = writeln!(out, "tile={tx},{ty} {b64}");
        }

        if let Some(mask) = &layer.mask {
            let mut mask_tiles = Vec::new();
            for ty in 0..tiles_y {
                for tx in 0..tiles_x {
                    if let Some(values) = mask.tile_at(tx, ty)
                        && values.iter().any(|&v| v != 0.0)
                    {
                        mask_tiles.push(((tx, ty), values));
                    }
                }
            }
            total_mask_tiles = total_mask_tiles
                .checked_add(mask_tiles.len())
                .filter(|&n| n <= MAX_TOTAL_MASK_TILES)
                .ok_or_else(|| {
                    format!("image_doc mask tile count exceeds limit ({MAX_TOTAL_MASK_TILES})")
                })?;

            let _ = writeln!(out, "mask=some {}", mask_tiles.len());
            for ((tx, ty), values) in mask_tiles {
                let compressed = encode_rle_mask_tile(values);
                let b64 = encode_base64(&compressed);
                if out.len().saturating_add(b64.len()) > max_bytes {
                    return Err(format!(
                        "serialized image_doc exceeds maximum size ({max_bytes} bytes)"
                    ));
                }
                let _ = writeln!(out, "mtile={tx},{ty} {b64}");
            }
        } else {
            out.push_str("mask=none\n");
        }

        out.push_str("layer_end\n");
        if out.len() > max_bytes {
            return Err(format!(
                "serialized image_doc exceeds maximum size ({max_bytes} bytes)"
            ));
        }
    }

    out.push_str("end");
    if out.len() > max_bytes {
        return Err(format!(
            "serialized image_doc exceeds maximum size ({max_bytes} bytes)"
        ));
    }
    Ok(out)
}

fn expect_field<'a>(
    lines: &mut std::str::Split<'a, char>,
    prefix: &str,
) -> Result<&'a str, String> {
    let line = lines
        .next()
        .ok_or_else(|| format!("truncated image_doc: expected '{prefix}'"))?;
    line.strip_prefix(prefix)
        .ok_or_else(|| format!("expected field '{prefix}', got '{line}'"))
}

fn parse_u32_strict(raw: &str) -> Result<u32, String> {
    if raw.is_empty()
        || !raw.bytes().all(|b| b.is_ascii_digit())
        || (raw.len() > 1 && raw.starts_with('0'))
    {
        return Err(format!("invalid integer '{raw}'"));
    }
    raw.parse::<u32>()
        .map_err(|_| format!("integer out of u32 range '{raw}'"))
}

fn parse_u64_strict(raw: &str) -> Result<u64, String> {
    if raw.is_empty()
        || !raw.bytes().all(|b| b.is_ascii_digit())
        || (raw.len() > 1 && raw.starts_with('0'))
    {
        return Err(format!("invalid integer '{raw}'"));
    }
    raw.parse::<u64>()
        .map_err(|_| format!("integer out of u64 range '{raw}'"))
}

fn parse_usize_strict(raw: &str) -> Result<usize, String> {
    if raw.is_empty()
        || !raw.bytes().all(|b| b.is_ascii_digit())
        || (raw.len() > 1 && raw.starts_with('0'))
    {
        return Err(format!("invalid integer '{raw}'"));
    }
    raw.parse::<usize>()
        .map_err(|_| format!("integer out of usize range '{raw}'"))
}

fn parse_bool_strict(raw: &str) -> Result<bool, String> {
    match raw {
        "0" => Ok(false),
        "1" => Ok(true),
        _ => Err(format!("invalid boolean '{raw}' (expected '0' or '1')")),
    }
}

fn parse_unit_f32_hex(raw: &str, name: &str) -> Result<f32, String> {
    if raw.len() != 8 || !raw.bytes().all(is_lower_hex) {
        return Err(format!("invalid hex f32 for {name}: '{raw}'"));
    }
    let bits =
        u32::from_str_radix(raw, 16).map_err(|_| format!("invalid hex f32 for {name}: '{raw}'"))?;
    let val = f32::from_bits(bits);
    if !val.is_finite() || !(0.0..=1.0).contains(&val) {
        return Err(format!("image_doc {name} out of [0, 1] range: {val}"));
    }
    Ok(val)
}

fn parse_tile_header(
    raw: &str,
    tiles_x: i32,
    tiles_y: i32,
    prev_coord: Option<(i32, i32)>,
) -> Result<((i32, i32), &str), String> {
    let (coords, b64) = raw
        .split_once(' ')
        .ok_or_else(|| format!("malformed tile entry '{raw}'"))?;
    let (tx_str, ty_str) = coords
        .split_once(',')
        .ok_or_else(|| format!("malformed tile coords '{coords}'"))?;
    let tx = i32::try_from(parse_u32_strict(tx_str)?)
        .map_err(|_| format!("tile x out of range '{tx_str}'"))?;
    let ty = i32::try_from(parse_u32_strict(ty_str)?)
        .map_err(|_| format!("tile y out of range '{ty_str}'"))?;
    if tx < 0 || tx >= tiles_x || ty < 0 || ty >= tiles_y {
        return Err(format!(
            "tile coordinate ({tx}, {ty}) out of bounds for grid ({tiles_x}x{tiles_y})"
        ));
    }
    if let Some((px, py)) = prev_coord
        && (ty, tx) <= (py, px)
    {
        return Err(format!(
            "tile coordinate ({tx}, {ty}) is duplicate or out of row-major order after ({px}, {py})"
        ));
    }
    Ok(((tx, ty), b64))
}

const fn blend_mode_key(mode: BlendMode) -> &'static str {
    match mode {
        BlendMode::Normal => "normal",
        BlendMode::Multiply => "multiply",
        BlendMode::Screen => "screen",
        BlendMode::Overlay => "overlay",
        BlendMode::Darken => "darken",
        BlendMode::Lighten => "lighten",
        BlendMode::ColorDodge => "color_dodge",
        BlendMode::ColorBurn => "color_burn",
        BlendMode::HardLight => "hard_light",
        BlendMode::SoftLight => "soft_light",
        BlendMode::Difference => "difference",
        BlendMode::Exclusion => "exclusion",
    }
}

fn blend_mode_from_key(raw: &str) -> Option<BlendMode> {
    match raw {
        "normal" => Some(BlendMode::Normal),
        "multiply" => Some(BlendMode::Multiply),
        "screen" => Some(BlendMode::Screen),
        "overlay" => Some(BlendMode::Overlay),
        "darken" => Some(BlendMode::Darken),
        "lighten" => Some(BlendMode::Lighten),
        "color_dodge" => Some(BlendMode::ColorDodge),
        "color_burn" => Some(BlendMode::ColorBurn),
        "hard_light" => Some(BlendMode::HardLight),
        "soft_light" => Some(BlendMode::SoftLight),
        "difference" => Some(BlendMode::Difference),
        "exclusion" => Some(BlendMode::Exclusion),
        _ => None,
    }
}

#[inline]
const fn is_lower_hex(b: u8) -> bool {
    matches!(b, b'0'..=b'9' | b'a'..=b'f')
}

#[inline]
const fn lower_hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        _ => None,
    }
}

fn encode_hex(out: &mut String, bytes: &[u8]) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    out.reserve(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
}

fn decode_hex_utf8(raw: &str, max_bytes: usize) -> Result<String, String> {
    let bytes = raw.as_bytes();
    if !bytes.len().is_multiple_of(2) {
        return Err("layer name hex has odd length".into());
    }
    let decoded_len = bytes.len() / 2;
    if decoded_len > max_bytes {
        return Err(format!(
            "layer name exceeds limit ({decoded_len} > {max_bytes} bytes)"
        ));
    }
    let mut out = Vec::with_capacity(decoded_len);
    for pair in bytes.as_chunks::<2>().0 {
        let hi = lower_hex_nibble(pair[0]).ok_or("invalid hex character in layer name")?;
        let lo = lower_hex_nibble(pair[1]).ok_or("invalid hex character in layer name")?;
        out.push((hi << 4) | lo);
    }
    String::from_utf8(out).map_err(|_| "layer name is not valid UTF-8".into())
}

fn encode_rle_rgba_tile(pixels: &[[f32; 4]]) -> Vec<u8> {
    let bits: Vec<[u32; 4]> = pixels
        .iter()
        .map(|px| {
            [
                px[0].to_bits(),
                px[1].to_bits(),
                px[2].to_bits(),
                px[3].to_bits(),
            ]
        })
        .collect();
    encode_rle_tile(&bits, [0u32; 4], |out, px| {
        for ch in px {
            out.extend_from_slice(&ch.to_le_bytes());
        }
    })
}

fn decode_rle_rgba_tile(data: &[u8]) -> Result<Vec<[f32; 4]>, String> {
    let bits = decode_rle_tile::<[u32; 4], 16>(data, [0u32; 4], |chunk| {
        [
            u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]),
            u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]),
            u32::from_le_bytes([chunk[8], chunk[9], chunk[10], chunk[11]]),
            u32::from_le_bytes([chunk[12], chunk[13], chunk[14], chunk[15]]),
        ]
    })?;
    Ok(bits
        .into_iter()
        .map(|px| {
            [
                f32::from_bits(px[0]),
                f32::from_bits(px[1]),
                f32::from_bits(px[2]),
                f32::from_bits(px[3]),
            ]
        })
        .collect())
}

fn encode_rle_mask_tile(values: &[f32]) -> Vec<u8> {
    let bits: Vec<u32> = values.iter().map(|v| v.to_bits()).collect();
    encode_rle_tile(&bits, 0u32, |out, v| {
        out.extend_from_slice(&v.to_le_bytes());
    })
}

fn decode_rle_mask_tile(data: &[u8]) -> Result<Vec<f32>, String> {
    let bits = decode_rle_tile::<u32, 4>(data, 0u32, |chunk| {
        u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]])
    })?;
    Ok(bits.into_iter().map(f32::from_bits).collect())
}

fn encode_rle_tile<T>(items: &[T], zero: T, mut write_item: impl FnMut(&mut Vec<u8>, T)) -> Vec<u8>
where
    T: Copy + Eq,
{
    debug_assert_eq!(items.len(), TILE_PIXEL_COUNT);
    let mut out = Vec::new();
    let mut i = 0usize;

    while i < TILE_PIXEL_COUNT {
        // 1. Row-repeat: collapse consecutive full rows matching the immediately preceding row.
        if i >= TILE_SIZE && i.is_multiple_of(TILE_SIZE) {
            let prev_row = &items[i - TILE_SIZE..i];
            let mut rep_rows = 0usize;
            while rep_rows < 256
                && i + (rep_rows + 1) * TILE_SIZE <= TILE_PIXEL_COUNT
                && &items[i + rep_rows * TILE_SIZE..i + (rep_rows + 1) * TILE_SIZE] == prev_row
            {
                rep_rows += 1;
            }
            if rep_rows > 0 {
                out.push(OP_REPEAT_ROW);
                out.push((rep_rows - 1) as u8);
                i += rep_rows * TILE_SIZE;
                continue;
            }
        }

        let row_end = (i / TILE_SIZE + 1) * TILE_SIZE;

        // 2. Zero-run: full blank rows span across rows while keeping row alignment;
        //    in-row zero spans stop at row_end so subsequent matching rows still align.
        if items[i] == zero {
            if i.is_multiple_of(TILE_SIZE) && items[i..row_end].iter().all(|&v| v == zero) {
                let mut end = row_end;
                while end + TILE_SIZE <= TILE_PIXEL_COUNT
                    && items[end..end + TILE_SIZE].iter().all(|&v| v == zero)
                {
                    end += TILE_SIZE;
                }
                let run = end - i;
                out.push(OP_REPEAT_ZERO);
                out.extend_from_slice(&((run - 1) as u16).to_le_bytes());
                i = end;
                continue;
            }
            let mut end = i + 1;
            while end < row_end && items[end] == zero {
                end += 1;
            }
            let run = end - i;
            out.push(OP_REPEAT_ZERO);
            out.extend_from_slice(&((run - 1) as u16).to_le_bytes());
            i = end;
            continue;
        }

        // 3. Non-zero repeat run within the current row.
        let mut rep_end = i + 1;
        while rep_end < row_end && items[rep_end] == items[i] {
            rep_end += 1;
        }
        let rep_run = rep_end - i;
        if rep_run >= 2 {
            if rep_run <= OP_REPEAT_SHORT_MAX {
                out.push(OP_REPEAT_SHORT_BASE + (rep_run - 2) as u8);
            } else {
                out.push(OP_REPEAT_LONG);
                out.extend_from_slice(&((rep_run - 1) as u16).to_le_bytes());
            }
            write_item(&mut out, items[i]);
            i = rep_end;
            continue;
        }

        // 4. Literal run within the current row (up to 128 items).
        let lit_limit = row_end.min(i + 128);
        let mut lit_end = i + 1;
        while lit_end < lit_limit {
            if items[lit_end] == zero {
                break;
            }
            if lit_end + 1 < row_end && items[lit_end] == items[lit_end + 1] {
                break;
            }
            lit_end += 1;
        }
        let lit_len = lit_end - i;
        out.push((lit_len - 1) as u8);
        for &item in &items[i..lit_end] {
            write_item(&mut out, item);
        }
        i = lit_end;
    }

    out
}

fn decode_rle_tile<T, const ITEM_BYTES: usize>(
    data: &[u8],
    zero: T,
    mut read_item: impl FnMut(&[u8]) -> T,
) -> Result<Vec<T>, String>
where
    T: Copy,
{
    let mut out = Vec::with_capacity(TILE_PIXEL_COUNT);
    let mut pos = 0usize;

    while pos < data.len() {
        let op = data[pos];
        pos += 1;

        match op {
            0x00..=0x7F => {
                let count = usize::from(op) + 1;
                if out.len().saturating_add(count) > TILE_PIXEL_COUNT {
                    return Err("RLE literal run overflows tile".into());
                }
                let byte_len = count
                    .checked_mul(ITEM_BYTES)
                    .ok_or("RLE literal byte length overflow")?;
                let end = pos
                    .checked_add(byte_len)
                    .ok_or("RLE literal offset overflow")?;
                let slice = data.get(pos..end).ok_or("truncated RLE literal run")?;
                pos = end;
                for chunk in slice.as_chunks::<ITEM_BYTES>().0 {
                    out.push(read_item(chunk));
                }
            }
            0x80..=0xBF => {
                let count = usize::from(op - OP_REPEAT_SHORT_BASE) + 2;
                if out.len().saturating_add(count) > TILE_PIXEL_COUNT {
                    return Err("RLE short repeat overflows tile".into());
                }
                let end = pos
                    .checked_add(ITEM_BYTES)
                    .ok_or("RLE short repeat offset overflow")?;
                let chunk = data.get(pos..end).ok_or("truncated RLE short repeat")?;
                pos = end;
                let item = read_item(chunk);
                out.resize(out.len() + count, item);
            }
            OP_REPEAT_LONG => {
                let cnt_end = pos
                    .checked_add(2)
                    .ok_or("RLE long repeat offset overflow")?;
                let cnt_bytes = data
                    .get(pos..cnt_end)
                    .ok_or("truncated RLE long repeat count")?;
                pos = cnt_end;
                let count = usize::from(u16::from_le_bytes([cnt_bytes[0], cnt_bytes[1]])) + 1;
                if out.len().saturating_add(count) > TILE_PIXEL_COUNT {
                    return Err("RLE long repeat overflows tile".into());
                }
                let item_end = pos
                    .checked_add(ITEM_BYTES)
                    .ok_or("RLE long repeat item offset overflow")?;
                let chunk = data
                    .get(pos..item_end)
                    .ok_or("truncated RLE long repeat item")?;
                pos = item_end;
                let item = read_item(chunk);
                out.resize(out.len() + count, item);
            }
            OP_REPEAT_ZERO => {
                let cnt_end = pos
                    .checked_add(2)
                    .ok_or("RLE zero repeat offset overflow")?;
                let cnt_bytes = data
                    .get(pos..cnt_end)
                    .ok_or("truncated RLE zero repeat count")?;
                pos = cnt_end;
                let count = usize::from(u16::from_le_bytes([cnt_bytes[0], cnt_bytes[1]])) + 1;
                if out.len().saturating_add(count) > TILE_PIXEL_COUNT {
                    return Err("RLE zero repeat overflows tile".into());
                }
                out.resize(out.len() + count, zero);
            }
            OP_REPEAT_ROW => {
                let rows_byte = *data.get(pos).ok_or("truncated RLE row repeat count")?;
                pos += 1;
                let rows = usize::from(rows_byte) + 1;
                if out.len() < TILE_SIZE || !out.len().is_multiple_of(TILE_SIZE) {
                    return Err("misaligned RLE row repeat".into());
                }
                let add = rows
                    .checked_mul(TILE_SIZE)
                    .ok_or("RLE row repeat size overflow")?;
                if out.len().saturating_add(add) > TILE_PIXEL_COUNT {
                    return Err("RLE row repeat overflows tile".into());
                }
                let row_start = out.len() - TILE_SIZE;
                for _ in 0..rows {
                    out.extend_from_within(row_start..row_start + TILE_SIZE);
                }
            }
            _ => return Err(format!("unknown RLE opcode 0x{op:02x}")),
        }
    }

    if out.len() != TILE_PIXEL_COUNT {
        return Err(format!(
            "decoded RLE tile has {} items (expected {TILE_PIXEL_COUNT})",
            out.len()
        ));
    }
    Ok(out)
}

pub(crate) fn encode_base64(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = if chunk.len() > 1 {
            u32::from(chunk[1])
        } else {
            0
        };
        let b2 = if chunk.len() > 2 {
            u32::from(chunk[2])
        } else {
            0
        };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(BASE64_TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(BASE64_TABLE[((triple >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(BASE64_TABLE[((triple >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(BASE64_TABLE[(triple & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

#[inline]
const fn decode_base64_char(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

pub(crate) fn decode_base64_strict(
    input: &str,
    max_decoded_bytes: usize,
) -> Result<Vec<u8>, String> {
    let bytes = input.as_bytes();
    if bytes.is_empty() {
        return Ok(Vec::new());
    }
    if !bytes.len().is_multiple_of(4) {
        return Err("invalid base64 length".into());
    }
    let pad = if bytes.ends_with(b"==") {
        2
    } else if bytes.ends_with(b"=") {
        1
    } else {
        0
    };
    let decoded_len = (bytes.len() / 4)
        .checked_mul(3)
        .and_then(|n| n.checked_sub(pad))
        .ok_or("base64 length overflow")?;
    if decoded_len > max_decoded_bytes {
        return Err(format!(
            "base64 tile exceeds size limit ({decoded_len} > {max_decoded_bytes} bytes)"
        ));
    }
    let mut out = Vec::with_capacity(decoded_len);
    let num_chunks = bytes.len() / 4;
    for (idx, chunk) in bytes.as_chunks::<4>().0.iter().enumerate() {
        let is_last = idx + 1 == num_chunks;
        let c0 = decode_base64_char(chunk[0]).ok_or("invalid base64 character")?;
        let c1 = decode_base64_char(chunk[1]).ok_or("invalid base64 character")?;
        if is_last && chunk[2] == b'=' {
            if chunk[3] != b'=' {
                return Err("invalid base64 padding".into());
            }
            if (c1 & 0x0F) != 0 {
                return Err("non-canonical base64 padding bits".into());
            }
            out.push((c0 << 2) | (c1 >> 4));
        } else if is_last && chunk[3] == b'=' {
            let c2 = decode_base64_char(chunk[2]).ok_or("invalid base64 character")?;
            if (c2 & 0x03) != 0 {
                return Err("non-canonical base64 padding bits".into());
            }
            out.push((c0 << 2) | (c1 >> 4));
            out.push((c1 << 4) | (c2 >> 2));
        } else {
            let c2 = decode_base64_char(chunk[2]).ok_or("invalid base64 character")?;
            let c3 = decode_base64_char(chunk[3]).ok_or("invalid base64 character")?;
            out.push((c0 << 2) | (c1 >> 4));
            out.push((c1 << 4) | (c2 >> 2));
            out.push((c2 << 6) | c3);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod archive_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use raster::paint::{BrushOptions, StylusDab};

    pub(super) fn assert_layers_bit_exact(a: &ImageDocument, b: &ImageDocument) {
        assert_eq!(a.width(), b.width());
        assert_eq!(a.height(), b.height());
        assert_eq!(a.stroke_count(), b.stroke_count());
        assert_eq!(a.layer_count(), b.layer_count());

        let side = TILE_SIZE as u32;
        let tiles_x = a.width().div_ceil(side) as i32;
        let tiles_y = a.height().div_ceil(side) as i32;

        for (la, lb) in a.layers().iter().zip(b.layers().iter()) {
            assert_eq!(la.name, lb.name);
            assert_eq!(la.visible, lb.visible);
            assert_eq!(la.opacity.to_bits(), lb.opacity.to_bits());
            assert_eq!(la.blend_mode, lb.blend_mode);
            assert_eq!(
                la.default_roughness.to_bits(),
                lb.default_roughness.to_bits()
            );
            assert_eq!(la.default_metallic.to_bits(), lb.default_metallic.to_bits());

            for ty in 0..tiles_y {
                for tx in 0..tiles_x {
                    match (la.tiles.tile_at(tx, ty), lb.tiles.tile_at(tx, ty)) {
                        (Some(ta), Some(tb)) => {
                            let pa = ta.pixels();
                            let pb = tb.pixels();
                            assert_eq!(pa.len(), pb.len());
                            for (i, (va, vb)) in pa.iter().zip(pb.iter()).enumerate() {
                                assert_eq!(
                                    [
                                        va[0].to_bits(),
                                        va[1].to_bits(),
                                        va[2].to_bits(),
                                        va[3].to_bits()
                                    ],
                                    [
                                        vb[0].to_bits(),
                                        vb[1].to_bits(),
                                        vb[2].to_bits(),
                                        vb[3].to_bits()
                                    ],
                                    "pixel mismatch at tile ({tx},{ty}) index {i}"
                                );
                            }
                        }
                        (None, None) => {}
                        _ => panic!("tile presence mismatch at ({tx},{ty}) on layer {}", la.name),
                    }
                }
            }

            match (&la.mask, &lb.mask) {
                (None, None) => {}
                (Some(ma), Some(mb)) => {
                    for ty in 0..tiles_y {
                        for tx in 0..tiles_x {
                            match (ma.tile_at(tx, ty), mb.tile_at(tx, ty)) {
                                (Some(va), Some(vb)) => {
                                    assert_eq!(va.len(), vb.len());
                                    for (i, (fa, fb)) in va.iter().zip(vb.iter()).enumerate() {
                                        assert_eq!(
                                            fa.to_bits(),
                                            fb.to_bits(),
                                            "mask mismatch at tile ({tx},{ty}) index {i}"
                                        );
                                    }
                                }
                                (None, None) => {}
                                _ => panic!(
                                    "mask tile presence mismatch at ({tx},{ty}) on layer {}",
                                    la.name
                                ),
                            }
                        }
                    }
                }
                _ => panic!("mask Some/None mismatch on layer {}", la.name),
            }
        }
    }

    #[test]
    fn capture_returns_none_when_image_doc_is_inactive() {
        let app = DesktopStudioApp::new_cpu_preview();
        assert!(!app.workspace.interactive.image_doc_active());
        assert_eq!(capture(&app).expect("capture inactive"), None);
    }

    #[test]
    fn roundtrip_preserves_all_layers_pixels_masks_pbr_and_ui_state() {
        let mut src = DesktopStudioApp::new_cpu_preview();
        src.workspace
            .interactive
            .ensure_image_doc(300, 270)
            .unwrap();
        {
            let doc = src.workspace.interactive.image_doc.as_mut().unwrap();
            doc.fill_layer_srgb(0, [212, 188, 160, 255]).unwrap();
            doc.set_layer_pbr_params(0, 0.72, 0.08).unwrap();

            // Layer 1: painted strokes + smudge + rectangular mask + special UTF-8 name.
            let l1 = doc
                .add_layer("Ink / 墨水\n|\"quotes\"", BlendMode::Multiply, 0.73)
                .unwrap();
            doc.set_layer_pbr_params(l1, 0.31, 0.64).unwrap();
            let dabs = [
                StylusDab::new([42.5, 50.0], 0.85, 15.0, -10.0, 24.0),
                StylusDab::new([260.0, 255.0], 0.95, 25.0, 12.0, 32.0),
            ];
            doc.paint_stylus_stroke(l1, &dabs, [220, 48, 32, 240], BrushOptions::new(0.75))
                .unwrap();
            doc.smudge_stroke(l1, &[[40.0, 50.0], [58.0, 56.0]], 14.0, 0.5, 0.6, false)
                .unwrap();
            doc.set_layer_mask_rect(l1, 16, 16, 260, 240, 0.85, 0.15)
                .unwrap();

            // Layer 2: hidden layer with fractional gradient mask + Overlay blend.
            let l2 = doc
                .add_solid_layer_srgb(
                    "Hidden Rim",
                    BlendMode::Overlay,
                    0.42,
                    [40, 140, 255, 190],
                    0.18,
                    0.92,
                )
                .unwrap();
            doc.set_layer_visible(l2, false).unwrap();
            let mut grad_mask = Vec::with_capacity(300 * 270);
            for y in 0..270 {
                for x in 0..300 {
                    grad_mask.push(((x + y) as f32 / (300.0 + 270.0)).clamp(0.0, 1.0));
                }
            }
            doc.set_layer_mask_from_slice(l2, &grad_mask).unwrap();

            // Layer 3: empty transparent layer with empty Some(Mask::new()) and empty name.
            let l3 = doc.add_layer("", BlendMode::Exclusion, 0.0).unwrap();
            doc.set_layer_mask(l3, Some(Mask::new())).unwrap();
            doc.set_layer_pbr_params(l3, 0.0, 1.0).unwrap();
        }
        src.workspace.interactive.select_image_layer(2).unwrap();
        src.workspace
            .interactive
            .set_image_preview_channel(ImagePreviewChannel::Orm);
        src.workspace.interactive.image_stabilize = true;

        let payload_1 = capture(&src)
            .expect("capture")
            .expect("active image_doc must serialize");
        let payload_2 = capture(&src)
            .expect("second capture")
            .expect("active image_doc must serialize");
        assert_eq!(payload_1, payload_2, "encoding must be deterministic");
        assert!(
            payload_1.len() < 1 << 20,
            "300x270 4-layer doc should stay well under 1 MiB, got {} bytes",
            payload_1.len()
        );

        let prepared = prepare(&payload_1).expect("prepare valid payload");
        let mut dst = DesktopStudioApp::new_cpu_preview();
        install(&mut dst, prepared);

        let src_doc = src.workspace.interactive.image_doc.as_ref().unwrap();
        let dst_doc = dst.workspace.interactive.image_doc.as_ref().unwrap();
        assert_layers_bit_exact(src_doc, dst_doc);
        assert_eq!(
            src_doc.composite_checksum().unwrap(),
            dst_doc.composite_checksum().unwrap()
        );
        assert_eq!(dst.workspace.interactive.image_active_layer, 2);
        assert_eq!(
            dst.workspace.interactive.image_preview_channel,
            ImagePreviewChannel::Orm
        );
        assert!(dst.workspace.interactive.image_stabilize);

        // Preview cache must rebuild cleanly from restored dirty tiles.
        assert!(dst.workspace.interactive.sync_image_doc_preview().unwrap());
        assert!(!dst.workspace.interactive.sync_image_doc_preview().unwrap());

        // Re-capturing from restored app must be byte-for-byte identical.
        let payload_3 = capture(&dst)
            .expect("re-capture")
            .expect("restored image_doc must serialize");
        assert_eq!(payload_1, payload_3);

        // Reset clears active state cleanly.
        reset(&mut dst);
        assert!(!dst.workspace.interactive.image_doc_active());
        assert_eq!(dst.workspace.interactive.image_active_layer, 0);
        assert_eq!(
            dst.workspace.interactive.image_preview_channel,
            ImagePreviewChannel::Composite
        );
        assert!(!dst.workspace.interactive.image_stabilize);
        assert_eq!(capture(&dst).unwrap(), None);
    }

    #[test]
    fn all_blend_modes_and_preview_channels_roundtrip() {
        let mut doc = ImageDocument::new(64, 64).unwrap();
        for (i, &mode) in BlendMode::ALL.iter().enumerate() {
            if i == 0 {
                doc.set_layer_blend_mode(0, mode).unwrap();
            } else {
                doc.add_layer(format!("mode-{i}"), mode, (i as f32) / 12.0)
                    .unwrap();
            }
        }
        for channel in [
            ImagePreviewChannel::Composite,
            ImagePreviewChannel::ActiveLayer,
            ImagePreviewChannel::Orm,
            ImagePreviewChannel::Normal,
        ] {
            let encoded = encode_document(&doc, BlendMode::ALL.len() - 1, channel, true).unwrap();
            let prepared = prepare(&encoded).unwrap();
            assert_eq!(prepared.preview_channel(), channel);
            assert_eq!(prepared.active_layer(), BlendMode::ALL.len() - 1);
            assert!(prepared.stabilize());
            for (i, &mode) in BlendMode::ALL.iter().enumerate() {
                assert_eq!(prepared.document().layer(i).unwrap().blend_mode, mode);
            }
        }
    }

    #[test]
    fn habit_seeded_512_multilayer_doc_is_compact_under_max_docs_bytes() {
        let mut app = DesktopStudioApp::new_cpu_preview();
        app.workspace
            .interactive
            .ensure_image_doc(512, 512)
            .unwrap();
        {
            let doc = app.workspace.interactive.image_doc.as_mut().unwrap();
            let l1 = doc.add_layer("Paint", BlendMode::Normal, 0.9).unwrap();
            let dabs = [
                StylusDab::new([128.0, 128.0], 0.8, 12.0, 5.0, 28.0),
                StylusDab::new([384.0, 384.0], 0.9, -15.0, 8.0, 36.0),
            ];
            doc.paint_stylus_stroke(l1, &dabs, [240, 80, 50, 255], BrushOptions::new(0.8))
                .unwrap();
            doc.set_layer_mask_rect(l1, 64, 64, 384, 384, 1.0, 0.0)
                .unwrap();
        }
        let payload = capture(&app).unwrap().unwrap();
        // Habit-seeded 512x512 (4 tiles) + painted stroke layer + mask should be a small fraction of 8 MiB.
        assert!(
            payload.len() < 1 << 20,
            "512x512 multilayer payload was {} bytes (expected < 1 MiB)",
            payload.len()
        );
        let prepared = prepare(&payload).unwrap();
        assert_layers_bit_exact(
            app.workspace.interactive.image_doc.as_ref().unwrap(),
            prepared.document(),
        );
    }

    fn replace_once(src: &str, from: &str, to: &str) -> String {
        assert!(
            src.contains(from),
            "test bug: pattern '{from}' not found in payload"
        );
        let out = src.replacen(from, to, 1);
        assert_ne!(out, src, "test bug: replacement produced identical payload");
        out
    }

    #[test]
    fn rejects_corrupt_truncated_malformed_and_oversized_payloads() {
        let mut doc = ImageDocument::with_background_srgb(64, 64, [120, 180, 240, 255]).unwrap();
        doc.set_layer_mask_rect(0, 8, 8, 32, 32, 0.75, 0.0).unwrap();
        let valid = encode_document(&doc, 0, ImagePreviewChannel::Composite, false).unwrap();

        // 1. Empty & unknown version.
        assert!(prepare("").is_err());
        assert!(prepare(&replace_once(&valid, "BSIMG 1", "BSIMG 2")).is_err());
        assert!(prepare("garbage").is_err());

        // 2. CRLF and trailing data.
        assert!(prepare(&valid.replace('\n', "\r\n")).is_err());
        assert!(prepare(&format!("{valid}\n")).is_err());
        assert!(prepare(&format!("{valid}\nextra")).is_err());

        // 3. Truncation at every line boundary.
        let lines: Vec<&str> = valid.split('\n').collect();
        for keep in 1..lines.len() {
            let truncated = lines[..keep].join("\n");
            assert!(
                prepare(&truncated).is_err(),
                "truncated payload keeping {keep}/{} lines must fail",
                lines.len()
            );
        }

        // 4. Bad dimensions & counts & indices.
        assert!(prepare(&replace_once(&valid, "width=64", "width=0")).is_err());
        assert!(prepare(&replace_once(&valid, "height=64", "height=0")).is_err());
        assert!(prepare(&replace_once(&valid, "width=64", "width=4097")).is_err());
        assert!(prepare(&replace_once(&valid, "layers=1", "layers=0")).is_err());
        assert!(prepare(&replace_once(&valid, "layers=1", "layers=65")).is_err());
        assert!(prepare(&replace_once(&valid, "active_layer=0", "active_layer=1")).is_err());
        assert!(prepare(&replace_once(&valid, "width=64", "width=064")).is_err());
        assert!(prepare(&replace_once(&valid, "width=64", "width=+64")).is_err());

        // 5. Invalid enum/bool/float fields (NaN, +Inf, -Inf, <0, >1, uppercase hex, short hex).
        assert!(
            prepare(&replace_once(
                &valid,
                "preview_channel=composite",
                "preview_channel=bogus"
            ))
            .is_err()
        );
        assert!(prepare(&replace_once(&valid, "stabilize=0", "stabilize=2")).is_err());
        assert!(prepare(&replace_once(&valid, "visible=1", "visible=true")).is_err());
        assert!(prepare(&replace_once(&valid, "blend=normal", "blend=magic")).is_err());
        let orig_opacity = format!("opacity={:08x}", 1.0_f32.to_bits());
        let orig_roughness = format!("roughness={:08x}", 0.55_f32.to_bits());
        let orig_metallic = format!("metallic={:08x}", 0.05_f32.to_bits());
        for bad_hex in [
            "7fc00000", // NaN
            "7f800000", // +Inf
            "ff800000", // -Inf
            "bf800000", // -1.0
            "3f800001", // > 1.0
            "3F800000", // uppercase hex
            "3f8000",   // short hex
        ] {
            assert!(
                prepare(&replace_once(
                    &valid,
                    &orig_opacity,
                    &format!("opacity={bad_hex}")
                ))
                .is_err(),
                "opacity={bad_hex} must be rejected"
            );
            assert!(
                prepare(&replace_once(
                    &valid,
                    &orig_roughness,
                    &format!("roughness={bad_hex}")
                ))
                .is_err(),
                "roughness={bad_hex} must be rejected"
            );
            assert!(
                prepare(&replace_once(
                    &valid,
                    &orig_metallic,
                    &format!("metallic={bad_hex}")
                ))
                .is_err(),
                "metallic={bad_hex} must be rejected"
            );
        }

        // 6. Invalid hex/UTF-8 layer name (odd length, invalid UTF-8, uppercase hex, oversized).
        assert!(prepare(&replace_once(&valid, "name=42617365", "name=426")).is_err());
        assert!(prepare(&replace_once(&valid, "name=42617365", "name=ffff")).is_err());
        assert!(prepare(&replace_once(&valid, "name=42617365", "name=4261736F")).is_err());
        let oversized_name = "61".repeat(MAX_LAYER_NAME_BYTES + 1);
        assert!(
            prepare(&replace_once(
                &valid,
                "name=42617365",
                &format!("name={oversized_name}")
            ))
            .is_err()
        );

        // 7. Out-of-bounds / mismatched tile counts / zip-bomb cap.
        assert!(prepare(&replace_once(&valid, "tile=0,0 ", "tile=1,0 ")).is_err());
        assert!(prepare(&replace_once(&valid, "tile=0,0 ", "tile=0,1 ")).is_err());
        assert!(prepare(&replace_once(&valid, "mtile=0,0 ", "mtile=1,0 ")).is_err());
        assert!(prepare(&replace_once(&valid, "tiles=1", "tiles=2")).is_err());
        assert!(prepare(&replace_once(&valid, "mask=some 1", "mask=some 2")).is_err());
        assert!(prepare(&replace_once(&valid, "mask=some 1", "mask=weird")).is_err());

        // Zip-bomb: 4096x4096 grid allows 256 tiles, requesting 257 must fail immediately.
        let bomb_w = replace_once(&valid, "width=64", "width=4096");
        let bomb_wh = replace_once(&bomb_w, "height=64", "height=4096");
        assert!(prepare(&replace_once(&bomb_wh, "tiles=1", "tiles=257")).is_err());

        // Duplicate & out-of-order tile coordinates on a 2x2 tile (512x512) document.
        let doc512 = ImageDocument::with_background_srgb(512, 512, [80, 90, 100, 255]).unwrap();
        let valid512 = encode_document(&doc512, 0, ImagePreviewChannel::Composite, false).unwrap();
        assert!(prepare(&replace_once(&valid512, "tile=1,0 ", "tile=0,0 ")).is_err());
        let swapped = valid512
            .replacen("tile=0,0 ", "tile=TEMP ", 1)
            .replacen("tile=1,0 ", "tile=0,0 ", 1)
            .replacen("tile=TEMP ", "tile=1,0 ", 1);
        assert!(prepare(&swapped).is_err());

        // 8. Invalid base64 & non-canonical padding bits.
        let tile_line = lines.iter().find(|l| l.starts_with("tile=")).unwrap();
        assert!(prepare(&replace_once(&valid, tile_line, "tile=0,0 !!!")).is_err());
        assert!(prepare(&replace_once(&valid, tile_line, "tile=0,0 AB==")).is_err());
        assert!(prepare(&replace_once(&valid, tile_line, "tile=0,0 ")).is_err());

        // 9. Corrupt RLE streams (unknown opcode, row repeat at 0, misaligned row repeat, overflow/trailing, underflow, truncated).
        let bad_rle_cases: [&[u8]; 6] = [
            &[0xC3],                                             // unknown opcode
            &[OP_REPEAT_ROW, 0],                                 // row repeat at row 0
            &[OP_REPEAT_ZERO, 0, 0, OP_REPEAT_ROW, 0], // misaligned row repeat after 1 pixel
            &[OP_REPEAT_ZERO, 0xFF, 0xFF, OP_REPEAT_ZERO, 0, 0], // overflow / trailing packet
            &[OP_REPEAT_ZERO, 0x05, 0x00],             // underflow (only 6 pixels)
            &[OP_REPEAT_LONG, 0x01],                   // truncated operand
        ];
        for case in bad_rle_cases {
            let b64 = encode_base64(case);
            assert!(
                prepare(&replace_once(&valid, tile_line, &format!("tile=0,0 {b64}"))).is_err(),
                "corrupt RLE {case:?} must be rejected"
            );
        }

        // 10. Invalid premultiplied pixel (R > A) & all-zero canonicality rejection.
        let mut bad_tile_pixels = vec![[0.0_f32; 4]; TILE_PIXEL_COUNT];
        bad_tile_pixels[0] = [0.9, 0.0, 0.0, 0.5]; // R > A violates Tile invariant
        let bad_px_b64 = encode_base64(&encode_rle_rgba_tile(&bad_tile_pixels));
        assert!(
            prepare(&replace_once(
                &valid,
                tile_line,
                &format!("tile=0,0 {bad_px_b64}")
            ))
            .is_err()
        );

        let zero_tile_b64 = encode_base64(&encode_rle_rgba_tile(&vec![[0.0; 4]; TILE_PIXEL_COUNT]));
        assert!(
            prepare(&replace_once(
                &valid,
                tile_line,
                &format!("tile=0,0 {zero_tile_b64}")
            ))
            .is_err(),
            "all-zero pixel tile must be rejected as non-canonical"
        );

        let mtile_line = lines.iter().find(|l| l.starts_with("mtile=")).unwrap();
        let mut bad_mask_vals = vec![0.0_f32; TILE_PIXEL_COUNT];
        bad_mask_vals[0] = 1.5; // > 1.0
        let bad_mask_b64 = encode_base64(&encode_rle_mask_tile(&bad_mask_vals));
        assert!(
            prepare(&replace_once(
                &valid,
                mtile_line,
                &format!("mtile=0,0 {bad_mask_b64}")
            ))
            .is_err()
        );
        let zero_mask_b64 = encode_base64(&encode_rle_mask_tile(&vec![0.0; TILE_PIXEL_COUNT]));
        assert!(
            prepare(&replace_once(
                &valid,
                mtile_line,
                &format!("mtile=0,0 {zero_mask_b64}")
            ))
            .is_err(),
            "all-zero mask tile must be rejected as non-canonical"
        );

        // 11. Oversized payload rejected immediately.
        let huge = "a".repeat(MAX_PAYLOAD_BYTES + 1);
        assert!(prepare(&huge).is_err());
    }
}
