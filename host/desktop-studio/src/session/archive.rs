//! An opt-in root names immutable, sibling assets. The root goes through
//! the same staged, revision-checked publication as legacy sessions.
use super::{
    MAX_DOCS, MAX_DOCS_BYTES, MAX_PROJECT_BYTES, StudioSessionData, members, storage,
    valid_doc_name,
};
use foundation::sha256::sha256_hex;
use std::{
    collections::BTreeMap,
    fmt::Write,
    fs,
    path::{Path, PathBuf},
};

const HEADER: &str = "BSPROJECT 1\n";

pub(crate) fn selected(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("bsproject"))
}

fn document_limit(name: &str) -> usize {
    use crate::project_docs::{audio_daw, image_doc};
    match name {
        audio_daw::DOC_KEY => audio_daw::ARCHIVE_BYTES,
        image_doc::DOC_KEY => image_doc::ARCHIVE_BYTES,
        _ => MAX_DOCS_BYTES,
    }
}

pub(crate) fn check_document(name: &str, len: usize) -> Result<(), String> {
    if !valid_doc_name(name) || len > document_limit(name) {
        return Err(format!("invalid or oversized project document {name}"));
    }
    Ok(())
}

pub(super) fn encode(path: &Path, data: &StudioSessionData) -> Result<String, String> {
    let core = data.core_text();
    if core.len() > MAX_PROJECT_BYTES || data.studio_docs.len() > MAX_DOCS {
        return Err("project metadata exceeds session capacity".into());
    }
    let mut root = HEADER.to_owned();
    let key = members::put(path, core.as_bytes())?;
    writeln!(root, "core={} assets/{key}", core.len()).unwrap();
    for (name, text) in data.studio_docs() {
        check_document(name, text.len())?;
        let key = members::put(path, text.as_bytes())?;
        writeln!(root, "doc={name} {} assets/{key}", text.len()).unwrap();
    }
    let checksum = sha256_hex(root.as_bytes());
    writeln!(root, "project_sha256={checksum}").unwrap();
    Ok(root)
}

fn reference(line: &str, max: usize) -> Result<(&str, usize), String> {
    let (size, key) = line
        .split_once(" assets/")
        .ok_or("invalid asset reference")?;
    let len = size.parse::<usize>().map_err(|_| "invalid asset length")?;
    if len > max
        || size != len.to_string()
        || key.len() != 64
        || !key
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
    {
        return Err("invalid asset length or SHA-256 key".into());
    }
    Ok((key, len))
}

pub(super) fn decode(path: &Path, root: &str) -> Result<StudioSessionData, String> {
    let (body, trailer) = root
        .rsplit_once("project_sha256=")
        .ok_or("missing project checksum")?;
    if trailer.strip_suffix('\n') != Some(sha256_hex(body.as_bytes()).as_str())
        || body.contains('\r')
        || !body.ends_with('\n')
    {
        return Err("invalid project checksum or framing".into());
    }
    let mut lines = body
        .strip_prefix(HEADER)
        .ok_or("unsupported BSPROJECT version")?
        .lines();
    let core = reference(
        lines
            .next()
            .and_then(|l| l.strip_prefix("core="))
            .ok_or("missing project settings")?,
        MAX_PROJECT_BYTES,
    )?;
    let mut refs = BTreeMap::new();
    for line in lines {
        let (name, value) = line
            .strip_prefix("doc=")
            .and_then(|s| s.split_once(' '))
            .ok_or("invalid document entry")?;
        if !valid_doc_name(name)
            || refs.len() >= MAX_DOCS
            || refs.last_key_value().is_some_and(|(&last, _)| last >= name)
        {
            return Err("invalid, duplicate or unordered project document".into());
        }
        refs.insert(name, reference(value, document_limit(name))?);
    }
    let read = |(key, len)| {
        String::from_utf8(members::get(path, key, len)?)
            .map_err(|_| "invalid document encoding".to_string())
    };
    let core = read(core)?;
    if core.starts_with(super::DOCS_HEADER) {
        return Err("nested document envelope".into());
    }
    let mut data =
        StudioSessionData::from_text_in(&core, path.parent().ok_or("missing project folder")?)?;
    if data.core_text() != core {
        return Err("noncanonical project settings".into());
    }
    for (name, entry) in refs {
        data.studio_docs.insert(name.to_owned(), read(entry)?);
    }
    data.project_origin = true;
    data.separate_members = true;
    Ok(data)
}

/// Create an independent, movable snapshot containing only referenced assets.
/// The original remains the active project. Never merge into an existing folder.
pub fn export_portable_project(source: &Path, destination: &Path) -> Result<PathBuf, String> {
    if !selected(source) {
        return Err("Save As .bsproject before portable export".into());
    }
    let (data, source, _) = storage::Projects::open(source)?;
    crate::project_docs::validate_embedded(data.clone())?;
    let name = source.file_name().ok_or("missing project file name")?;
    let target = destination.join(name);
    fs::create_dir(destination).map_err(|e| format!("create new portable folder: {e}"))?;
    let result = storage::publish(&target, &data, storage::Target::Create);
    if let Err(err) = result {
        // Never recursively delete a folder someone else can write into.
        let _ = fs::remove_dir(destination.join("assets"));
        let _ = fs::remove_dir(destination);
        return Err(err);
    }
    Ok(target)
}
