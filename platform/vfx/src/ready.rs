//! Effects to begin with.

use std::io::ErrorKind;
use std::path::Path;

use crate::EffectDef;

/// An effect and the pictures that it needs.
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
            text: include_str!(concat!("../examples/effects/", $file, ".bsfx")),
            pictures: &[$(
                ($picture, include_bytes!(concat!("../examples/effects/", $picture)))
            ),*],
        }),+];
    };
}

ready!(
    "Campfire" "campfire" ["flame.png", "smoke.png"],
    "Dust" "dust" ["smoke.png"],
    "Explosion" "explosion" ["blast.png", "smoke.png"],
    "Magic" "magic" [],
    "Rain" "rain" [],
    "Sparks" "sparks" [],
);

impl ReadyMade {
    /// One of [`READY_MADE`].
    pub fn named(name: &str) -> Option<&'static Self> {
        READY_MADE.iter().find(|ready| ready.name == name)
    }

    /// The effect for a file in `folder`, where it puts the pictures. If another picture has the
    /// name already, this one gets a number.
    pub fn bring(&self, folder: &Path) -> Result<EffectDef, String> {
        let mut effect = EffectDef::from_json(self.text)?;
        for (name, bytes) in self.pictures {
            let mut free = (*name).to_owned();
            let (stem, ending) = name.rsplit_once('.').unwrap_or((name, "png"));
            for number in 2.. {
                let file = folder.join(&free);
                match std::fs::read(&file) {
                    Ok(there) if there == *bytes => break,
                    Ok(_) => free = format!("{stem}_{number}.{ending}"),
                    Err(error) if error.kind() == ErrorKind::NotFound => {
                        let wrote = std::fs::write(&file, bytes);
                        wrote.map_err(|e| format!("{}: {e}", file.display()))?;
                        break;
                    }
                    Err(error) => return Err(format!("{}: {error}", file.display())),
                }
            }
            for emitter in &mut effect.emitters {
                let trail = emitter.trail.as_mut().map(|trail| &mut trail.look);
                for look in [Some(&mut emitter.look), trail].into_iter().flatten() {
                    if look.picture.as_deref() == Some(*name) {
                        look.picture = Some(free.clone());
                    }
                }
            }
        }
        Ok(effect)
    }
}
