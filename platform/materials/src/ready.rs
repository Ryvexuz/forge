//! Materials to begin with. None of them needs a picture.

/// A material that is there from the start.
#[derive(Clone, Copy, Debug)]
pub struct ReadyMade {
    /// What its file is called without `.bsmat`.
    pub name: &'static str,
    pub title: &'static str,
    pub about: &'static str,
    /// The file.
    pub text: &'static str,
}

pub const READY_MADE: &[ReadyMade] = &[
    ReadyMade {
        name: "rusty_metal",
        title: "Rusty Metal",
        about: "Bare metal that rusts from its uneven places, as far as `rust` says",
        text: include_str!("../ready/rusty_metal.bsmat"),
    },
    ReadyMade {
        name: "wet_stone",
        title: "Wet Stone",
        about: "Rough stone whose hollows fill with water as `wet` rises",
        text: include_str!("../ready/wet_stone.bsmat"),
    },
    ReadyMade {
        name: "pulsing_lines",
        title: "Pulsing Lines",
        about: "Dark panels with lines of light between them that swell and fade",
        text: include_str!("../ready/pulsing_lines.bsmat"),
    },
    ReadyMade {
        name: "water",
        title: "Water",
        about: "Two layers of waves that move across each other, and lift the points of a fine plane",
        text: include_str!("../ready/water.bsmat"),
    },
    ReadyMade {
        name: "dissolve",
        title: "Dissolve",
        about: "The model's own material, eaten away with a glowing edge as `gone` goes to 1",
        text: include_str!("../ready/dissolve.bsmat"),
    },
    ReadyMade {
        name: "snowed_on",
        title: "Snowed On",
        about: "Snow on whatever faces up, over the model's own material",
        text: include_str!("../ready/snowed_on.bsmat"),
    },
    ReadyMade {
        name: "hologram",
        title: "Hologram",
        about: "Light in thin lines, brighter at the edges and nothing behind it",
        text: include_str!("../ready/hologram.bsmat"),
    },
    ReadyMade {
        name: "lava",
        title: "Lava",
        about: "Dark crust in cells, with slow fire between them",
        text: include_str!("../ready/lava.bsmat"),
    },
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{MaterialFile, compile, inputs_of, outputs_of};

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
