//! Decals to begin with.

use std::path::Path;

use foundation::free_file::write_beside;

use crate::DecalDef;

/// A decal and the pictures that it needs.
#[derive(Clone, Copy, Debug)]
pub struct ReadyMade {
    pub name: &'static str,
    /// Its file.
    pub text: &'static str,
    /// Files beside it.
    pub pictures: &'static [(&'static str, &'static [u8])],
}

macro_rules! ready {
    ($($name:literal $file:literal [$($picture:literal),*]),+ $(,)?) => {
        /// Made for Forge: [make_pictures.py](../examples/make_pictures.py) has their pictures.
        pub const READY_MADE: &[ReadyMade] = &[$(ReadyMade {
            name: $name,
            text: include_str!(concat!("../examples/decals/", $file, ".bsdecal")),
            pictures: &[$(
                ($picture, include_bytes!(concat!("../examples/decals/", $picture)))
            ),*],
        }),+];
    };
}

ready!(
    "Boot Print" "boot_print" ["boot_print.png", "boot_print_normal.png"],
    "Bullet Hole" "bullet_hole" ["bullet_hole.png", "bullet_hole_normal.png"],
    "Cracks" "cracks" ["cracks.png", "cracks_normal.png"],
    "Painted Arrow" "arrow" ["arrow.png"],
    "Puddle" "puddle" ["puddle.png", "puddle_normal.png", "puddle_surface.png"],
    "Scorch Mark" "scorch" ["scorch.png"],
    "Tyre Track" "tyre_track" ["tyre_track.png"],
);

impl ReadyMade {
    /// One of [`READY_MADE`].
    pub fn named(name: &str) -> Option<&'static Self> {
        READY_MADE.iter().find(|ready| ready.name == name)
    }

    /// The decal for a file in `folder`, where it puts the pictures. If another picture has the
    /// name already, this one gets a number.
    pub fn bring(&self, folder: &Path) -> Result<DecalDef, String> {
        let mut decal = DecalDef::from_json(self.text)?;
        for (name, bytes) in self.pictures {
            let free = write_beside(folder, name, bytes)?;
            let slots = [
                &mut decal.color,
                &mut decal.normal,
                &mut decal.surface,
                &mut decal.glow,
            ];
            for slot in slots {
                if slot.as_deref() == Some(*name) {
                    *slot = Some(free.clone());
                }
            }
        }
        Ok(decal)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn all_can_be_read_and_have_their_pictures() {
        for ready in READY_MADE {
            let name = ready.name;
            let def = DecalDef::from_json(ready.text).unwrap_or_else(|e| panic!("{name}: {e}"));
            let has: BTreeSet<&str> = ready.pictures.iter().map(|(file, _)| *file).collect();
            let needs: BTreeSet<&str> = def.pictures().collect();
            assert_eq!(needs, has, "{name}");
        }
        assert!(READY_MADE.is_sorted_by_key(|ready| ready.name));
    }

    #[test]
    fn one_brings_its_pictures_and_replaces_none() {
        let folder = std::env::temp_dir().join(format!("decals-ready-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("cracks.png"), b"my own").unwrap();
        let cracks = ReadyMade::named("Cracks").unwrap();
        let first = cracks.bring(&folder).unwrap();
        assert_eq!(first.color.as_deref(), Some("cracks_2.png"));
        assert_eq!(first.normal.as_deref(), Some("cracks_normal.png"));
        assert_eq!(cracks.bring(&folder).unwrap(), first);
        assert_eq!(std::fs::read(folder.join("cracks.png")).unwrap(), b"my own");
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
