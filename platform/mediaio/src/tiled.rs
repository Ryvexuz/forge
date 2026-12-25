//! Out-of-core tiled streaming engine with overlapping feather-blended halos,
//! adaptive RAM-budgeted tiling, binary raw slab I/O, streaming PNG I/O, and
//! crash-recovery checkpoint resume (Section 15).

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use crate::limits::DecodeLimits;
use crate::upscale::{UpscaleAlgorithm, source_row_range_for_region, upscale_region_rgba32f};

const SLAB_MAGIC: &[u8; 8] = b"BSLAB001";
const SLAB_HEADER_BYTES: u64 = 24;
const CHECKPOINT_MAGIC: &[u8; 8] = b"BSCHK001";

/// Errors returned by the out-of-core tiled streaming engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TiledError {
    InvalidParameter(String),
    Io(String),
    Png(String),
    Upscale(String),
    CheckpointMismatch(String),
}

impl fmt::Display for TiledError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidParameter(msg) => write!(f, "tiled engine invalid parameter: {msg}"),
            Self::Io(msg) => write!(f, "tiled engine I/O error: {msg}"),
            Self::Png(msg) => write!(f, "tiled engine PNG error: {msg}"),
            Self::Upscale(msg) => write!(f, "tiled engine upscale error: {msg}"),
            Self::CheckpointMismatch(msg) => write!(f, "tiled checkpoint mismatch: {msg}"),
        }
    }
}

impl std::error::Error for TiledError {}

impl From<std::io::Error> for TiledError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err.to_string())
    }
}

/// Output pixel format for out-of-core streaming destinations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamPixelFormat {
    Rgb8,
    Rgba8,
    Rgba32f,
}

impl StreamPixelFormat {
    #[must_use]
    pub const fn bytes_per_pixel(self) -> usize {
        match self {
            Self::Rgb8 => 3,
            Self::Rgba8 => 4,
            Self::Rgba32f => 16,
        }
    }

    const fn tag(self) -> u32 {
        match self {
            Self::Rgb8 => 1,
            Self::Rgba8 => 2,
            Self::Rgba32f => 3,
        }
    }

    fn from_tag(tag: u32) -> Result<Self, TiledError> {
        match tag {
            1 => Ok(Self::Rgb8),
            2 => Ok(Self::Rgba8),
            3 => Ok(Self::Rgba32f),
            other => Err(TiledError::InvalidParameter(format!(
                "unknown slab format tag {other}"
            ))),
        }
    }
}

/// Adaptive tile layout derived from a RAM budget and halo overlap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AdaptiveTilePlan {
    pub tile_w: u32,
    pub tile_h: u32,
    pub halo: u32,
    pub tiles_x: u32,
    pub tiles_y: u32,
    pub estimated_peak_ram_bytes: usize,
}

/// Computes an adaptive tile grid keeping working-set buffers within `max_ram_bytes`.
#[must_use]
pub fn compute_adaptive_tile_plan(
    dst_w: u32,
    dst_h: u32,
    max_ram_bytes: usize,
    halo: u32,
) -> AdaptiveTilePlan {
    let budget = max_ram_bytes.max(64 * 1024);
    let halo = halo.min(dst_w / 4).min(dst_h / 4);
    // Band accumulator uses `dst_w * (tile_h + 2*halo) * 20` bytes + overlap strip `dst_w * 2*halo * 20`.
    let bytes_per_band_row = (dst_w as usize).saturating_mul(20).max(1);
    let overlap_bytes = bytes_per_band_row.saturating_mul((halo as usize) * 2);
    let target_band_mem = (budget / 2).saturating_sub(overlap_bytes).max(bytes_per_band_row * 16);
    let max_rows = (target_band_mem / bytes_per_band_row)
        .saturating_sub((halo as usize) * 2)
        .clamp(16, 512);
    // Snap down to multiple of 16 for cache-friendly execution.
    let tile_h = (((max_rows / 16).max(1) * 16) as u32).min(dst_h.max(1));
    let tile_w = 512_u32.min(dst_w.max(1)).min((dst_w / 2).max(16).min(dst_w.max(1)));
    let halo = halo.min(tile_w / 2).min(tile_h / 2);

    let tiles_x = dst_w.div_ceil(tile_w);
    let tiles_y = dst_h.div_ceil(tile_h);

    let band_mem = (dst_w as usize) * ((tile_h as usize) + 2 * (halo as usize)) * 20;
    let prev_strip_mem = (dst_w as usize) * (2 * (halo as usize)) * 20;
    let tile_scratch = ((tile_w + 2 * halo) as usize) * ((tile_h + 2 * halo) as usize) * 16;
    let estimated_peak_ram_bytes = band_mem + prev_strip_mem + tile_scratch;

    AdaptiveTilePlan {
        tile_w,
        tile_h,
        halo,
        tiles_x,
        tiles_y,
        estimated_peak_ram_bytes,
    }
}

/// Abstracts an out-of-core source image that yields contiguous `RGBA32F` scanline windows.
pub trait TiledSource {
    fn width(&self) -> u32;
    fn height(&self) -> u32;
    /// Reads rows `[start_row .. start_row + row_count)` into `dst_rgba32f` (`row_count * width * 4` floats).
    fn read_rows_rgba32f(
        &mut self,
        start_row: u32,
        row_count: u32,
        dst_rgba32f: &mut [f32],
    ) -> Result<(), TiledError>;
}

/// In-memory `RGBA32F` [`TiledSource`] for small/medium images or tests.
pub struct MemoryRgba32fSource<'a> {
    pub width: u32,
    pub height: u32,
    pub rgba32f: &'a [f32],
}

impl TiledSource for MemoryRgba32fSource<'_> {
    fn width(&self) -> u32 {
        self.width
    }

    fn height(&self) -> u32 {
        self.height
    }

    fn read_rows_rgba32f(
        &mut self,
        start_row: u32,
        row_count: u32,
        dst_rgba32f: &mut [f32],
    ) -> Result<(), TiledError> {
        let end_row = start_row
            .checked_add(row_count)
            .ok_or_else(|| TiledError::InvalidParameter("row range overflow".into()))?;
        if end_row > self.height {
            return Err(TiledError::InvalidParameter("source row out of bounds".into()));
        }
        let row_floats = (self.width as usize) * 4;
        let src_start = (start_row as usize) * row_floats;
        let len = (row_count as usize) * row_floats;
        if dst_rgba32f.len() != len {
            return Err(TiledError::InvalidParameter("dst_rgba32f length mismatch".into()));
        }
        dst_rgba32f.copy_from_slice(&self.rgba32f[src_start..src_start + len]);
        Ok(())
    }
}

/// Out-of-core [`TiledSource`] backed by a [`BinaryRawSlab`] on disk (`Rgba32f` or `Rgb8` / `Rgba8`).
pub struct BinaryRawSlabSource {
    slab: BinaryRawSlab,
    scratch: Vec<u8>,
}

impl BinaryRawSlabSource {
    /// Opens an existing [`BinaryRawSlab`] as a streaming [`TiledSource`].
    pub fn open(path: &Path) -> Result<Self, TiledError> {
        let slab = BinaryRawSlab::open(path)?;
        Ok(Self {
            slab,
            scratch: Vec::new(),
        })
    }
}

impl TiledSource for BinaryRawSlabSource {
    fn width(&self) -> u32 {
        self.slab.width
    }

    fn height(&self) -> u32 {
        self.slab.height
    }

    fn read_rows_rgba32f(
        &mut self,
        start_row: u32,
        row_count: u32,
        dst_rgba32f: &mut [f32],
    ) -> Result<(), TiledError> {
        let px_count = (row_count as usize) * (self.slab.width as usize);
        if dst_rgba32f.len() != px_count * 4 {
            return Err(TiledError::InvalidParameter("dst_rgba32f length mismatch".into()));
        }
        let raw_len = px_count * self.slab.format.bytes_per_pixel();
        self.scratch.resize(raw_len, 0);
        self.slab.read_rows(start_row, row_count, &mut self.scratch)?;

        match self.slab.format {
            StreamPixelFormat::Rgba32f => {
                for (i, ch) in self.scratch.as_chunks::<4>().0.iter().enumerate() {
                    dst_rgba32f[i] = f32::from_le_bytes(*ch);
                }
            }
            StreamPixelFormat::Rgb8 => {
                for (i, px) in self.scratch.as_chunks::<3>().0.iter().enumerate() {
                    dst_rgba32f[i * 4] = f32::from(px[0]) / 255.0;
                    dst_rgba32f[i * 4 + 1] = f32::from(px[1]) / 255.0;
                    dst_rgba32f[i * 4 + 2] = f32::from(px[2]) / 255.0;
                    dst_rgba32f[i * 4 + 3] = 1.0;
                }
            }
            StreamPixelFormat::Rgba8 => {
                for (i, px) in self.scratch.as_chunks::<4>().0.iter().enumerate() {
                    dst_rgba32f[i * 4] = f32::from(px[0]) / 255.0;
                    dst_rgba32f[i * 4 + 1] = f32::from(px[1]) / 255.0;
                    dst_rgba32f[i * 4 + 2] = f32::from(px[2]) / 255.0;
                    dst_rgba32f[i * 4 + 3] = f32::from(px[3]) / 255.0;
                }
            }
        }
        Ok(())
    }
}

/// Streaming PNG reader using `png::Reader::next_row()` with a bounded sliding scanline cache.
pub struct StreamingPngSource {
    path: PathBuf,
    width: u32,
    height: u32,
    reader: Option<png::Reader<BufReader<File>>>,
    next_decode_row: u32,
    ring_start_row: u32,
    ring_rows: Vec<Vec<f32>>,
    max_ring_rows: usize,
    channels: usize,
    bit_depth: u8,
    palette: Option<(Vec<u8>, Option<Vec<u8>>)>,
}

impl StreamingPngSource {
    /// Opens a PNG file, validating dimensions against `limits` without allocating full-image pixels.
    pub fn open(path: &Path, limits: &DecodeLimits, cache_rows: usize) -> Result<Self, TiledError> {
        let mut src = Self {
            path: path.to_path_buf(),
            width: 0,
            height: 0,
            reader: None,
            next_decode_row: 0,
            ring_start_row: 0,
            ring_rows: Vec::new(),
            max_ring_rows: cache_rows.max(16),
            channels: 4,
            bit_depth: 8,
            palette: None,
        };
        src.reset_reader(Some(limits))?;
        Ok(src)
    }

    fn reset_reader(&mut self, limits: Option<&DecodeLimits>) -> Result<(), TiledError> {
        let file = File::open(&self.path)?;
        let decoder = if let Some(lim) = limits {
            png::Decoder::new_with_limits(
                BufReader::new(file),
                png::Limits {
                    bytes: lim.max_bytes,
                },
            )
        } else {
            png::Decoder::new(BufReader::new(file))
        };
        let reader = decoder
            .read_info()
            .map_err(|e| TiledError::Png(e.to_string()))?;
        let info = reader.info();
        if info.interlaced {
            return Err(TiledError::Png(
                "StreamingPngSource requires non-interlaced PNG for O(1) row streaming".into(),
            ));
        }
        let width = info.width;
        let height = info.height;
        let bit_depth = info.bit_depth as u8;
        let channels = info.color_type.samples();
        if let Some(lim) = limits {
            let bpp = channels * if bit_depth == 16 { 2 } else { 1 };
            lim.check_dimensions(width, height, bpp)
                .map_err(TiledError::Png)?;
        }
        let palette = if info.color_type == png::ColorType::Indexed {
            Some((
                info.palette.as_deref().unwrap_or(&[]).to_vec(),
                info.trns.as_deref().map(<[u8]>::to_vec),
            ))
        } else {
            None
        };
        self.width = width;
        self.height = height;
        self.channels = channels;
        self.bit_depth = bit_depth;
        self.palette = palette;
        self.reader = Some(reader);
        self.next_decode_row = 0;
        self.ring_start_row = 0;
        self.ring_rows.clear();
        Ok(())
    }

    fn decode_next_row_into_ring(&mut self) -> Result<(), TiledError> {
        let w = self.width as usize;
        let row_bytes = {
            let reader = self
                .reader
                .as_mut()
                .ok_or_else(|| TiledError::Png("PNG reader missing".into()))?;
            let row = reader
                .next_row()
                .map_err(|e| TiledError::Png(e.to_string()))?
                .ok_or_else(|| TiledError::Png("unexpected EOF before expected PNG height".into()))?;
            row.data().to_vec()
        };

        let mut rgba = vec![0.0_f32; w * 4];
        if let Some((ref pal, ref trns)) = self.palette {
            let bpp = usize::from(self.bit_depth);
            let mask = ((1_u16 << self.bit_depth) - 1) as u8;
            for x in 0..w {
                let bit_idx = x * bpp;
                let byte = row_bytes[bit_idx / 8];
                let shift = 8 - bpp - (bit_idx % 8);
                let idx = usize::from((byte >> shift) & mask);
                let base = idx * 3;
                if base + 2 >= pal.len() {
                    return Err(TiledError::Png("PNG palette index out of range".into()));
                }
                let a = trns.as_ref().and_then(|t| t.get(idx).copied()).unwrap_or(255);
                rgba[x * 4] = f32::from(pal[base]) / 255.0;
                rgba[x * 4 + 1] = f32::from(pal[base + 1]) / 255.0;
                rgba[x * 4 + 2] = f32::from(pal[base + 2]) / 255.0;
                rgba[x * 4 + 3] = f32::from(a) / 255.0;
            }
        } else if self.bit_depth == 16 {
            let ch = self.channels;
            for x in 0..w {
                let s = |c: usize| -> f32 {
                    let off = (x * ch + c) * 2;
                    f32::from(u16::from_be_bytes([row_bytes[off], row_bytes[off + 1]])) / 65535.0
                };
                match ch {
                    1 => {
                        let g = s(0);
                        rgba[x * 4..x * 4 + 4].copy_from_slice(&[g, g, g, 1.0]);
                    }
                    2 => {
                        let g = s(0);
                        rgba[x * 4..x * 4 + 4].copy_from_slice(&[g, g, g, s(1)]);
                    }
                    3 => rgba[x * 4..x * 4 + 4].copy_from_slice(&[s(0), s(1), s(2), 1.0]),
                    _ => rgba[x * 4..x * 4 + 4].copy_from_slice(&[s(0), s(1), s(2), s(3)]),
                }
            }
        } else if self.bit_depth < 8 {
            // Only grey has several pixels in one byte.
            let bits = usize::from(self.bit_depth);
            let most = (1_u16 << bits) - 1;
            for x in 0..w {
                let shift = 8 - bits - (x * bits) % 8;
                let g = u16::from(row_bytes[x * bits / 8]) >> shift & most;
                let g = f32::from(g) / f32::from(most);
                rgba[x * 4..x * 4 + 4].copy_from_slice(&[g, g, g, 1.0]);
            }
        } else {
            let ch = self.channels;
            for x in 0..w {
                let s = |c: usize| f32::from(row_bytes[x * ch + c]) / 255.0;
                match ch {
                    1 => {
                        let g = s(0);
                        rgba[x * 4..x * 4 + 4].copy_from_slice(&[g, g, g, 1.0]);
                    }
                    2 => {
                        let g = s(0);
                        rgba[x * 4..x * 4 + 4].copy_from_slice(&[g, g, g, s(1)]);
                    }
                    3 => rgba[x * 4..x * 4 + 4].copy_from_slice(&[s(0), s(1), s(2), 1.0]),
                    _ => rgba[x * 4..x * 4 + 4].copy_from_slice(&[s(0), s(1), s(2), s(3)]),
                }
            }
        }

        if self.ring_rows.len() == self.max_ring_rows {
            self.ring_rows.remove(0);
            self.ring_start_row += 1;
        }
        self.ring_rows.push(rgba);
        self.next_decode_row += 1;
        Ok(())
    }
}

impl TiledSource for StreamingPngSource {
    fn width(&self) -> u32 {
        self.width
    }

    fn height(&self) -> u32 {
        self.height
    }

    fn read_rows_rgba32f(
        &mut self,
        start_row: u32,
        row_count: u32,
        dst_rgba32f: &mut [f32],
    ) -> Result<(), TiledError> {
        let end_row = start_row
            .checked_add(row_count)
            .ok_or_else(|| TiledError::InvalidParameter("row range overflow".into()))?;
        if end_row > self.height {
            return Err(TiledError::InvalidParameter("source row out of bounds".into()));
        }
        let row_floats = (self.width as usize) * 4;
        if dst_rgba32f.len() != (row_count as usize) * row_floats {
            return Err(TiledError::InvalidParameter("dst_rgba32f length mismatch".into()));
        }

        // Ensure cache capacity is at least `row_count` so decoding this window cannot evict `start_row`.
        if (row_count as usize) > self.max_ring_rows {
            self.max_ring_rows = row_count as usize;
        }
        // If caller requests an earlier row no longer in cache (e.g., checkpoint resume), rewind cleanly.
        if start_row < self.ring_start_row {
            self.reset_reader(None)?;
        }
        while self.next_decode_row < end_row {
            self.decode_next_row_into_ring()?;
        }

        for r in 0..(row_count as usize) {
            let global_r = start_row + (r as u32);
            let ring_idx = global_r
                .checked_sub(self.ring_start_row)
                .ok_or_else(|| TiledError::Png("streaming ring buffer underflow".into()))?
                as usize;
            let dst_off = r * row_floats;
            dst_rgba32f[dst_off..dst_off + row_floats].copy_from_slice(&self.ring_rows[ring_idx]);
        }
        Ok(())
    }
}

/// Binary raw slab file (`BSLAB001`) for random-access out-of-core pixel storage on disk.
pub struct BinaryRawSlab {
    file: File,
    pub width: u32,
    pub height: u32,
    pub format: StreamPixelFormat,
}

impl BinaryRawSlab {
    /// Creates (or truncates) a binary raw slab file pre-sized for `width * height`.
    pub fn create(path: &Path, width: u32, height: u32, format: StreamPixelFormat) -> Result<Self, TiledError> {
        if width == 0 || height == 0 {
            return Err(TiledError::InvalidParameter("slab dimensions must be > 0".into()));
        }
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(path)?;

        let mut hdr = [0_u8; 24];
        hdr[0..8].copy_from_slice(SLAB_MAGIC);
        hdr[8..12].copy_from_slice(&width.to_le_bytes());
        hdr[12..16].copy_from_slice(&height.to_le_bytes());
        hdr[16..20].copy_from_slice(&format.tag().to_le_bytes());
        hdr[20..24].copy_from_slice(&0_u32.to_le_bytes());
        file.write_all(&hdr)?;

        let total_bytes = SLAB_HEADER_BYTES
            + (u64::from(width) * u64::from(height) * (format.bytes_per_pixel() as u64));
        file.set_len(total_bytes)?;
        file.flush()?;

        Ok(Self {
            file,
            width,
            height,
            format,
        })
    }

    /// Opens an existing binary raw slab file for reading/resuming.
    pub fn open(path: &Path) -> Result<Self, TiledError> {
        let mut file = OpenOptions::new().read(true).write(true).open(path)?;
        let mut hdr = [0_u8; 24];
        file.read_exact(&mut hdr)?;
        if &hdr[0..8] != SLAB_MAGIC {
            return Err(TiledError::InvalidParameter("invalid BSLAB001 magic".into()));
        }
        let width = u32::from_le_bytes(hdr[8..12].try_into().unwrap());
        let height = u32::from_le_bytes(hdr[12..16].try_into().unwrap());
        let format = StreamPixelFormat::from_tag(u32::from_le_bytes(hdr[16..20].try_into().unwrap()))?;
        Ok(Self {
            file,
            width,
            height,
            format,
        })
    }

    /// Writes `row_count` contiguous rows starting at `start_row`.
    pub fn write_rows(&mut self, start_row: u32, row_count: u32, bytes: &[u8]) -> Result<(), TiledError> {
        let row_bytes = (self.width as usize) * self.format.bytes_per_pixel();
        let expected = (row_count as usize) * row_bytes;
        if bytes.len() != expected {
            return Err(TiledError::InvalidParameter(format!(
                "slab write_rows len {} != expected {expected}",
                bytes.len()
            )));
        }
        if start_row.checked_add(row_count).is_none_or(|e| e > self.height) {
            return Err(TiledError::InvalidParameter("slab write_rows out of bounds".into()));
        }
        let off = SLAB_HEADER_BYTES + (u64::from(start_row) * (row_bytes as u64));
        self.file.seek(SeekFrom::Start(off))?;
        self.file.write_all(bytes)?;
        Ok(())
    }

    /// Reads `row_count` contiguous rows starting at `start_row`.
    pub fn read_rows(&mut self, start_row: u32, row_count: u32, dst: &mut [u8]) -> Result<(), TiledError> {
        let row_bytes = (self.width as usize) * self.format.bytes_per_pixel();
        let expected = (row_count as usize) * row_bytes;
        if dst.len() != expected {
            return Err(TiledError::InvalidParameter("slab read_rows len mismatch".into()));
        }
        if start_row.checked_add(row_count).is_none_or(|e| e > self.height) {
            return Err(TiledError::InvalidParameter("slab read_rows out of bounds".into()));
        }
        let off = SLAB_HEADER_BYTES + (u64::from(start_row) * (row_bytes as u64));
        self.file.seek(SeekFrom::Start(off))?;
        self.file.read_exact(dst)?;
        Ok(())
    }

    /// Reads a small rectangular crop directly from disk without loading the full image.
    pub fn read_rect(&mut self, x: u32, y: u32, w: u32, h: u32) -> Result<Vec<u8>, TiledError> {
        if x.checked_add(w).is_none_or(|e| e > self.width)
            || y.checked_add(h).is_none_or(|e| e > self.height)
        {
            return Err(TiledError::InvalidParameter("slab read_rect out of bounds".into()));
        }
        let bpp = self.format.bytes_per_pixel();
        let stride = u64::from(self.width) * (bpp as u64);
        let row_len = (w as usize) * bpp;
        let mut out = vec![0_u8; row_len * (h as usize)];
        for dy in 0..h {
            let off = SLAB_HEADER_BYTES + u64::from(y + dy) * stride + u64::from(x) * (bpp as u64);
            self.file.seek(SeekFrom::Start(off))?;
            let dst_off = (dy as usize) * row_len;
            self.file.read_exact(&mut out[dst_off..dst_off + row_len])?;
        }
        Ok(out)
    }

    /// Streams this slab to a PNG file row-by-row with bounded RAM usage.
    pub fn export_png(&mut self, png_path: &Path, fast_compression: bool) -> Result<(), TiledError> {
        let ct = match self.format {
            StreamPixelFormat::Rgb8 => png::ColorType::Rgb,
            StreamPixelFormat::Rgba8 => png::ColorType::Rgba,
            StreamPixelFormat::Rgba32f => png::ColorType::Rgb,
        };
        if let Some(parent) = png_path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        let out_file = File::create(png_path)?;
        let bw = BufWriter::with_capacity(512 * 1024, out_file);
        let mut enc = png::Encoder::new(bw, self.width, self.height);
        enc.set_color(ct);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_compression(if fast_compression {
            png::Compression::Fast
        } else {
            png::Compression::Default
        });
        enc.set_filter(png::FilterType::Sub);

        let mut writer = enc
            .write_header()
            .map_err(|e| TiledError::Png(e.to_string()))?;
        {
            let mut stream = writer
                .stream_writer_with_size(256 * 1024)
                .map_err(|e| TiledError::Png(e.to_string()))?;
            let chunk_rows = 32_u32.min(self.height);
            let src_row_bytes = (self.width as usize) * self.format.bytes_per_pixel();
            let mut raw_buf = vec![0_u8; (chunk_rows as usize) * src_row_bytes];
            let mut rgb8_scratch = if self.format == StreamPixelFormat::Rgba32f {
                vec![0_u8; (self.width as usize) * 3]
            } else {
                Vec::new()
            };

            let mut y = 0_u32;
            while y < self.height {
                let take = chunk_rows.min(self.height - y);
                let slice = &mut raw_buf[..(take as usize) * src_row_bytes];
                self.read_rows(y, take, slice)?;
                if self.format == StreamPixelFormat::Rgba32f {
                    for r in 0..(take as usize) {
                        let row = &slice[r * src_row_bytes..(r + 1) * src_row_bytes];
                        for (x, px) in row.as_chunks::<16>().0.iter().enumerate() {
                            let r_f = f32::from_le_bytes(px[0..4].try_into().unwrap());
                            let g_f = f32::from_le_bytes(px[4..8].try_into().unwrap());
                            let b_f = f32::from_le_bytes(px[8..12].try_into().unwrap());
                            rgb8_scratch[x * 3] = (r_f.clamp(0.0, 1.0) * 255.0).round() as u8;
                            rgb8_scratch[x * 3 + 1] = (g_f.clamp(0.0, 1.0) * 255.0).round() as u8;
                            rgb8_scratch[x * 3 + 2] = (b_f.clamp(0.0, 1.0) * 255.0).round() as u8;
                        }
                        stream
                            .write_all(&rgb8_scratch)
                            .map_err(|e| TiledError::Png(e.to_string()))?;
                    }
                } else {
                    stream
                        .write_all(slice)
                        .map_err(|e| TiledError::Png(e.to_string()))?;
                }
                y += take;
            }
            stream.finish().map_err(|e| TiledError::Png(e.to_string()))?;
        }
        writer.finish().map_err(|e| TiledError::Png(e.to_string()))?;
        Ok(())
    }
}

/// Configuration for [`TiledUpscaleJob`].
#[derive(Debug, Clone)]
pub struct TiledUpscaleConfig {
    pub dst_width: u32,
    pub dst_height: u32,
    pub algorithm: UpscaleAlgorithm,
    pub format: StreamPixelFormat,
    pub max_ram_bytes: usize,
    pub threads: usize,
    pub halo: u32,
    /// Optional checkpoint directory enabling crash-recovery resume via slab + overlap persistence.
    pub checkpoint_dir: Option<PathBuf>,
    /// Fast deflate (`png::Compression::Fast`) for large streaming PNGs.
    pub fast_png: bool,
    /// Optional artificial band limit (in bands) for testing crash/interrupt + resume determinism.
    pub stop_after_bands: Option<u32>,
}

/// Summary metrics returned after a tiled streaming upscale run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TiledRunReport {
    pub plan: AdaptiveTilePlan,
    pub completed_bands: u32,
    pub total_bands: u32,
    pub resumed_from_band: u32,
    pub peak_rss_bytes: u64,
    pub finished: bool,
}

#[inline]
fn feather_weight_1d(coord: u32, start: u32, end: u32, total: u32, halo: u32) -> f32 {
    if halo == 0 {
        return 1.0;
    }
    let span = (2 * halo) as f32;
    let mut w = 1.0_f32;
    if start > 0 && coord < start + halo {
        let left_edge = start - halo;
        w = w.min(((coord - left_edge) as f32 + 0.5) / span);
    }
    if end < total && coord >= end - halo {
        let right_start = end - halo;
        w = w.min(1.0 - ((coord - right_start) as f32 + 0.5) / span);
    }
    w.clamp(0.0, 1.0)
}

struct CheckpointState {
    completed_bands: u32,
    overlap_rgba: Vec<f32>,
    overlap_weights: Vec<f32>,
}

fn save_checkpoint(
    dir: &Path,
    plan: AdaptiveTilePlan,
    dst_w: u32,
    dst_h: u32,
    completed_bands: u32,
    overlap_rows: &[f32],
    overlap_weights: &[f32],
) -> Result<(), TiledError> {
    let tile_w = plan.tile_w;
    let tile_h = plan.tile_h;
    let halo = plan.halo;
    fs::create_dir_all(dir)?;
    let tmp_ovl = dir.join("overlap.bin.tmp");
    {
        let mut f = BufWriter::new(File::create(&tmp_ovl)?);
        f.write_all(&(overlap_rows.len() as u64).to_le_bytes())?;
        for &v in overlap_rows {
            f.write_all(&v.to_le_bytes())?;
        }
        for &w in overlap_weights {
            f.write_all(&w.to_le_bytes())?;
        }
        f.flush()?;
    }
    fs::rename(&tmp_ovl, dir.join("overlap.bin"))?;

    let tmp_chk = dir.join("checkpoint.bin.tmp");
    {
        let mut f = File::create(&tmp_chk)?;
        f.write_all(CHECKPOINT_MAGIC)?;
        f.write_all(&dst_w.to_le_bytes())?;
        f.write_all(&dst_h.to_le_bytes())?;
        f.write_all(&tile_w.to_le_bytes())?;
        f.write_all(&tile_h.to_le_bytes())?;
        f.write_all(&halo.to_le_bytes())?;
        f.write_all(&completed_bands.to_le_bytes())?;
        f.flush()?;
    }
    fs::rename(&tmp_chk, dir.join("checkpoint.bin"))?;
    Ok(())
}

fn load_checkpoint(
    dir: &Path,
    dst_w: u32,
    dst_h: u32,
    plan: AdaptiveTilePlan,
) -> Result<Option<CheckpointState>, TiledError> {
    let tile_w = plan.tile_w;
    let tile_h = plan.tile_h;
    let halo = plan.halo;
    let chk_path = dir.join("checkpoint.bin");
    let ovl_path = dir.join("overlap.bin");
    if !chk_path.is_file() || !ovl_path.is_file() {
        return Ok(None);
    }
    let mut f = File::open(&chk_path)?;
    let mut hdr = [0_u8; 32];
    f.read_exact(&mut hdr)?;
    if &hdr[0..8] != CHECKPOINT_MAGIC {
        return Err(TiledError::CheckpointMismatch("invalid checkpoint magic".into()));
    }
    let cw = u32::from_le_bytes(hdr[8..12].try_into().unwrap());
    let ch = u32::from_le_bytes(hdr[12..16].try_into().unwrap());
    let ctw = u32::from_le_bytes(hdr[16..20].try_into().unwrap());
    let cth = u32::from_le_bytes(hdr[20..24].try_into().unwrap());
    let chalo = u32::from_le_bytes(hdr[24..28].try_into().unwrap());
    let completed = u32::from_le_bytes(hdr[28..32].try_into().unwrap());
    if (cw, ch, ctw, cth, chalo) != (dst_w, dst_h, tile_w, tile_h, halo) {
        return Err(TiledError::CheckpointMismatch(format!(
            "checkpoint params ({cw}x{ch} tile {ctw}x{cth} halo {chalo}) != ({dst_w}x{dst_h} tile {tile_w}x{tile_h} halo {halo})"
        )));
    }

    let mut of = BufReader::new(File::open(&ovl_path)?);
    let mut len_buf = [0_u8; 8];
    of.read_exact(&mut len_buf)?;
    let ovl_len = u64::from_le_bytes(len_buf) as usize;
    let expected_ovl = (dst_w as usize) * (2 * (halo as usize)) * 4;
    if ovl_len != expected_ovl {
        return Err(TiledError::CheckpointMismatch("overlap length mismatch".into()));
    }
    let mut ovl_bytes = vec![0_u8; ovl_len * 4];
    of.read_exact(&mut ovl_bytes)?;
    let ovl_rgba: Vec<f32> = ovl_bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| f32::from_le_bytes(*c))
        .collect();
    let mut w_bytes = vec![0_u8; (ovl_len / 4) * 4];
    of.read_exact(&mut w_bytes)?;
    let ovl_w: Vec<f32> = w_bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| f32::from_le_bytes(*c))
        .collect();

    Ok(Some(CheckpointState {
        completed_bands: completed,
        overlap_rgba: ovl_rgba,
        overlap_weights: ovl_w,
    }))
}

fn encode_rgba32f_row_into(dst_bytes: &mut [u8], acc_rgba: &[f32], acc_w: &[f32], format: StreamPixelFormat) {
    let w = acc_w.len();
    match format {
        StreamPixelFormat::Rgb8 => {
            for x in 0..w {
                let inv = if acc_w[x] > 1e-8 { 1.0 / acc_w[x] } else { 1.0 };
                dst_bytes[x * 3] = ((acc_rgba[x * 4] * inv).clamp(0.0, 1.0) * 255.0).round() as u8;
                dst_bytes[x * 3 + 1] =
                    ((acc_rgba[x * 4 + 1] * inv).clamp(0.0, 1.0) * 255.0).round() as u8;
                dst_bytes[x * 3 + 2] =
                    ((acc_rgba[x * 4 + 2] * inv).clamp(0.0, 1.0) * 255.0).round() as u8;
            }
        }
        StreamPixelFormat::Rgba8 => {
            for x in 0..w {
                let inv = if acc_w[x] > 1e-8 { 1.0 / acc_w[x] } else { 1.0 };
                dst_bytes[x * 4] = ((acc_rgba[x * 4] * inv).clamp(0.0, 1.0) * 255.0).round() as u8;
                dst_bytes[x * 4 + 1] =
                    ((acc_rgba[x * 4 + 1] * inv).clamp(0.0, 1.0) * 255.0).round() as u8;
                dst_bytes[x * 4 + 2] =
                    ((acc_rgba[x * 4 + 2] * inv).clamp(0.0, 1.0) * 255.0).round() as u8;
                dst_bytes[x * 4 + 3] =
                    ((acc_rgba[x * 4 + 3] * inv).clamp(0.0, 1.0) * 255.0).round() as u8;
            }
        }
        StreamPixelFormat::Rgba32f => {
            for x in 0..w {
                let inv = if acc_w[x] > 1e-8 { 1.0 / acc_w[x] } else { 1.0 };
                for c in 0..4 {
                    let v = acc_rgba[x * 4 + c] * inv;
                    let off = (x * 4 + c) * 4;
                    dst_bytes[off..off + 4].copy_from_slice(&v.to_le_bytes());
                }
            }
        }
    }
}

/// Runs an out-of-core tiled streaming upscale from `source` to a PNG file (and optional binary slab).
///
/// Guarantees:
/// - Adaptive tile/band sizing bounded by `config.max_ram_bytes`
/// - Overlapping cosine/linear feather-blended halos across both X and Y tile boundaries (zero seams)
/// - Optional crash-recovery checkpoint resume via `config.checkpoint_dir`
pub fn run_tiled_upscale_to_png(
    source: &mut dyn TiledSource,
    out_png_path: &Path,
    out_slab_path: Option<&Path>,
    config: &TiledUpscaleConfig,
) -> Result<TiledRunReport, TiledError> {
    let src_w = source.width();
    let src_h = source.height();
    let dst_w = config.dst_width;
    let dst_h = config.dst_height;
    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 {
        return Err(TiledError::InvalidParameter("dimensions must be > 0".into()));
    }

    let plan = compute_adaptive_tile_plan(dst_w, dst_h, config.max_ram_bytes, config.halo);
    let halo = plan.halo;
    let ovl_h = (halo * 2) as usize;
    let dw = dst_w as usize;

    // If checkpointing is enabled, use a disk-backed slab (either `out_slab_path` or `checkpoint_dir/output.slab`).
    let slab_path_owned: Option<PathBuf> = if out_slab_path.is_some() {
        out_slab_path.map(Path::to_path_buf)
    } else {
        config
            .checkpoint_dir
            .as_ref()
            .map(|d| d.join("output.slab"))
    };

    let mut resumed_from_band = 0_u32;
    let mut prev_ovl_rgba = vec![0.0_f32; dw * ovl_h * 4];
    let mut prev_ovl_w = vec![0.0_f32; dw * ovl_h];

    let mut slab_opt = if let Some(ref sp) = slab_path_owned {
        if let Some(ref chk_dir) = config.checkpoint_dir
            && sp.is_file()
            && let Some(chk) = load_checkpoint(chk_dir, dst_w, dst_h, plan)?
        {
            resumed_from_band = chk.completed_bands;
            prev_ovl_rgba = chk.overlap_rgba;
            prev_ovl_w = chk.overlap_weights;
            Some(BinaryRawSlab::open(sp)?)
        } else {
            Some(BinaryRawSlab::create(sp, dst_w, dst_h, config.format)?)
        }
    } else {
        None
    };

    // Direct streaming PNG writer when no slab is used (zero extra disk slab needed!).
    enum DirectPng {
        None,
        Active {
            writer: png::Writer<BufWriter<File>>,
        },
    }

    let mut direct_png = if slab_opt.is_none() {
        if config.format == StreamPixelFormat::Rgba32f {
            return Err(TiledError::InvalidParameter(
                "PNG cannot directly encode Rgba32f without slab/conversion; use Rgb8 or Rgba8".into(),
            ));
        }
        if let Some(parent) = out_png_path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        let out_file = File::create(out_png_path)?;
        let bw = BufWriter::with_capacity(512 * 1024, out_file);
        let mut enc = png::Encoder::new(bw, dst_w, dst_h);
        enc.set_color(match config.format {
            StreamPixelFormat::Rgb8 => png::ColorType::Rgb,
            StreamPixelFormat::Rgba8 => png::ColorType::Rgba,
            StreamPixelFormat::Rgba32f => unreachable!(),
        });
        enc.set_depth(png::BitDepth::Eight);
        enc.set_compression(if config.fast_png {
            png::Compression::Fast
        } else {
            png::Compression::Default
        });
        enc.set_filter(png::FilterType::Sub);
        let writer = enc
            .write_header()
            .map_err(|e| TiledError::Png(e.to_string()))?;
        DirectPng::Active { writer }
    } else {
        DirectPng::None
    };

    let mut completed_bands = resumed_from_band;
    let mut finished = true;

    {
        let mut direct_stream = match direct_png {
            DirectPng::Active { ref mut writer } => Some(
                writer
                    .stream_writer_with_size(256 * 1024)
                    .map_err(|e| TiledError::Png(e.to_string()))?,
            ),
            DirectPng::None => None,
        };

        let band_buf_h = (plan.tile_h as usize) + ovl_h;
        let mut band_rgba = vec![0.0_f32; dw * band_buf_h * 4];
        let mut band_w = vec![0.0_f32; dw * band_buf_h];
        let mut tile_scratch = Vec::new();
        let mut src_slab = Vec::new();
        let mut row_encode_buf = vec![0_u8; dw * config.format.bytes_per_pixel()];

        for ty in resumed_from_band..plan.tiles_y {
            if let Some(stop_at) = config.stop_after_bands
                && completed_bands >= stop_at
            {
                finished = false;
                break;
            }

            let ty0 = ty * plan.tile_h;
            let ty1 = (ty0 + plan.tile_h).min(dst_h);
            let hy0 = ty0.saturating_sub(halo);
            let hy1 = (ty1 + halo).min(dst_h);
            let ext_h = hy1 - hy0;

            let active_rows = (hy1 - hy0) as usize;
            band_rgba[..dw * active_rows * 4].fill(0.0);
            band_w[..dw * active_rows].fill(0.0);

            // Seed the top overlap zone `[hy0 .. ty0 + halo)` from previous band's saved bottom overlap.
            if ty > 0 && ovl_h > 0 {
                let copy_rows = ovl_h.min(active_rows);
                band_rgba[..dw * copy_rows * 4].copy_from_slice(&prev_ovl_rgba[..dw * copy_rows * 4]);
                band_w[..dw * copy_rows].copy_from_slice(&prev_ovl_w[..dw * copy_rows]);
            }

            // Load only the source scanline window needed for this entire extended band.
            let (src_y0, src_y1) =
                source_row_range_for_region(src_h, dst_h, hy0, ext_h, config.algorithm);
            let src_rows = src_y1 - src_y0;
            let src_floats = (src_rows as usize) * (src_w as usize) * 4;
            src_slab.resize(src_floats, 0.0);
            source.read_rows_rgba32f(src_y0, src_rows, &mut src_slab)?;

            // Process each 2D tile in this band and feather-blend into `band_rgba`.
            for tx in 0..plan.tiles_x {
                let tx0 = tx * plan.tile_w;
                let tx1 = (tx0 + plan.tile_w).min(dst_w);
                let hx0 = tx0.saturating_sub(halo);
                let hx1 = (tx1 + halo).min(dst_w);
                let ext_w = hx1 - hx0;

                let tile_floats = (ext_w as usize) * (ext_h as usize) * 4;
                tile_scratch.resize(tile_floats, 0.0);
                upscale_region_rgba32f(
                    &src_slab,
                    src_w,
                    src_h,
                    src_y0,
                    dst_w,
                    dst_h,
                    hx0,
                    hy0,
                    ext_w,
                    ext_h,
                    config.algorithm,
                    config.threads,
                    &mut tile_scratch,
                )
                .map_err(|e| TiledError::Upscale(e.to_string()))?;

                // Precompute 1D feather weights for this tile and blend into `band_rgba`.
                let wx_lut: Vec<f32> = (hx0..hx1)
                    .map(|gx| feather_weight_1d(gx, tx0, tx1, dst_w, halo))
                    .collect();
                let wy_lut: Vec<f32> = (hy0..hy1)
                    .map(|gy| feather_weight_1d(gy, ty0, ty1, dst_h, halo))
                    .collect();

                for (ly, &wy) in wy_lut.iter().enumerate() {
                    let band_row_off = ly * dw + (hx0 as usize);
                    let tile_row = &tile_scratch[ly * (ext_w as usize) * 4..(ly + 1) * (ext_w as usize) * 4];
                    let dst_rgba_slice = &mut band_rgba[band_row_off * 4..(band_row_off + (ext_w as usize)) * 4];
                    let dst_w_slice = &mut band_w[band_row_off..band_row_off + (ext_w as usize)];
                    for (lx, &wx) in wx_lut.iter().enumerate() {
                        let w = (wx * wy).max(1e-6);
                        let t_off = lx * 4;
                        let b_off = lx * 4;
                        dst_rgba_slice[b_off] += tile_row[t_off] * w;
                        dst_rgba_slice[b_off + 1] += tile_row[t_off + 1] * w;
                        dst_rgba_slice[b_off + 2] += tile_row[t_off + 2] * w;
                        dst_rgba_slice[b_off + 3] += tile_row[t_off + 3] * w;
                        dst_w_slice[lx] += w;
                    }
                }
            }

            // Rows up to `flush_end_gy` will never be touched by later bands!
            let flush_end_gy = if ty + 1 == plan.tiles_y {
                dst_h
            } else {
                ty1.saturating_sub(halo)
            };
            let flush_start_gy = if ty == 0 {
                0
            } else {
                ty0.saturating_sub(halo)
            };

            for gy in flush_start_gy..flush_end_gy {
                let ly = (gy - hy0) as usize;
                let row_rgba = &band_rgba[ly * dw * 4..(ly + 1) * dw * 4];
                let row_w = &band_w[ly * dw..(ly + 1) * dw];
                encode_rgba32f_row_into(&mut row_encode_buf, row_rgba, row_w, config.format);
                if let Some(ref mut slab) = slab_opt {
                    slab.write_rows(gy, 1, &row_encode_buf)?;
                }
                if let Some(ref mut stream) = direct_stream {
                    stream
                        .write_all(&row_encode_buf)
                        .map_err(|e| TiledError::Png(e.to_string()))?;
                }
            }

            // Save bottom overlap rows `[flush_end_gy .. hy1)` for the next band (and checkpoint).
            if ty + 1 < plan.tiles_y && ovl_h > 0 {
                let rem_start_ly = (flush_end_gy - hy0) as usize;
                let rem_rows = (hy1 - flush_end_gy) as usize;
                prev_ovl_rgba[..dw * rem_rows * 4]
                    .copy_from_slice(&band_rgba[rem_start_ly * dw * 4..(rem_start_ly + rem_rows) * dw * 4]);
                prev_ovl_w[..dw * rem_rows].copy_from_slice(&band_w[rem_start_ly * dw..(rem_start_ly + rem_rows) * dw]);
            }

            completed_bands += 1;

            if let Some(ref chk_dir) = config.checkpoint_dir {
                save_checkpoint(
                    chk_dir,
                    plan,
                    dst_w,
                    dst_h,
                    completed_bands,
                    &prev_ovl_rgba,
                    &prev_ovl_w,
                )?;
            }
        }

        if let Some(stream) = direct_stream
            && finished
        {
            stream.finish().map_err(|e| TiledError::Png(e.to_string()))?;
        }
    }

    if finished {
        if let DirectPng::Active { writer } = direct_png {
            writer.finish().map_err(|e| TiledError::Png(e.to_string()))?;
        } else if let Some(ref mut slab) = slab_opt {
            slab.export_png(out_png_path, config.fast_png)?;
        }
    }

    let peak_rss_bytes = process_peak_rss_bytes().unwrap_or(0);
    Ok(TiledRunReport {
        plan,
        completed_bands,
        total_bands: plan.tiles_y,
        resumed_from_band,
        peak_rss_bytes,
        finished,
    })
}

/// Queries the current OS process peak resident set size (working set) in bytes.
#[must_use]
pub fn process_peak_rss_bytes() -> Option<u64> {
    #[cfg(windows)]
    {
        #[repr(C)]
        struct ProcessMemoryCounters {
            cb: u32,
            page_fault_count: u32,
            peak_working_set_size: usize,
            working_set_size: usize,
            quota_peak_paged_pool_usage: usize,
            quota_paged_pool_usage: usize,
            quota_peak_non_paged_pool_usage: usize,
            quota_non_paged_pool_usage: usize,
            pagefile_usage: usize,
            peak_pagefile_usage: usize,
        }
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetCurrentProcess() -> *mut core::ffi::c_void;
            fn K32GetProcessMemoryInfo(
                process: *mut core::ffi::c_void,
                ppsmem_counters: *mut ProcessMemoryCounters,
                cb: u32,
            ) -> i32;
        }
        let mut pmc = std::mem::MaybeUninit::<ProcessMemoryCounters>::zeroed();
        let cb = std::mem::size_of::<ProcessMemoryCounters>() as u32;
        // SAFETY: `cb` matches struct size and `GetCurrentProcess` returns pseudo-handle `-1`.
        let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), pmc.as_mut_ptr(), cb) };
        if ok != 0 {
            // SAFETY: `K32GetProcessMemoryInfo` succeeded and populated all fields of `pmc`.
            let pmc = unsafe { pmc.assume_init() };
            return Some(pmc.peak_working_set_size as u64);
        }
        None
    }
    #[cfg(target_os = "linux")]
    {
        let status = fs::read_to_string("/proc/self/status").ok()?;
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("VmHWM:") {
                let kb: u64 = rest.split_whitespace().next()?.parse().ok()?;
                return Some(kb * 1024);
            }
        }
        None
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        None
    }
}
