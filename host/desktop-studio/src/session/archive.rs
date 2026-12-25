//! An opt-in root names immutable, sibling assets. The root goes through
//! the same staged, revision-checked publication as legacy sessions.
use foundation::path::Canonical as _;
mod payload;
mod publish;
use super::{
    MAX_DOCS, MAX_DOCS_BYTES, MAX_PROJECT_BYTES, StudioSessionData, members, storage,
    valid_doc_name,
};
use foundation::sha256::sha256_hex;
use std::{
    collections::BTreeMap,
    fmt::Write,
    path::{Path, PathBuf},
};

// Version 1 splits large documents on byte boundaries. Each index is a
// sequence of fixed-width SHA-256 keys, authenticated like every other member.
const BLOCK: usize = 128 * 1024;
const KEY_BYTES: usize = 64;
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
        if let Some(index) = payload::pack(path, name, text)? {
            if index.len() > MAX_DOCS_BYTES {
                return Err("oversized project descriptor".into());
            }
            let key = members::put(path, index.as_bytes())?;
            writeln!(root, "packed={name} {} assets/{key}", index.len()).unwrap();
        } else if text.len() <= BLOCK {
            let key = members::put(path, text.as_bytes())?;
            writeln!(root, "doc={name} {} assets/{key}", text.len()).unwrap();
        } else {
            let mut index = String::new();
            for chunk in text.as_bytes().chunks(BLOCK) {
                index.push_str(&members::put(path, chunk)?);
            }
            let key = members::put(path, index.as_bytes())?;
            writeln!(root, "blocks={name} {} assets/{key}", text.len()).unwrap();
        }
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
        let blocked = line.starts_with("blocks=");
        let packed = line.starts_with("packed=");
        let (name, value) = line
            .strip_prefix(if packed {
                "packed="
            } else if blocked {
                "blocks="
            } else {
                "doc="
            })
            .and_then(|s| s.split_once(' '))
            .ok_or("invalid document entry")?;
        if !valid_doc_name(name)
            || refs.len() >= MAX_DOCS
            || refs.last_key_value().is_some_and(|(&last, _)| last >= name)
        {
            return Err("invalid, duplicate or unordered project document".into());
        }
        let entry = reference(
            value,
            if packed {
                MAX_DOCS_BYTES
            } else {
                document_limit(name)
            },
        )?;
        if !packed && blocked != (entry.1 > BLOCK) {
            return Err("noncanonical project document layout".into());
        }
        refs.insert(name, (entry, packed));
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
    for (name, ((key, len), packed)) in refs {
        let text = if packed {
            payload::unpack(path, name, &read((key, len))?)?
        } else if len <= BLOCK {
            read((key, len))?
        } else {
            let index = members::get(path, key, len.div_ceil(BLOCK) * KEY_BYTES)?;
            let mut bytes = Vec::new();
            bytes
                .try_reserve_exact(len)
                .map_err(|e| format!("project document {name}: {e}"))?;
            for part in index.as_chunks::<KEY_BYTES>().0 {
                let hash = std::str::from_utf8(part).map_err(|_| "invalid block key")?;
                let chunk = members::get(path, hash, BLOCK.min(len - bytes.len()))?;
                bytes.extend_from_slice(&chunk);
            }
            String::from_utf8(bytes).map_err(|_| "invalid document encoding")?
        };
        check_document(name, text.len())?;
        data.studio_docs.insert(name.to_owned(), text);
    }
    data.project_origin = true;
    data.separate_members = true;
    Ok(data)
}

/// Create an independent, movable snapshot containing only referenced assets
/// and linked sources. The original remains the active project. Never merge
/// into an existing folder.
pub fn export_portable_project(source: &Path, destination: &Path) -> Result<PathBuf, String> {
    use crate::background_actions::StagingDir;
    if !selected(source) {
        return Err("Save As .bsproject before portable export".into());
    }
    let (mut data, source, _) = storage::Projects::open(source)?;
    crate::project_docs::portable::validate(&data)?;
    let name = source.file_name().ok_or("missing project file name")?;
    let leaf = destination
        .file_name()
        .ok_or("missing destination folder name")?;
    let parent = destination
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let parent = parent
        .canonical()
        .map_err(|e| format!("resolve portable export parent: {e}"))?;
    let target = parent.join(leaf);
    if !target
        .symlink_metadata()
        .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
    {
        return Err(format!(
            "choose a new portable folder: {}",
            target.display()
        ));
    }
    let stage = StagingDir::path_beside(&target, "portable");
    let guard = StagingDir::create(stage.clone())?;
    guard.check_owner()?;
    // Needs an empty folder, so it runs before the project file is written.
    crate::project_docs::portable::export(&mut data, &source, &stage)?;
    let file = stage.join(name);
    storage::publish(&file, &data, storage::Target::Create)?;
    crate::project_docs::validate_embedded(data)?;
    guard.check_owner()?;
    publish::exclusive(&stage, &target).map_err(|e| format!("publish portable folder: {e}"))?;
    guard.preserve();
    storage::sync_folder(&parent);
    Ok(destination.join(name))
}
