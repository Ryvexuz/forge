//! The asset table: which files a level uses, and proof that they are the right ones.

use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

use foundation::json::{JsonOptions, JsonValue, parse_json_with_options};
use foundation::native::{resolve_under_root, validate_relative_path};
use foundation::sha256::{sha256_hex, sha256_reader};

use super::LevelDocument;
use super::validate::is_identifier;
use crate::level::LevelError;

const MIB: u64 = 1024 * 1024;
/// Every file of one level together.
const MAX_TOTAL_BYTES: u64 = 16 * 1024 * MIB;
const MAX_GLTF_JSON_BYTES: u64 = 64 * MIB;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum AssetKind {
    Model,
    Texture,
    Sound,
    Script,
    /// Files that only other assets read, such as the buffers of a `.gltf`.
    Data,
}

impl AssetKind {
    pub const ALL: [Self; 5] = [
        Self::Model,
        Self::Texture,
        Self::Sound,
        Self::Script,
        Self::Data,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Model => "model",
            Self::Texture => "texture",
            Self::Sound => "sound",
            Self::Script => "script",
            Self::Data => "data",
        }
    }

    pub const fn extensions(self) -> &'static [&'static str] {
        match self {
            Self::Model => &["glb", "gltf"],
            Self::Texture => &["png", "jpg", "jpeg"],
            Self::Sound => &["wav", "ogg", "flac", "mp3"],
            Self::Script => &["luau"],
            Self::Data => &["bin"],
        }
    }

    pub const fn max_bytes(self) -> u64 {
        match self {
            Self::Model | Self::Data => 1024 * MIB,
            Self::Texture | Self::Sound => 256 * MIB,
            Self::Script => MIB,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asset {
    pub kind: AssetKind,
    /// Relative to the project folder, with `/` between folders.
    pub path: String,
    /// Lowercase hexadecimal.
    pub sha256: String,
    pub bytes: u64,
}

fn refuse(message: String) -> LevelError {
    LevelError::Asset(message)
}

/// Accepts only paths that mean the same file on Linux, Windows and macOS.
fn check_path(path: &str) -> Result<(), String> {
    let clean = validate_relative_path("asset table", path).map_err(|e| e.to_string())?;
    let parts: Vec<_> = clean.iter().filter_map(|part| part.to_str()).collect();
    if parts.join("/") != path {
        return Err(format!(
            "path `{path}` must be written `{}`",
            parts.join("/")
        ));
    }
    if path.len() > 200 {
        return Err(format!("path `{path}` is longer than 200 bytes"));
    }
    for part in parts {
        if part.contains(['<', '>', ':', '"', '|', '?', '*']) || part.contains(char::is_control) {
            return Err(format!(
                "path `{path}` has a character Windows does not allow"
            ));
        }
        if part.ends_with(['.', ' ']) || part.starts_with(' ') {
            return Err(format!(
                "path `{path}` has a name that starts or ends with a space or dot"
            ));
        }
        let stem = part.split('.').next().unwrap_or(part).to_ascii_lowercase();
        let numbered = ["com", "lpt"].iter().any(|device| {
            stem.strip_prefix(device)
                .is_some_and(|n| n.len() == 1 && n.as_bytes()[0].is_ascii_digit())
        });
        if numbered || matches!(stem.as_str(), "con" | "prn" | "aux" | "nul") {
            return Err(format!(
                "path `{path}` uses the reserved Windows name `{part}`"
            ));
        }
    }
    Ok(())
}

impl Asset {
    fn check(&self) -> Result<(), String> {
        check_path(&self.path)?;
        let extension = self.path.rsplit_once('.').map_or("", |(_, ext)| ext);
        let allowed = self.kind.extensions();
        if !allowed.contains(&extension) {
            return Err(format!(
                "`{}` is not a {} file (expected .{})",
                self.path,
                self.kind.as_str(),
                allowed.join(", .")
            ));
        }
        if self.sha256.len() != 64
            || !self
                .sha256
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        {
            return Err("sha256 must be 64 lowercase hexadecimal digits".to_owned());
        }
        if self.bytes > self.kind.max_bytes() {
            return Err(format!(
                "{} bytes is too large, a {} may have {}",
                self.bytes,
                self.kind.as_str(),
                self.kind.max_bytes()
            ));
        }
        Ok(())
    }

    /// Measures and hashes a file of the project, for an editor that adds it to the table.
    pub fn from_file(root: &Path, kind: AssetKind, path: &str) -> Result<Self, LevelError> {
        let mut asset = Self {
            kind,
            path: path.to_owned(),
            sha256: "0".repeat(64),
            bytes: 0,
        };
        asset.check().map_err(refuse)?;
        let (mut file, len) = open(root, path)?;
        asset.bytes = len;
        asset.check().map_err(refuse)?;
        let (read, sha256) = sha256_reader(&mut (&mut file).take(len + 1))
            .map_err(|e| LevelError::Io(format!("{path}: {e}")))?;
        if read != len {
            return Err(refuse(format!("`{path}` changed while it was being read")));
        }
        asset.sha256 = sha256;
        Ok(asset)
    }

    /// Reads the whole file and refuses it unless size and hash match the table.
    pub fn read(&self, root: &Path) -> Result<Vec<u8>, LevelError> {
        self.check().map_err(refuse)?;
        let (file, len) = open(root, &self.path)?;
        self.check_size(len)?;
        let mut data = Vec::new();
        file.take(self.bytes + 1)
            .read_to_end(&mut data)
            .map_err(|e| LevelError::Io(format!("{}: {e}", self.path)))?;
        self.check_size(data.len() as u64)?;
        self.check_hash(&sha256_hex(&data))?;
        Ok(data)
    }

    fn check_size(&self, found: u64) -> Result<(), LevelError> {
        if found == self.bytes {
            return Ok(());
        }
        Err(refuse(format!(
            "`{}` has {found} bytes, the level expects {}",
            self.path, self.bytes
        )))
    }

    fn check_hash(&self, found: &str) -> Result<(), LevelError> {
        if found == self.sha256 {
            return Ok(());
        }
        Err(refuse(format!(
            "`{}` has changed: its SHA-256 is {found}, the level expects {}",
            self.path, self.sha256
        )))
    }
}

/// Opens a regular file inside `root`. A link may lead to another place in the folder but not out
/// of it. If one is swapped in between the check and the opening, the hash still has to match.
fn open(root: &Path, path: &str) -> Result<(File, u64), LevelError> {
    let full = resolve_under_root(root, "asset table", path).map_err(|e| refuse(e.to_string()))?;
    let io = |e: std::io::Error| LevelError::Io(format!("{path}: {e}"));
    // Checked before opening, because opening a pipe would wait forever.
    if !fs::metadata(&full).map_err(io)?.is_file() {
        return Err(refuse(format!("`{path}` is not a regular file")));
    }
    let file = File::open(&full).map_err(io)?;
    let len = file.metadata().map_err(io)?.len();
    Ok((file, len))
}

/// Reads a file that must not be larger than `max`, without trusting its reported size.
pub(super) fn read_limited(path: &Path, max: u64) -> Result<Vec<u8>, LevelError> {
    let io = |e: std::io::Error| LevelError::Io(format!("{}: {e}", path.display()));
    let mut data = Vec::new();
    File::open(path)
        .and_then(|file| file.take(max + 1).read_to_end(&mut data))
        .map_err(io)?;
    if data.len() as u64 > max {
        return Err(LevelError::LimitExceeded(format!(
            "{} is larger than {max} bytes",
            path.display()
        )));
    }
    Ok(data)
}

impl LevelDocument {
    pub(super) fn check_asset_table(&self) -> Result<(), LevelError> {
        let mut total = 0_u64;
        let mut paths = std::collections::BTreeMap::new();
        for (name, asset) in &self.assets {
            if !is_identifier(name) {
                return Err(LevelError::InvalidName(format!(
                    "asset name `{}`",
                    name.escape_debug()
                )));
            }
            asset
                .check()
                .map_err(|reason| refuse(format!("`{name}`: {reason}")))?;
            total = total.saturating_add(asset.bytes);
            if let Some(other) = paths.insert(asset.path.to_lowercase(), name) {
                return Err(refuse(format!(
                    "`{other}` and `{name}` name the same file `{}`",
                    asset.path
                )));
            }
        }
        if total > MAX_TOTAL_BYTES {
            return Err(LevelError::LimitExceeded(format!(
                "the assets have {total} bytes together, at most {MAX_TOTAL_BYTES} are allowed"
            )));
        }
        Ok(())
    }

    /// Reads one asset of the project folder `root`, checked against the table.
    pub fn read_asset(&self, root: &Path, name: &str) -> Result<Vec<u8>, LevelError> {
        self.assets
            .get(name)
            .ok_or_else(|| refuse(format!("there is no asset `{name}`")))?
            .read(root)
    }

    /// Checks every file of the table and returns everything that is wrong, not just the first
    /// problem. A model that points at other files must have those in the table as well.
    pub fn verify_assets(&self, root: &Path) -> Vec<LevelError> {
        let mut problems = Vec::new();
        for (name, asset) in &self.assets {
            if let Err(problem) = self.verify_asset(root, asset) {
                problems.push(match problem {
                    LevelError::Asset(reason) => refuse(format!("`{name}`: {reason}")),
                    LevelError::Io(reason) => LevelError::Io(format!("asset `{name}`: {reason}")),
                    other => other,
                });
            }
        }
        problems
    }

    fn verify_asset(&self, root: &Path, asset: &Asset) -> Result<(), LevelError> {
        if asset.kind == AssetKind::Model {
            let data = asset.read(root)?;
            return self.check_model_files(asset, &data).map_err(refuse);
        }
        asset.check().map_err(refuse)?;
        let (file, len) = open(root, &asset.path)?;
        asset.check_size(len)?;
        let (read, sha256) = sha256_reader(&mut file.take(asset.bytes + 1))
            .map_err(|e| LevelError::Io(format!("{}: {e}", asset.path)))?;
        asset.check_size(read)?;
        asset.check_hash(&sha256)
    }

    fn check_model_files(&self, asset: &Asset, data: &[u8]) -> Result<(), String> {
        let json = gltf_json(&asset.path, data)?;
        let folder = asset.path.rsplit_once('/').map_or("", |(folder, _)| folder);
        for list in ["buffers", "images"] {
            for entry in json.get(list).and_then(JsonValue::as_array).unwrap_or(&[]) {
                let Some(uri) = entry.get("uri").and_then(JsonValue::as_str) else {
                    continue;
                };
                if uri.starts_with("data:") {
                    continue;
                }
                let path = resolve_uri(folder, uri)
                    .ok_or_else(|| format!("the model points outside the project: `{uri}`"))?;
                if !self.assets.values().any(|other| other.path == path) {
                    return Err(format!("the model needs `{path}`, which is not listed"));
                }
            }
        }
        Ok(())
    }
}

/// The JSON part of a `.gltf` or `.glb` file.
fn gltf_json(path: &str, data: &[u8]) -> Result<JsonValue, String> {
    let word = |at: usize| {
        data.get(at..at + 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    };
    let json = if path.ends_with(".glb") {
        let json_len = word(12).unwrap_or(0) as usize;
        let is_glb = data.starts_with(b"glTF")
            && word(4) == Some(2)
            && word(8).is_some_and(|len| len as usize == data.len())
            && data.get(16..20) == Some(b"JSON");
        data.get(20..20_usize.saturating_add(json_len))
            .filter(|_| is_glb)
            .ok_or("not a glTF 2 binary file")?
    } else {
        data
    };
    let options = JsonOptions::strict(
        MAX_GLTF_JSON_BYTES as usize,
        foundation::json::MAX_JSON_DEPTH,
    );
    let text = std::str::from_utf8(json).map_err(|_| "the glTF JSON is not UTF-8")?;
    parse_json_with_options(text.trim_end_matches('\0'), options)
        .map_err(|e| format!("the glTF JSON is broken: {e}"))
}

/// The project path a glTF `uri` means, or `None` if it leaves the project.
fn resolve_uri(folder: &str, uri: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(uri.len());
    let mut rest = uri.as_bytes();
    while let [first, tail @ ..] = rest {
        rest = tail;
        if *first == b'%' {
            let digits = std::str::from_utf8(tail.get(..2)?).ok()?;
            bytes.push(u8::from_str_radix(digits, 16).ok()?);
            rest = &tail[2..];
        } else {
            bytes.push(*first);
        }
    }
    let decoded = String::from_utf8(bytes).ok()?;
    if decoded.starts_with('/') || decoded.contains([':', '\\']) {
        return None;
    }
    let mut parts: Vec<&str> = folder.split('/').filter(|part| !part.is_empty()).collect();
    for part in decoded.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            name => parts.push(name),
        }
    }
    Some(parts.join("/"))
}
