//! Measures the files a level lists again and saves the level in its standard form:
//! `cargo run -p live-link --example refresh_assets -- PROJECT_FOLDER LEVEL_FILE...`

use std::path::PathBuf;
use std::process::ExitCode;

use live_link::level_document::{Asset, LevelDocument};

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1).map(PathBuf::from);
    let Some(root) = args.next() else {
        eprintln!("usage: refresh_assets PROJECT_FOLDER LEVEL_FILE...");
        return ExitCode::from(2);
    };
    for path in args {
        if let Err(error) = refresh(&root, &path) {
            eprintln!("{}: {error}", path.display());
            return ExitCode::FAILURE;
        }
    }
    ExitCode::SUCCESS
}

fn refresh(
    root: &std::path::Path,
    path: &std::path::Path,
) -> Result<(), live_link::level::LevelError> {
    let mut level = LevelDocument::load_from_path(path)?;
    for asset in level.assets.values_mut() {
        *asset = Asset::from_file(root, asset.kind, &asset.path)?;
    }
    level.save_to_path(path)
}
