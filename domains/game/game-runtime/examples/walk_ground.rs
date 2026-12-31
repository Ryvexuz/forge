//! Writes what the walkable surfaces of levels are made from, one file for each navigation size,
//! for the yardstick of `platform/navigation`:
//! `cargo run --release -p game-runtime --example walk_ground -- FOLDER LEVEL.bslevel…`

#[path = "../../../../platform/navigation/examples/yardstick/ground_file.rs"]
mod ground_file;

use std::error::Error;
use std::path::Path;

use game_runtime::world::{Game, GameOptions, Project};

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args().skip(1);
    let folder = args.next().ok_or("where to?")?;
    std::fs::create_dir_all(&folder)?;
    for level in args {
        let level = Path::new(&level);
        let mut game = Game::new(Project::open(level)?, GameOptions::default())?;
        // Things come to rest.
        for _ in 0..60 {
            game.step()?;
        }
        let project = Project::root_of(level).file_name();
        let project = project.ok_or("a level without a folder")?.to_string_lossy();
        let name = level.file_stem().ok_or("a level without a name")?;
        for (size, mesh) in game.world().navigation_surfaces().iter().enumerate() {
            let file = format!("{project} {} {size}.walk", name.to_string_lossy());
            let written = ground_file::write(mesh);
            println!(
                "{file}: {} KiB, {} polygons",
                written.len() / 1024,
                mesh.polygon_count()
            );
            std::fs::write(Path::new(&folder).join(file), written)?;
        }
    }
    Ok(())
}
