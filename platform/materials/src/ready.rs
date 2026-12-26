//! Materials to begin with. The first ones need no picture. The others are surfaces to build with,
//! each with its pictures, sounds and dust.

use std::path::Path;

use foundation::free_file::write_beside;

use crate::MaterialFile;

/// A material that is there from the start.
#[derive(Clone, Copy, Debug)]
pub struct ReadyMade {
    /// What its file is called without `.bsmat`.
    pub name: &'static str,
    pub title: &'static str,
    pub about: &'static str,
    /// The file.
    pub text: &'static str,
    /// Those that it names, by their paths from its folder.
    pub files: &'static [(&'static str, &'static [u8])],
}

impl ReadyMade {
    /// One of [`READY_MADE`].
    pub fn named(name: &str) -> Option<&'static Self> {
        READY_MADE.iter().find(|ready| ready.name == name)
    }

    /// The material for a file in `folder`, where it puts what it needs. If another file has the
    /// name already, this one gets a number.
    pub fn bring(&self, folder: &Path) -> Result<MaterialFile, String> {
        let mut material = MaterialFile::from_json(self.text)?;
        for (path, bytes) in self.files {
            let (inner, name) = path.rsplit_once('/').unwrap_or(("", path));
            let to = folder.join(inner);
            std::fs::create_dir_all(&to).map_err(|e| format!("{}: {e}", to.display()))?;
            let free = write_beside(&to, name, bytes)?;
            if free == name {
                continue;
            }
            material.files_mut(&mut |_, file| {
                if file == path {
                    *file = match inner {
                        "" => free.clone(),
                        _ => format!("{inner}/{free}"),
                    };
                }
                Ok(())
            })?;
        }
        Ok(material)
    }
}

/// Surfaces with three pictures each. Scripts beside them make all of their files.
macro_rules! surface {
    ($name:literal, $title:literal, $about:literal, $step:literal, $hit:literal $(, $dust:literal)?) => {
        ReadyMade {
            name: $name,
            title: $title,
            about: $about,
            text: include_str!(concat!("../ready/", $name, ".bsmat")),
            files: &[
                file!("pictures/", $name, "_color.jpg"),
                file!("pictures/", $name, "_relief.jpg"),
                file!("pictures/", $name, "_data.jpg"),
                file!("sounds/", $step, ".wav"),
                file!("sounds/", $hit, ".wav"),
                $(file!("effects/", $dust, ".bsfx"),)?
            ],
        }
    };
}
macro_rules! file {
    ($($part:literal),+) => {
        (concat!($($part),+), include_bytes!(concat!("../ready/", $($part),+)))
    };
}

pub const READY_MADE: &[ReadyMade] = &[
    ReadyMade {
        name: "rusty_metal",
        title: "Rusty Metal",
        about: "Bare metal that rusts from its uneven places, as far as `rust` says",
        text: include_str!("../ready/rusty_metal.bsmat"),
        files: &[],
    },
    ReadyMade {
        name: "wet_stone",
        title: "Wet Stone",
        about: "Rough stone whose hollows fill with water as `wet` rises",
        text: include_str!("../ready/wet_stone.bsmat"),
        files: &[],
    },
    ReadyMade {
        name: "pulsing_lines",
        title: "Pulsing Lines",
        about: "Dark panels with lines of light between them that swell and fade",
        text: include_str!("../ready/pulsing_lines.bsmat"),
        files: &[],
    },
    ReadyMade {
        name: "water",
        title: "Water",
        about: "Two layers of waves that move across each other, and lift the points of a fine plane",
        text: include_str!("../ready/water.bsmat"),
        files: &[],
    },
    ReadyMade {
        name: "dissolve",
        title: "Dissolve",
        about: "The model's own material, eaten away with a glowing edge as `gone` goes to 1",
        text: include_str!("../ready/dissolve.bsmat"),
        files: &[],
    },
    ReadyMade {
        name: "snowed_on",
        title: "Snowed On",
        about: "Snow on whatever faces up, over the model's own material",
        text: include_str!("../ready/snowed_on.bsmat"),
        files: &[],
    },
    ReadyMade {
        name: "hologram",
        title: "Hologram",
        about: "Light in thin lines, brighter at the edges and nothing behind it",
        text: include_str!("../ready/hologram.bsmat"),
        files: &[],
    },
    ReadyMade {
        name: "lava",
        title: "Lava",
        about: "Dark crust in cells, with slow fire between them",
        text: include_str!("../ready/lava.bsmat"),
        files: &[],
    },
    surface!(
        "stones",
        "Stone Blocks",
        "Rough hewn blocks with mortar between them, for walls",
        "step_stone",
        "hit_stone",
        "dust_stone"
    ),
    surface!(
        "paving",
        "Paving",
        "Worn slabs of stone, half a metre large",
        "step_stone",
        "hit_stone",
        "dust_stone"
    ),
    surface!(
        "concrete",
        "Concrete",
        "Cast, with pores and stains",
        "step_stone",
        "hit_stone",
        "dust_stone"
    ),
    surface!(
        "plaster",
        "Plaster",
        "Put on by hand, with cracks",
        "step_stone",
        "hit_stone",
        "dust_stone"
    ),
    surface!(
        "bricks",
        "Bricks",
        "Fired bricks in half bond",
        "step_stone",
        "hit_stone",
        "dust_stone"
    ),
    surface!(
        "planks",
        "Planks",
        "Weathered boards with gaps and nails",
        "step_wood",
        "hit_wood",
        "dust_earth"
    ),
    surface!(
        "bark",
        "Bark",
        "Of an old tree, in ridges",
        "step_wood",
        "hit_wood",
        "dust_earth"
    ),
    surface!(
        "soil",
        "Forest Soil",
        "Earth with stones and fallen leaves",
        "step_soft",
        "hit_earth",
        "dust_earth"
    ),
    surface!(
        "moss",
        "Moss",
        "Soft tufts",
        "step_soft",
        "hit_earth",
        "dust_earth"
    ),
    surface!(
        "metal",
        "Painted Metal",
        "Paint of any colour that comes off, and rust",
        "step_metal",
        "hit_metal"
    ),
    surface!(
        "roof",
        "Roof Tiles",
        "Fired tiles in rows that follow the slope",
        "step_stone",
        "hit_stone",
        "dust_stone"
    ),
    surface!(
        "gravel",
        "Gravel",
        "Small stones of many kinds",
        "step_gravel",
        "hit_earth",
        "dust_earth"
    ),
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{MaterialFile, compile, inputs_of, outputs_of};

    #[test]
    fn what_a_surface_needs_comes_along() {
        let folder = std::env::temp_dir().join(format!("materials-ready-{}", std::process::id()));
        for ready in READY_MADE {
            let MaterialFile::Nodes(def) = MaterialFile::from_json(ready.text).unwrap() else {
                panic!("{}", ready.name);
            };
            let named: Vec<String> = (MaterialFile::Nodes(def.clone()).files().into_iter())
                .map(|(_, file)| file)
                .collect();
            let mut there: Vec<&str> = ready.files.iter().map(|(path, _)| *path).collect();
            there.sort_unstable();
            let mut named_so: Vec<&str> = named.iter().map(String::as_str).collect();
            named_so.sort_unstable();
            assert_eq!(there, named_so, "{}", ready.name);
            // The ground of a level can lay those that are made of pictures.
            assert_eq!(def.laying().is_some(), !there.is_empty(), "{}", ready.name);
        }
        let stones = ReadyMade::named("stones").unwrap();
        std::fs::create_dir_all(folder.join("pictures")).unwrap();
        std::fs::write(folder.join("pictures/stones_color.jpg"), b"another one").unwrap();
        let first = stones.bring(&folder).unwrap();
        assert_eq!(stones.bring(&folder).as_ref(), Ok(&first), "nothing twice");
        for (_, file) in first.files() {
            assert!(folder.join(&file).is_file(), "{file}");
        }
        let MaterialFile::Nodes(def) = first else {
            panic!("it has nodes");
        };
        let laying = def.laying().unwrap();
        assert_eq!(laying.pictures[0], "pictures/stones_color_2.jpg");
        assert_eq!((laying.size, laying.cells), ([1.8; 2], [3.0, 6.0]));
        assert_eq!((laying.kind, laying.turned, laying.relief), (1, false, 1.0));
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn each_of_them_is_whole_and_uses_all_that_it_has() {
        for ready in READY_MADE {
            let name = ready.name;
            let file =
                MaterialFile::from_json(ready.text).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(
                MaterialFile::from_json(&file.to_json().unwrap()).as_ref(),
                Ok(&file),
                "{name}"
            );
            let MaterialFile::Nodes(def) = file else {
                panic!("{name}");
            };
            let made = compile(&def, false).unwrap_or_else(|e| panic!("{name}: {e}"));
            for parameter in &def.parameters {
                assert!(
                    made.place(&parameter.name).is_some(),
                    "{name}: {parameter:?}"
                );
                assert!(!parameter.about.is_empty(), "{name}: {parameter:?}");
            }
            for node in def.all() {
                assert!(def.leads_to(node.id, 0), "{name}: nobody needs {}", node.id);
                let inputs = inputs_of(node);
                let options = crate::kind_of(&node.kind).unwrap().options;
                for input in node.wires.keys() {
                    assert!(inputs.iter().any(|(n, _)| n == input), "{name}: {node:?}");
                }
                for set in node.set.keys() {
                    let known = inputs.iter().any(|(n, _)| n == set)
                        || options.iter().any(|option| option.name == set);
                    assert!(known, "{name}: {} has no `{set}`", node.id);
                }
                for wire in node.wires.values() {
                    let from = def.node(wire.node).unwrap();
                    let known =
                        |port: &crate::Port| wire.output.is_empty() || port.name == wire.output;
                    assert!(outputs_of(from).iter().any(known), "{name}: {node:?}");
                }
            }
        }
    }
}
