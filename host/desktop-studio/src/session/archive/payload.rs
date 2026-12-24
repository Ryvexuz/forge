//! Replace encoded image tiles and the DAW binary with checked references.
//! Keep their surrounding canonical text verbatim, so metadata-only edits do
//! not shift the boundaries of any binary member.
use super::{BLOCK, KEY_BYTES, members, reference};
use crate::project_docs::{audio_daw, image_doc};
use std::{fmt::Write, path::Path};

const SONG: &str = "\"project_hex\":\"";

pub(super) fn pack(path: &Path, name: &str, text: &str) -> Result<Option<String>, String> {
    match name {
        image_doc::DOC_KEY => tiles(text, |payload, limit| {
            let bytes = image_doc::decode_base64_strict(payload, limit)?;
            let key = members::put(path, &bytes)?;
            Ok(format!("{} assets/{key}", bytes.len()))
        })
        .map(Some),
        audio_daw::DOC_KEY => song(text, |hex| {
            let mut keys = String::new();
            for block in hex.as_bytes().chunks(BLOCK * 2) {
                let binary = audio_daw::decode_hex(
                    std::str::from_utf8(block).map_err(|_| "invalid song text")?,
                )?;
                keys.push_str(&members::put(path, &binary)?);
            }
            let key = members::put(path, keys.as_bytes())?;
            Ok(format!("{} assets/{key}", hex.len() / 2))
        }),
        _ => Ok(None),
    }
}

pub(super) fn unpack(path: &Path, name: &str, descriptor: &str) -> Result<String, String> {
    match name {
        image_doc::DOC_KEY => tiles(descriptor, |entry, limit| {
            let (key, len) = reference(entry, limit)?;
            Ok(image_doc::encode_base64(&members::get(path, key, len)?))
        }),
        audio_daw::DOC_KEY => song(descriptor, |entry| {
            let (key, len) = reference(entry, audio_daw::ARCHIVE_BYTES / 2)?;
            let index = members::get(path, key, len.div_ceil(BLOCK) * KEY_BYTES)?;
            let mut hex = String::new();
            for part in index.as_chunks::<KEY_BYTES>().0 {
                let hash = std::str::from_utf8(part).map_err(|_| "invalid song block key")?;
                let block = members::get(path, hash, BLOCK.min(len - hex.len() / 2))?;
                hex.push_str(&foundation::sha256::bytes_to_hex(&block));
            }
            Ok(hex)
        })?
        .ok_or_else(|| "missing song data".into()),
        _ => Err("unknown packed document".into()),
    }
}

fn tiles(
    text: &str,
    mut convert: impl FnMut(&str, usize) -> Result<String, String>,
) -> Result<String, String> {
    let mut result = String::new();
    for line in text.split_inclusive('\n') {
        let limit = if line.starts_with("tile=") {
            image_doc::MAX_COMPRESSED_RGBA_TILE_BYTES
        } else if line.starts_with("mtile=") {
            image_doc::MAX_COMPRESSED_MASK_TILE_BYTES
        } else {
            result.push_str(line);
            continue;
        };
        let (header, payload) = line
            .strip_suffix('\n')
            .and_then(|s| s.split_once(' '))
            .ok_or("invalid tile line")?;
        let payload = convert(payload, limit)?;
        writeln!(result, "{header} {payload}").unwrap();
        if result.len() > image_doc::ARCHIVE_BYTES {
            return Err("oversized image document".into());
        }
    }
    Ok(result)
}

fn song(
    text: &str,
    convert: impl FnOnce(&str) -> Result<String, String>,
) -> Result<Option<String>, String> {
    let Some((head, tail)) = text.split_once(SONG) else {
        return Ok(None);
    };
    let (body, rest) = tail.split_once('"').ok_or("invalid DAW project field")?;
    if body.is_empty() || rest.contains(SONG) {
        return Err("empty or duplicate DAW project field".into());
    }
    let mut out = String::from(head);
    out.push_str(SONG);
    out.push_str(&convert(body)?);
    out.push('"');
    out.push_str(rest);
    Ok(Some(out))
}
