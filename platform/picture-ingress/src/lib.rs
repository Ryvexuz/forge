//! Owned PNG, JPEG and BMP decoding.
//!
//! This crate is the first-party replacement for the `image` crate on the
//! model-import, project-screen and render ingress paths. The `image` crate
//! stays a dev-dependency for differential tests.

mod bmp;
mod error;
mod exif;
mod inflate;
mod jpeg;
mod limits;
mod picture;
mod png;

pub use error::Error;
pub use limits::Limits;
pub use picture::{Color, Depth, Picture, apply_orientation};

/// Formats this crate reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Png,
    Jpeg,
    Bmp,
    Tga,
}

/// Guess a format from magic bytes. TGA has no reliable magic and is left to the caller.
#[must_use]
pub fn guess_format(bytes: &[u8]) -> Option<Format> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some(Format::Png)
    } else if bytes.starts_with(&[0xff, 0xd8]) {
        Some(Format::Jpeg)
    } else if bytes.starts_with(b"BM") {
        Some(Format::Bmp)
    } else {
        None
    }
}

/// Format from a file name ending.
#[must_use]
pub fn format_from_path(path: &std::path::Path) -> Option<Format> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "png" => Some(Format::Png),
        "jpg" | "jpeg" => Some(Format::Jpeg),
        "bmp" => Some(Format::Bmp),
        "tga" => Some(Format::Tga),
        _ => None,
    }
}

/// Decode PNG, JPEG or BMP. EXIF orientation is applied when `apply_exif` is true.
pub fn decode(bytes: &[u8], limits: &Limits, apply_exif: bool) -> Result<Picture, Error> {
    let format = guess_format(bytes).ok_or(Error::UnknownFormat)?;
    decode_format(bytes, format, limits, apply_exif)
}

/// Decode with a known format.
pub fn decode_format(
    bytes: &[u8],
    format: Format,
    limits: &Limits,
    apply_exif: bool,
) -> Result<Picture, Error> {
    let (mut picture, orientation) = match format {
        Format::Png => png::decode(bytes, limits)?,
        Format::Jpeg => jpeg::decode(bytes, limits)?,
        Format::Bmp => (bmp::decode(bytes, limits)?, None),
        Format::Tga => {
            return Err(Error::Unsupported(
                "TGA is still read by the image crate".into(),
            ));
        }
    };
    if apply_exif {
        if let Some(o) = orientation {
            apply_orientation(&mut picture, o)?;
        }
    }
    Ok(picture)
}

/// Decode and expand to 8-bit RGBA.
pub fn decode_rgba8(
    bytes: &[u8],
    limits: &Limits,
    apply_exif: bool,
) -> Result<(u32, u32, Vec<u8>), Error> {
    let picture = decode(bytes, limits, apply_exif)?;
    Ok((picture.width, picture.height, picture.to_rgba8()))
}
