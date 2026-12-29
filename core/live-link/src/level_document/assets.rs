//! The asset table: which files a level uses, and proof that they are the right ones.

use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use asset_db::catalog::{check_path, gltf_json, resolve_uri};
use foundation::file_bytes::FileBytes;
use foundation::json::JsonValue;
use foundation::native::resolve_under_root;
use foundation::sha256::{sha256_hex, sha256_reader};

use super::LevelDocument;
use super::validate::is_identifier;
use crate::level::LevelError;

const MIB: u64 = 1024 * 1024;
/// Every file of one level together.
const MAX_TOTAL_BYTES: u64 = 16 * 1024 * MIB;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum AssetKind {
    Model,
    Texture,
    Sound,
    /// A JSON sound bank: events, containers, parameters, music and snapshots.
    SoundBank,
    Script,
    /// An animation graph: how a figure goes from one movement to another.
    Animation,
    /// A particle effect, such as fire or smoke.
    Effect,
    /// A mark on things, such as a bullet hole or a poster.
    Decal,
    /// What a surface looks like, made of connected nodes, or another one with values of its own.
    Material,
    /// What a character does and when.
    Mind,
    /// A cutscene: who moves how, with sounds, cameras and lines.
    Sequence,
    /// A menu or display that scripts open.
    Screen,
    /// Which colour takes the place of which in the finished picture, as colour programs write it.
    ColorTable,
    /// A TrueType or OpenType font for texts in the game.
    Font,
    /// Large ground: tiles of heights and what covers them. See [`crate::land`].
    Ground,
    /// Files that only other assets read, such as the buffers of a `.gltf`.
    Data,
}

impl AssetKind {
    pub const ALL: [Self; 16] = [
        Self::Model,
        Self::Texture,
        Self::Sound,
        Self::SoundBank,
        Self::Script,
        Self::Animation,
        Self::Effect,
        Self::Decal,
        Self::Material,
        Self::Mind,
        Self::Sequence,
        Self::Screen,
        Self::ColorTable,
        Self::Font,
        Self::Ground,
        Self::Data,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Model => "model",
            Self::Texture => "texture",
            Self::Sound => "sound",
            Self::SoundBank => "sound-bank",
            Self::Script => "script",
            Self::Animation => "animation",
            Self::Effect => "effect",
            Self::Decal => "decal",
            Self::Material => "material",
            Self::Mind => "mind",
            Self::Sequence => "sequence",
            Self::Screen => "screen",
            Self::ColorTable => "color-table",
            Self::Font => "font",
            Self::Ground => "ground",
            Self::Data => "data",
        }
    }

    pub const fn extensions(self) -> &'static [&'static str] {
        match self {
            Self::Model => &["glb", "gltf"],
            // The last one only for the sky, which can be brighter than white.
            Self::Texture => &["png", "jpg", "jpeg", "ktx2", "hdr"],
            Self::Sound => &["wav", "ogg", "flac", "mp3"],
            Self::SoundBank => &["bsbank"],
            Self::Script => &["luau"],
            Self::Animation => &["bsanim"],
            Self::Effect => &["bsfx"],
            Self::Decal => &["bsdecal"],
            Self::Material => &["bsmat"],
            Self::Mind => &["bsmind"],
            Self::Sequence => &["bsseq"],
            Self::Screen => &["bsui"],
            Self::ColorTable => &["cube"],
            Self::Font => &["ttf", "otf"],
            Self::Ground => &["land"],
            Self::Data => &["bin"],
        }
    }

    pub const fn max_bytes(self) -> u64 {
        match self {
            Self::Model | Self::Data => 1024 * MIB,
            Self::Texture | Self::Sound => 256 * MIB,
            Self::Script | Self::Effect | Self::Decal | Self::Mind | Self::Screen => MIB,
            Self::Material => 4 * MIB,
            Self::SoundBank | Self::Animation | Self::Sequence | Self::ColorTable => 16 * MIB,
            // Fonts for Chinese and Japanese are the largest.
            Self::Font => 64 * MIB,
            // 32 by 32 km with a point for every metre has about half of it.
            Self::Ground => 4096 * MIB,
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
                "{} bytes is too large, {} files may have {}",
                self.bytes,
                self.kind.as_str(),
                self.kind.max_bytes()
            ));
        }
        Ok(())
    }

    /// A file of the project that nobody has read yet, without its hash. Refuses what a level cannot
    /// have.
    fn unread(root: &Path, kind: AssetKind, path: &str) -> Result<(Self, File), LevelError> {
        let mut asset = Self {
            kind,
            path: path.to_owned(),
            sha256: "0".repeat(64),
            bytes: 0,
        };
        asset.check().map_err(refuse)?;
        let (file, len) = open(root, path)?;
        asset.bytes = len;
        asset.check().map_err(refuse)?;
        Ok((asset, file))
    }

    /// Measures and hashes a file of the project, for an editor that adds it to the table.
    pub fn from_file(root: &Path, kind: AssetKind, path: &str) -> Result<Self, LevelError> {
        let (mut asset, mut file) = Self::unread(root, kind, path)?;
        let len = asset.bytes;
        let (read, sha256) = sha256_reader(&mut (&mut file).take(len + 1))
            .map_err(|e| LevelError::Io(format!("{path}: {e}")))?;
        if read != len {
            return Err(refuse(format!("`{path}` changed while it was being read")));
        }
        asset.sha256 = sha256;
        Ok(asset)
    }

    /// What is in a file of the project now, for an editor that looks for what it names. Whoever puts
    /// it into the table needs [`Self::from_file`].
    pub fn contents(root: &Path, kind: AssetKind, path: &str) -> Result<Vec<u8>, LevelError> {
        let (Self { bytes: len, .. }, file) = Self::unread(root, kind, path)?;
        let mut data = Vec::with_capacity(len as usize);
        file.take(len + 1)
            .read_to_end(&mut data)
            .map_err(|e| LevelError::Io(format!("{path}: {e}")))?;
        if data.len() as u64 != len {
            return Err(refuse(format!("`{path}` changed while it was being read")));
        }
        Ok(data)
    }

    /// The same as [`Self::read`] for somebody who may need the file again later: where it is, and what
    /// is in it.
    pub fn hold(&self, root: &Path) -> Result<(FileBytes, Arc<Vec<u8>>), LevelError> {
        self.check().map_err(refuse)?;
        let (_, len) = open(root, &self.path)?;
        self.check_size(len)?;
        let full = resolve_under_root(root, "asset table", &self.path);
        let full = full.map_err(|e| refuse(e.to_string()))?;
        let (file, data) = FileBytes::open(&full, self.bytes)
            .map_err(|e| LevelError::Io(format!("{}: {e}", self.path)))?;
        self.check_size(data.len() as u64)?;
        self.check_hash(&sha256_hex(&data))?;
        Ok((file, data))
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

    /// Refuses a file unless size and hash match the table, without having all of it in memory.
    /// Returns where it is.
    pub fn verify(&self, root: &Path) -> Result<PathBuf, LevelError> {
        self.check().map_err(refuse)?;
        let (file, len) = open(root, &self.path)?;
        self.check_size(len)?;
        let (read, sha256) = sha256_reader(&mut file.take(self.bytes + 1))
            .map_err(|e| LevelError::Io(format!("{}: {e}", self.path)))?;
        self.check_size(read)?;
        self.check_hash(&sha256)?;
        resolve_under_root(root, "asset table", &self.path).map_err(|e| refuse(e.to_string()))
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
        asset.verify(root).map(drop)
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
