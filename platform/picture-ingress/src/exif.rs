//! Minimal EXIF orientation reader for JPEG APP1 and PNG eXIf.

use crate::error::{Error, malformed};

/// Reads orientation 1..=8 from an EXIF payload that starts with `Exif\0\0` or a raw TIFF header.
pub fn orientation_from_exif(payload: &[u8]) -> Result<Option<u16>, Error> {
    let tiff = if payload.starts_with(b"Exif\0\0") {
        &payload[6..]
    } else {
        payload
    };
    if tiff.len() < 8 {
        return Ok(None);
    }
    let le = match &tiff[0..2] {
        b"II" => true,
        b"MM" => false,
        _ => return Ok(None),
    };
    let u16_at = |at: usize| -> Result<u16, Error> {
        let b = tiff
            .get(at..at + 2)
            .ok_or_else(|| malformed("EXIF truncated"))?;
        Ok(if le {
            u16::from_le_bytes([b[0], b[1]])
        } else {
            u16::from_be_bytes([b[0], b[1]])
        })
    };
    let u32_at = |at: usize| -> Result<u32, Error> {
        let b = tiff
            .get(at..at + 4)
            .ok_or_else(|| malformed("EXIF truncated"))?;
        Ok(if le {
            u32::from_le_bytes([b[0], b[1], b[2], b[3]])
        } else {
            u32::from_be_bytes([b[0], b[1], b[2], b[3]])
        })
    };
    if u16_at(2)? != 42 {
        return Ok(None);
    }
    let ifd = u32_at(4)? as usize;
    let count = u16_at(ifd)? as usize;
    for i in 0..count {
        let entry = ifd + 2 + i * 12;
        let tag = u16_at(entry)?;
        if tag == 0x0112 {
            let value = u16_at(entry + 8)?;
            if (1..=8).contains(&value) {
                return Ok(Some(value));
            }
            return Ok(None);
        }
    }
    Ok(None)
}
