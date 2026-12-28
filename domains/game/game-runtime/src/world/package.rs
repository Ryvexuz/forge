//! A game as a folder that runs anywhere: levels, exactly the assets they list, the player and a
//! launcher. `export_manifest.json` lists every file with its size and hash.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use foundation::json::{JsonOptions, JsonValue, parse_json_with_options, to_json_pretty};
use foundation::sha256::{sha256_hex, sha256_reader};

use super::input::INPUT_FILE;
use super::languages::{WORDS_ENDING, WORDS_FOLDER};
use super::net::{NETWORK_FILE, NetSettings};
use super::project::Project;
use super::saves::file_name;
use crate::manifest::{
    GAME_EXE_PACKAGE_NAME, LAUNCHER_SCRIPT_NAME, PACKAGED_SDL3, PACKAGED_SDL3_LICENSE,
};

pub const PACKAGE_MANIFEST: &str = "export_manifest.json";
/// The folder of compressed pictures that come with a game.
pub(super) const PACKED_PICTURES: &str = "packed";
const FORMAT: &str = "BSGAMEPKG 2";
const VERSION: i64 = 2;
const NOTICES: &str = "THIRD_PARTY_NOTICES.md";
const MAX_MANIFEST_BYTES: u64 = 64 * 1024 * 1024;

/// What a package contains besides the project's own files.
#[derive(Clone, Debug, Default)]
pub struct Player {
    /// The game program that plays the package.
    pub program: PathBuf,
    /// The SDL3 library and its licence, which games need on Linux and Windows.
    pub sdl3: Option<(PathBuf, PathBuf)>,
    /// Whether the pictures come along compressed for the graphics card as well, so that players do
    /// not wait for that at the first start. Without a graphics card that can show them, the
    /// package does without, see [`Package::lacks_pictures`].
    pub pictures: bool,
}

impl Player {
    /// This program, with the SDL3 library that it uses itself.
    pub fn current() -> Result<Self, String> {
        #[cfg(any(target_os = "linux", windows))]
        let sdl3 = Some(audio_device::backend::sdl3_files()?.into());
        #[cfg(not(any(target_os = "linux", windows)))]
        let sdl3 = None;
        let program = std::env::current_exe().map_err(|e| format!("this program: {e}"))?;
        Ok(Self {
            program,
            sdl3,
            pictures: true,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Listed {
    bytes: u64,
    sha256: String,
}

/// A package as its manifest describes it.
#[derive(Clone, Debug)]
pub struct Package {
    pub folder: PathBuf,
    /// Names the folder for saved games, so it stays the same wherever the package lies.
    pub game: String,
    /// Path of the first level in the package.
    pub first_level: String,
    /// Why there are no compressed pictures in a package that was just made with them.
    pub lacks_pictures: Option<String>,
    files: BTreeMap<String, Listed>,
}

/// Whether a manifest belongs to a package of this kind.
pub fn is_package(manifest: &Path) -> bool {
    read_manifest(manifest)
        .is_ok_and(|json| json.get("package_format").and_then(JsonValue::as_str) == Some(FORMAT))
}

/// Writes a game to `target`, a folder that does not exist yet. Every level has to load first. A
/// failed export leaves nothing behind.
pub fn export(
    project: &Project,
    target: &Path,
    game: &str,
    player: &Player,
) -> Result<Package, String> {
    let game = file_name(game, "game name")?;
    if target.symlink_metadata().is_ok() {
        return Err(format!("{} is already there", target.display()));
    }
    for name in project.levels.keys() {
        project.check(name)?;
    }
    let name = target
        .file_name()
        .ok_or("the package needs a folder name")?
        .to_string_lossy();
    let staged = target.with_file_name(format!(".{name}.{}.partial", std::process::id()));
    let result = write(project, &staged, game, player).and_then(|mut package| {
        foundation::path::rename_folder(&staged, target).map_err(|e| shown(target, &e))?;
        package.folder = target.to_path_buf();
        Ok(package)
    });
    if result.is_err() {
        // The folder may not even have been made. The first error is the one to report.
        let _ = fs::remove_dir_all(&staged);
    }
    result
}

fn write(project: &Project, folder: &Path, game: &str, player: &Player) -> Result<Package, String> {
    let mut stage = Stage {
        folder,
        files: BTreeMap::new(),
        names: BTreeSet::new(),
    };
    if let Some(parent) = folder.parent() {
        fs::create_dir_all(parent).map_err(|e| shown(parent, &e))?;
    }
    fs::create_dir(folder).map_err(|e| shown(folder, &e))?;

    let inside = project
        .folder
        .strip_prefix(&project.root)
        .map_err(|e| e.to_string())?;
    let inside = inside
        .to_str()
        .ok_or("the levels folder has a name that is not text")?;
    let in_levels = |file: &str| match inside {
        "" => file.to_owned(),
        folder => format!("{folder}/{file}"),
    };
    let mut assets = BTreeSet::new();
    for name in project.levels.keys() {
        let level = project.document(name)?;
        // Written from what was checked, not copied from a file that may have changed since.
        let text = level
            .to_text()
            .map_err(|e| format!("level `{name}`: {e}"))?;
        stage.add(&in_levels(&format!("{name}.bslevel")), text.as_bytes())?;
        for (asset, entry) in &level.assets {
            if assets.insert(&entry.path) {
                let data = level.read_asset(&project.root, asset);
                stage.add(
                    &entry.path,
                    &data.map_err(|e| format!("asset `{asset}`: {e}"))?,
                )?;
            }
        }
    }
    stage.add(&in_levels(INPUT_FILE), project.input.to_text().as_bytes())?;
    if project.network != NetSettings::default() {
        let text = project.network.to_text();
        stage.add(&in_levels(NETWORK_FILE), text.as_bytes())?;
    }
    let languages = &project.languages;
    for table in languages.book.tables() {
        let text = table.to_json();
        let text = text.map_err(|e| format!("the texts of {}: {e}", table.language))?;
        let path = format!("{WORDS_FOLDER}/{}.{WORDS_ENDING}", table.language);
        stage.add(&path, text.as_bytes())?;
    }
    for file in languages.files() {
        // A font can be an asset of a level too.
        if !assets.contains(&file) {
            stage.copy(&file, &project.root.join(&file))?;
        }
    }
    let mut lacks_pictures = None;
    if player.pictures {
        match super::show::compress_all(project) {
            Ok(files) => {
                for file in files {
                    let name = file.file_name().unwrap_or_default().to_string_lossy();
                    stage.copy(&format!("{PACKED_PICTURES}/{name}"), &file)?;
                }
            }
            Err(error) => lacks_pictures = Some(error),
        }
    }
    // So that the game does not have to build them when it starts.
    for file in super::walk::of_all_levels(project)? {
        let name = file.file_name().unwrap_or_default().to_string_lossy();
        stage.copy(&format!("{PACKED_PICTURES}/{name}"), &file)?;
    }
    stage.add(
        NOTICES,
        include_bytes!("../../../../../THIRD_PARTY_NOTICES.md"),
    )?;

    stage.copy(GAME_EXE_PACKAGE_NAME, &player.program)?;
    stage.make_runnable(GAME_EXE_PACKAGE_NAME)?;
    if let Some((library, license)) = &player.sdl3 {
        stage.copy(PACKAGED_SDL3, library)?;
        stage.copy(PACKAGED_SDL3_LICENSE, license)?;
    }
    stage.add(
        LAUNCHER_SCRIPT_NAME,
        launcher(player.sdl3.is_some()).as_bytes(),
    )?;
    stage.make_runnable(LAUNCHER_SCRIPT_NAME)?;

    let package = Package {
        folder: folder.to_path_buf(),
        game: game.to_owned(),
        first_level: in_levels(&format!("{}.bslevel", project.first)),
        lacks_pictures,
        files: stage.files,
    };
    let manifest = to_json_pretty(&package.json()).map_err(|e| e.to_string())?;
    let path = folder.join(PACKAGE_MANIFEST);
    fs::write(&path, manifest + "\n").map_err(|e| shown(&path, &e))?;
    Ok(package)
}

/// `--smoke-frames N` as an argument runs a check instead of opening a window.
fn launcher(own_sdl3: bool) -> String {
    if cfg!(windows) {
        return format!(
            "@echo off\r\n\"%~dp0{GAME_EXE_PACKAGE_NAME}\" --manifest \"%~dp0{PACKAGE_MANIFEST}\" --play %*\r\n"
        );
    }
    let sdl3 = if own_sdl3 {
        "export FORGE_SDL3_DIR=\"$DIR\"\n"
    } else {
        ""
    };
    format!(
        "#!/bin/sh\nset -eu\nDIR=$(CDPATH= cd -- \"$(dirname -- \"$0\")\" && pwd)\n{sdl3}\
         exec \"$DIR/{GAME_EXE_PACKAGE_NAME}\" --manifest \"$DIR/{PACKAGE_MANIFEST}\" --play \"$@\"\n"
    )
}

struct Stage<'a> {
    folder: &'a Path,
    files: BTreeMap<String, Listed>,
    /// Paths as systems see them that do not tell capitals apart.
    names: BTreeSet<String>,
}

impl Stage<'_> {
    fn target(&mut self, path: &str) -> Result<PathBuf, String> {
        let taken = path.eq_ignore_ascii_case(PACKAGE_MANIFEST);
        if taken || !self.names.insert(path.to_lowercase()) {
            return Err(format!("two files of the package would be called `{path}`"));
        }
        let target = self.folder.join(path);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|e| shown(parent, &e))?;
        }
        Ok(target)
    }

    fn add(&mut self, path: &str, data: &[u8]) -> Result<(), String> {
        let target = self.target(path)?;
        fs::write(&target, data).map_err(|e| shown(&target, &e))?;
        let listed = Listed {
            bytes: data.len() as u64,
            sha256: sha256_hex(data),
        };
        self.files.insert(path.to_owned(), listed);
        Ok(())
    }

    /// Lists the copy, not the original, which may change meanwhile.
    fn copy(&mut self, path: &str, from: &Path) -> Result<(), String> {
        let target = self.target(path)?;
        fs::copy(from, &target).map_err(|e| shown(from, &e))?;
        self.files.insert(path.to_owned(), measure(&target)?);
        Ok(())
    }

    #[cfg(unix)]
    fn make_runnable(&self, path: &str) -> Result<(), String> {
        use std::os::unix::fs::PermissionsExt as _;
        let path = self.folder.join(path);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).map_err(|e| shown(&path, &e))
    }

    #[cfg(not(unix))]
    fn make_runnable(&self, _: &str) -> Result<(), String> {
        Ok(())
    }
}

fn measure(path: &Path) -> Result<Listed, String> {
    let file = fs::File::open(path).map_err(|e| shown(path, &e))?;
    let (bytes, sha256) = sha256_reader(&mut &file).map_err(|e| shown(path, &e))?;
    Ok(Listed { bytes, sha256 })
}

fn shown(path: &Path, error: &std::io::Error) -> String {
    format!("{}: {error}", path.display())
}

fn read_manifest(path: &Path) -> Result<JsonValue, String> {
    let meta = fs::metadata(path).map_err(|e| shown(path, &e))?;
    if !meta.is_file() || meta.len() > MAX_MANIFEST_BYTES {
        return Err(format!("{} is not a package manifest", path.display()));
    }
    let text = fs::read_to_string(path).map_err(|e| shown(path, &e))?;
    let options = JsonOptions {
        reject_duplicate_keys: true,
        ..JsonOptions::default()
    };
    parse_json_with_options(&text, options).map_err(|e| format!("{}: {e}", path.display()))
}

impl Package {
    fn json(&self) -> JsonValue {
        let text = |text: &str| JsonValue::String(text.to_owned());
        let object = |entries: Vec<(&str, JsonValue)>| {
            JsonValue::Object(
                entries
                    .into_iter()
                    .map(|(k, v)| (k.to_owned(), v))
                    .collect(),
            )
        };
        let files = self.files.iter().map(|(path, listed)| {
            object(vec![
                ("path", text(path)),
                ("size_bytes", JsonValue::Int(listed.bytes as i64)),
                ("sha256", text(&listed.sha256)),
            ])
        });
        object(vec![
            ("package_format", text(FORMAT)),
            ("schema_version", JsonValue::Int(VERSION)),
            ("game", text(&self.game)),
            ("first_level", text(&self.first_level)),
            ("files", JsonValue::Array(files.collect())),
        ])
    }

    pub fn open(manifest: &Path) -> Result<Self, String> {
        let json = read_manifest(manifest)?;
        let wrong = |what: &str| format!("{}: {what}", manifest.display());
        let text = |json: &JsonValue, key: &str| {
            let value = json.get(key).and_then(JsonValue::as_str).map(str::to_owned);
            value.ok_or_else(|| wrong(&format!("the text `{key}` is missing")))
        };
        if text(&json, "package_format")? != FORMAT
            || json.get("schema_version").and_then(JsonValue::as_i64) != Some(VERSION)
        {
            return Err(wrong(
                "this package was made for another version of the player",
            ));
        }
        let mut files = BTreeMap::new();
        let list = json.get("files").and_then(JsonValue::as_array);
        for entry in list.ok_or_else(|| wrong("the list `files` is missing"))? {
            let path = text(entry, "path")?;
            let inside = path.split('/').all(|part| !matches!(part, "" | "." | ".."));
            if !inside || path.contains(['\\', ':']) {
                return Err(wrong(&format!("`{path}` is no path inside the package")));
            }
            let bytes = entry.get("size_bytes").and_then(JsonValue::as_u64);
            let listed = Listed {
                bytes: bytes.ok_or_else(|| wrong(&format!("`{path}` has no size")))?,
                sha256: text(entry, "sha256")?,
            };
            if files.insert(path.clone(), listed).is_some() {
                return Err(wrong(&format!("`{path}` is listed twice")));
            }
        }
        let first_level = text(&json, "first_level")?;
        if !files.contains_key(&first_level) {
            return Err(wrong("the first level is not in the list of files"));
        }
        let folder = manifest.parent().filter(|p| !p.as_os_str().is_empty());
        Ok(Self {
            folder: folder.unwrap_or(Path::new(".")).to_path_buf(),
            game: file_name(&text(&json, "game")?, "game name")?.to_owned(),
            first_level,
            lacks_pictures: None,
            files,
        })
    }

    pub fn paths(&self) -> impl Iterator<Item = &str> {
        self.files.keys().map(String::as_str)
    }

    /// Reads every file and compares it with the list. Names all that are missing or different.
    pub fn verify(&self) -> Result<(), String> {
        let problems =
            self.files
                .iter()
                .filter_map(|(path, listed)| match measure(&self.folder.join(path)) {
                    Ok(found) if found == *listed => None,
                    Ok(_) => Some(format!("`{path}` has changed since the export")),
                    Err(error) => Some(error),
                });
        let problems: Vec<_> = problems.collect();
        if problems.is_empty() {
            Ok(())
        } else {
            Err(problems.join("\n"))
        }
    }

    /// The project inside. Assets are checked against the levels when a level starts, so only the
    /// levels themselves and the files with settings and texts are compared with the list here.
    pub fn project(&self) -> Result<Project, String> {
        let plain = |path: &&String| {
            [".bslevel", INPUT_FILE, NETWORK_FILE]
                .iter()
                .any(|ending| path.ends_with(ending))
                || path.ends_with(&format!(".{WORDS_ENDING}"))
        };
        for path in self.files.keys().filter(plain) {
            if measure(&self.folder.join(path))? != self.files[path] {
                return Err(format!("`{path}` has changed since the export"));
            }
        }
        Project::open(&self.folder.join(&self.first_level))
    }
}
