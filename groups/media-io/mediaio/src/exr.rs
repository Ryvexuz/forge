//! Bit-exact lossless OpenEXR codec backed by the pure-Rust `exr` crate.
//!
//! Supports `f16` (arbitrary bit patterns including NaN payloads, +/-inf, -0.0, subnormals),
//! `f32`, and `u32` channels, arbitrary named layers (`depth.Z`), scanline & tiled layouts,
//! data/display windows, and lossless compressions (`None`, `Rle`, `Zip1`, `Zip16`, `Piz`).
//! Lossy EXR compressions (`Pxr24`, `B44`, `Dwaa`) are refused explicitly.

use std::fmt;
use std::io::Cursor;

use exr::meta::MetaData;
use exr::meta::attribute::{IntegerBounds, Text};
use exr::prelude::{
    AnyChannel, AnyChannels, Blocks, Compression, Encoding, FlatSamples, Image as ExrCrateImage,
    ImageAttributes, Layer, LayerAttributes, LineOrder, ReadChannels, ReadLayers, SmallVec, Vec2,
    WritableImage, f16, read,
};

use crate::limits::DecodeLimits;

/// Supported EXR compression modes (lossy variants explicitly rejected on write).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExrCompression {
    None,
    Rle,
    Zip1,
    Zip16,
    Piz,
    // Lossy variants listed explicitly so callers receive a named refusal instead of silent data loss.
    Pxr24,
    B44,
    Dwaa,
}

impl ExrCompression {
    #[must_use]
    pub const fn is_lossless(self) -> bool {
        matches!(
            self,
            Self::None | Self::Rle | Self::Zip1 | Self::Zip16 | Self::Piz
        )
    }

    fn to_exr(self) -> Result<Compression, ExrError> {
        match self {
            Self::None => Ok(Compression::Uncompressed),
            Self::Rle => Ok(Compression::RLE),
            Self::Zip1 => Ok(Compression::ZIP1),
            Self::Zip16 => Ok(Compression::ZIP16),
            Self::Piz => Ok(Compression::PIZ),
            Self::Pxr24 | Self::B44 | Self::Dwaa => {
                Err(ExrError::UnsupportedLossyCompression(self))
            }
        }
    }

    fn from_exr(c: Compression) -> Result<Self, ExrError> {
        match c {
            Compression::Uncompressed => Ok(Self::None),
            Compression::RLE => Ok(Self::Rle),
            Compression::ZIP1 => Ok(Self::Zip1),
            Compression::ZIP16 => Ok(Self::Zip16),
            Compression::PIZ => Ok(Self::Piz),
            Compression::PXR24 => Ok(Self::Pxr24),
            Compression::B44 | Compression::B44A => Ok(Self::B44),
            Compression::DWAA(_) | Compression::DWAB(_) => Ok(Self::Dwaa),
            other => Err(ExrError::Decode(format!("unsupported compression {other:?}"))),
        }
    }
}

/// EXR block tiling layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExrLayout {
    Scanlines,
    Tiles(u32, u32),
}

/// Axis-aligned integer bounding box `[min_x..min_x+width, min_y..min_y+height)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExrBounds {
    pub min_x: i32,
    pub min_y: i32,
    pub width: u32,
    pub height: u32,
}

/// Lossless bit-exact sample vector per channel (`f16` stored as raw `u16` bits, `f32` as `u32` bits).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExrSamples {
    F16Bits(Vec<u16>),
    F32Bits(Vec<u32>),
    U32(Vec<u32>),
}

/// Named channel within an EXR layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExrChannel {
    pub name: String,
    pub samples: ExrSamples,
}

/// Single EXR layer carrying named channels, bounds, layout, and compression.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExrLayer {
    pub name: Option<String>,
    pub data_position: (i32, i32),
    pub width: u32,
    pub height: u32,
    pub compression: ExrCompression,
    pub layout: ExrLayout,
    pub channels: Vec<ExrChannel>,
}

/// Complete OpenEXR image preserving display window and layer hierarchy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExrImage {
    pub display_window: ExrBounds,
    pub layers: Vec<ExrLayer>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExrError {
    UnsupportedLossyCompression(ExrCompression),
    InvalidParameter(String),
    Decode(String),
    Encode(String),
    LimitsExceeded(String),
}

impl fmt::Display for ExrError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedLossyCompression(c) => {
                write!(f, "EXR refuses lossy compression {c:?}; use lossless only")
            }
            Self::InvalidParameter(msg) => write!(f, "EXR invalid parameter: {msg}"),
            Self::Decode(msg) => write!(f, "EXR decode error: {msg}"),
            Self::Encode(msg) => write!(f, "EXR encode error: {msg}"),
            Self::LimitsExceeded(msg) => write!(f, "EXR DecodeLimits exceeded: {msg}"),
        }
    }
}

impl std::error::Error for ExrError {}

/// Encodes `image` to OpenEXR bytes (refusing lossy compression or mismatched sample lengths).
pub fn encode_exr(image: &ExrImage) -> Result<Vec<u8>, ExrError> {
    if image.layers.is_empty() {
        return Err(ExrError::InvalidParameter("EXR requires at least 1 layer".into()));
    }
    let mut built_layers = SmallVec::<[Layer<AnyChannels<FlatSamples>>; 2]>::new();

    for layer in &image.layers {
        if layer.width == 0 || layer.height == 0 || layer.channels.is_empty() {
            return Err(ExrError::InvalidParameter(
                "EXR layer must have non-zero size and >= 1 channel".into(),
            ));
        }
        let compression = layer.compression.to_exr()?;
        let blocks = match layer.layout {
            ExrLayout::Scanlines => Blocks::ScanLines,
            ExrLayout::Tiles(tw, th) => {
                if tw == 0 || th == 0 {
                    return Err(ExrError::InvalidParameter("tile size must be > 0".into()));
                }
                Blocks::Tiles(Vec2(tw as usize, th as usize))
            }
        };
        let expected_len = (layer.width as usize) * (layer.height as usize);
        let mut ch_list = SmallVec::<[AnyChannel<FlatSamples>; 4]>::new();

        for ch in &layer.channels {
            let text_name = Text::new_or_none(&ch.name).ok_or_else(|| {
                ExrError::InvalidParameter(format!("invalid EXR channel name '{}'", ch.name))
            })?;
            let samples = match &ch.samples {
                ExrSamples::F16Bits(bits) => {
                    if bits.len() != expected_len {
                        return Err(ExrError::InvalidParameter(format!(
                            "channel '{}' sample len {} != {}",
                            ch.name,
                            bits.len(),
                            expected_len
                        )));
                    }
                    FlatSamples::F16(bits.iter().copied().map(f16::from_bits).collect())
                }
                ExrSamples::F32Bits(bits) => {
                    if bits.len() != expected_len {
                        return Err(ExrError::InvalidParameter(format!(
                            "channel '{}' sample len {} != {}",
                            ch.name,
                            bits.len(),
                            expected_len
                        )));
                    }
                    FlatSamples::F32(bits.iter().copied().map(f32::from_bits).collect())
                }
                ExrSamples::U32(vals) => {
                    if vals.len() != expected_len {
                        return Err(ExrError::InvalidParameter(format!(
                            "channel '{}' sample len {} != {}",
                            ch.name,
                            vals.len(),
                            expected_len
                        )));
                    }
                    FlatSamples::U32(vals.clone())
                }
            };
            ch_list.push(AnyChannel::new(text_name, samples));
        }

        let mut attrs = match &layer.name {
            Some(name) => {
                let t = Text::new_or_none(name).ok_or_else(|| {
                    ExrError::InvalidParameter(format!("invalid EXR layer name '{name}'"))
                })?;
                LayerAttributes::named(t)
            }
            None => LayerAttributes::default(),
        };
        attrs.layer_position = Vec2(layer.data_position.0, layer.data_position.1);

        built_layers.push(Layer::new(
            Vec2(layer.width as usize, layer.height as usize),
            attrs,
            Encoding {
                compression,
                blocks,
                line_order: LineOrder::Increasing,
            },
            AnyChannels::sort(ch_list),
        ));
    }

    let img_attrs = ImageAttributes::new(IntegerBounds::new(
        (image.display_window.min_x, image.display_window.min_y),
        (
            image.display_window.width as usize,
            image.display_window.height as usize,
        ),
    ));
    let exr_img = ExrCrateImage::from_layers(img_attrs, built_layers);

    let mut out = Cursor::new(Vec::new());
    exr_img
        .write()
        .to_buffered(&mut out)
        .map_err(|e| ExrError::Encode(e.to_string()))?;
    Ok(out.into_inner())
}

/// Inspects raw OpenEXR headers, offset tables, and windows before allocating pixel buffers.
fn preflight_exr(bytes: &[u8], limits: &DecodeLimits) -> Result<MetaData, ExrError> {
    if bytes.len() < 8 || bytes[0..4] != [0x76, 0x2f, 0x31, 0x01] {
        return Err(ExrError::Decode("invalid EXR magic number".into()));
    }
    let meta = MetaData::read_from_buffered(&mut Cursor::new(bytes), false)
        .map_err(|e| ExrError::Decode(e.to_string()))?;
    if meta.headers.is_empty() {
        return Err(ExrError::Decode("EXR contains no headers".into()));
    }

    for header in &meta.headers {
        let w = u32::try_from(header.layer_size.width())
            .map_err(|_| ExrError::LimitsExceeded("EXR width overflows u32".into()))?;
        let h = u32::try_from(header.layer_size.height())
            .map_err(|_| ExrError::LimitsExceeded("EXR height overflows u32".into()))?;
        let max_ch_bytes: usize = header
            .channels
            .list
            .iter()
            .map(|c| c.sample_type.bytes_per_sample())
            .sum();
        limits
            .check_dimensions(w, h, max_ch_bytes.max(1))
            .map_err(ExrError::LimitsExceeded)?;
    }

    // Verify chunk offset table bounds without relying only on delayed chunk decoding.
    // After headers terminate, offset tables hold u64 file offsets for each header's chunk_count.
    let total_chunks: usize = meta.headers.iter().map(|h| h.chunk_count).sum();
    let offset_table_bytes = total_chunks
        .checked_mul(8)
        .ok_or_else(|| ExrError::Decode("EXR chunk offset table size overflow".into()))?;
    if bytes.len() < 8 + offset_table_bytes {
        return Err(ExrError::Decode("EXR truncated chunk offset table".into()));
    }

    Ok(meta)
}

/// Decodes OpenEXR bytes preserving exact `f16`/`f32`/`u32` bit patterns, layers, and windows.
pub fn decode_exr(bytes: &[u8], limits: &DecodeLimits) -> Result<ExrImage, ExrError> {
    let meta = preflight_exr(bytes, limits)?;
    let _first_header = &meta.headers[0];
    let dw = _first_header.shared_attributes.display_window;
    let dw_w = u32::try_from(dw.size.width())
        .map_err(|_| ExrError::Decode("display window width overflows u32".into()))?;
    let dw_h = u32::try_from(dw.size.height())
        .map_err(|_| ExrError::Decode("display window height overflows u32".into()))?;

    let decoded = read()
        .no_deep_data()
        .largest_resolution_level()
        .all_channels()
        .all_layers()
        .all_attributes()
        .from_buffered(Cursor::new(bytes))
        .map_err(|e| ExrError::Decode(e.to_string()))?;

    let mut layers = Vec::with_capacity(decoded.layer_data.len());
    for layer in decoded.layer_data {
        let compression = ExrCompression::from_exr(layer.encoding.compression)?;
        let layout = match layer.encoding.blocks {
            Blocks::ScanLines => ExrLayout::Scanlines,
            Blocks::Tiles(v) => ExrLayout::Tiles(v.0 as u32, v.1 as u32),
        };
        let width = u32::try_from(layer.size.width())
            .map_err(|_| ExrError::Decode("layer width overflows u32".into()))?;
        let height = u32::try_from(layer.size.height())
            .map_err(|_| ExrError::Decode("layer height overflows u32".into()))?;

        let mut channels = Vec::with_capacity(layer.channel_data.list.len());
        for ch in layer.channel_data.list {
            let samples = match ch.sample_data {
                FlatSamples::F16(v) => ExrSamples::F16Bits(v.into_iter().map(f16::to_bits).collect()),
                FlatSamples::F32(v) => ExrSamples::F32Bits(v.into_iter().map(f32::to_bits).collect()),
                FlatSamples::U32(v) => ExrSamples::U32(v),
            };
            channels.push(ExrChannel {
                name: ch.name.to_string(),
                samples,
            });
        }
        layers.push(ExrLayer {
            name: layer.attributes.layer_name.map(|t| t.to_string()),
            data_position: (
                layer.attributes.layer_position.0,
                layer.attributes.layer_position.1,
            ),
            width,
            height,
            compression,
            layout,
            channels,
        });
    }

    Ok(ExrImage {
        display_window: ExrBounds {
            min_x: dw.position.0,
            min_y: dw.position.1,
            width: dw_w,
            height: dw_h,
        },
        layers,
    })
}
