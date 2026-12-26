//! Projects to begin with. Their files are part of the program.

use std::path::{Path, PathBuf};

use game_runtime::world::Project;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Template {
    /// A floor and a figure that walks, runs and jumps.
    FirstLevel,
    /// A small finished game with two levels, to look at and change.
    KeyAndDoor,
}

type File = (&'static str, &'static [u8]);

macro_rules! example {
    ($($path:literal),+ $(,)?) => {
        [$(($path, include_bytes!(concat!(
            "../../../platform/game-script/examples/key_and_door/", $path
        )) as &[u8])),+]
    };
}
macro_rules! first_level {
    ($($path:literal),+ $(,)?) => {
        [$(($path, include_bytes!(concat!("../templates/first_level/", $path)) as &[u8])),+]
    };
}

const FIRST_LEVEL: [File; 3] = first_level![
    "levels/main.bslevel",
    "scripts/camera.luau",
    "scripts/player.luau",
];
const FIRST_LEVEL_SHARED: [File; 3] = example![".luaurc", "models/floor.glb", "models/player.glb"];

const KEY_AND_DOOR: [File; 29] = example![
    ".luaurc",
    "levels/gate.bslevel",
    "levels/input.toml",
    "levels/vault.bslevel",
    "models/door.glb",
    "models/floor.glb",
    "models/gate_wall.glb",
    "models/guard.glb",
    "models/key.glb",
    "models/player.glb",
    "models/wall.glb",
    "rehearsals/german.txt",
    "rehearsals/lose.txt",
    "rehearsals/together.txt",
    "rehearsals/win.txt",
    "scripts/camera.luau",
    "scripts/door.luau",
    "scripts/exit.luau",
    "scripts/guard.luau",
    "scripts/key.luau",
    "scripts/lib/steer.luau",
    "scripts/player.luau",
    "scripts/rules.luau",
    "sounds/alarm.wav",
    "sounds/door_open.wav",
    "sounds/pickup.wav",
    "words/de.bswords",
    "words/en.bswords",
    "make_models.py",
];

/// The project folder of a level.
pub fn project_of(level: &Path) -> &Path {
    Project::root_of(level)
}

impl Template {
    pub const ALL: [Self; 2] = [Self::FirstLevel, Self::KeyAndDoor];

    pub fn name(self) -> &'static str {
        match self {
            Self::FirstLevel => "New Game",
            Self::KeyAndDoor => "Key and Door",
        }
    }

    pub fn about(self) -> &'static str {
        match self {
            Self::FirstLevel => "A floor and a figure that walks, runs and jumps.",
            Self::KeyAndDoor => "A small finished game with two levels, to look at and change.",
        }
    }

    pub fn files(self) -> impl Iterator<Item = File> {
        let (own, shared): (&[File], &[File]) = match self {
            Self::FirstLevel => (&FIRST_LEVEL, &FIRST_LEVEL_SHARED),
            Self::KeyAndDoor => (&KEY_AND_DOOR, &[]),
        };
        own.iter().chain(shared).copied()
    }

    /// The level that opens first.
    pub fn level(self) -> &'static str {
        match self {
            Self::FirstLevel => "levels/main.bslevel",
            Self::KeyAndDoor => "levels/gate.bslevel",
        }
    }

    /// Makes the project in `folder`, which must be new or empty, and gives
    /// back its first level. If something goes wrong, what was made is removed.
    pub fn make(self, folder: &Path) -> Result<PathBuf, String> {
        let shown = |error: std::io::Error| format!("{}: {error}", folder.display());
        let there = folder.is_dir();
        if there {
            if folder.read_dir().map_err(shown)?.next().is_some() {
                return Err(format!(
                    "{} has files in it. A new project needs a folder of its own.",
                    folder.display()
                ));
            }
        } else if folder.exists() {
            return Err(format!("{} is a file", folder.display()));
        }
        let made = self.write(folder).map_err(shown);
        if made.is_err() {
            // Everything in it is from here. The first error is the one to report.
            let _ = std::fs::remove_dir_all(folder);
            if there {
                let _ = std::fs::create_dir(folder);
            }
        }
        made.map(|()| folder.join(self.level()))
    }

    fn write(self, folder: &Path) -> std::io::Result<()> {
        for (path, bytes) in self.files() {
            let path = folder.join(path);
            if let Some(folder) = path.parent() {
                std::fs::create_dir_all(folder)?;
            }
            std::fs::write(path, bytes)?;
        }
        Ok(())
    }
}
