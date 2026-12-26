//! What other files a material needs, and instances of instances.

use std::collections::BTreeSet;

use crate::def::{InstanceDef, MaterialDef, MaterialFile, ParameterKind, Value};
use crate::kinds::{Choice, kind_of};

/// What a file is for that a material names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum FileUse {
    Picture,
    /// Of a step on it or a blow against it.
    Sound,
    /// Of what flies up.
    Effect,
    /// The material that this one is an instance of.
    Material,
}

/// So many instances of each other are a mistake.
const DEEPEST: usize = 16;

type With<'a> = dyn FnMut(FileUse, &mut String) -> Result<(), String> + 'a;

impl MaterialFile {
    /// Every path in it, to put others in their place.
    pub fn files_mut(&mut self, with: &mut With<'_>) -> Result<(), String> {
        match self {
            Self::Nodes(def) => def.files_mut(with),
            Self::Instance(def) => def.files_mut(with),
        }
    }

    pub fn files(&self) -> BTreeSet<(FileUse, String)> {
        let mut files = BTreeSet::new();
        let seen = self.clone().files_mut(&mut |what, file| {
            files.insert((what, file.clone()));
            Ok(())
        });
        debug_assert!(seen.is_ok(), "nothing is refused");
        files
    }

    /// The nodes of a material or of what it is an instance of, with all values that are given on
    /// the way. `read` finds the material for a path in [`InstanceDef::of`]. The second one is what
    /// was given to parameters that are not there or are of another kind.
    pub fn unfold(
        self,
        mut read: impl FnMut(&str) -> Result<Self, String>,
    ) -> Result<(MaterialDef, Vec<String>), String> {
        let mut given = Vec::new();
        let mut file = self;
        let mut def = loop {
            match file {
                Self::Nodes(def) => break *def,
                Self::Instance(_) if given.len() == DEEPEST => {
                    return Err("it is an instance of itself, or of too many others".into());
                }
                Self::Instance(InstanceDef { of, values }) => {
                    given.push(values);
                    file = read(&of).map_err(|error| format!("`{of}`: {error}"))?;
                }
            }
        };
        let all = given.iter().rev();
        let wrong = all.flat_map(|values| def.give(values)).collect();
        Ok((def, wrong))
    }
}

impl MaterialDef {
    pub fn files_mut(&mut self, with: &mut With<'_>) -> Result<(), String> {
        for parameter in &mut self.parameters {
            if let ParameterKind::Picture(picture) = &mut parameter.kind
                && let Some(file) = &mut picture.file
            {
                with(FileUse::Picture, file)?;
            }
        }
        for sound in [&mut self.touch.step, &mut self.touch.hit]
            .into_iter()
            .flatten()
        {
            with(FileUse::Sound, sound)?;
        }
        if let Some(effect) = &mut self.touch.dust {
            with(FileUse::Effect, effect)?;
        }
        let parameters = &self.parameters;
        let named = |name: &str| parameters.iter().any(|p| p.name == name);
        for node in &mut self.nodes {
            let options = kind_of(&node.kind).map_or(&[][..], |kind| kind.options);
            let pictures = options.iter().filter(|o| o.choice == Choice::Picture);
            for option in pictures {
                if let Some(Value::Text(file)) = node.set.get_mut(option.name)
                    && !file.is_empty()
                    && !named(file)
                {
                    with(FileUse::Picture, file)?;
                }
            }
        }
        Ok(())
    }
}

impl InstanceDef {
    fn files_mut(&mut self, with: &mut With<'_>) -> Result<(), String> {
        with(FileUse::Material, &mut self.of)?;
        for value in self.values.values_mut() {
            if let Value::Text(file) = value
                && !file.is_empty()
            {
                with(FileUse::Picture, file)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(text: &str) -> MaterialFile {
        MaterialFile::from_json(text).unwrap()
    }

    const WALL: &str = r#"{ "format": "material", "version": 1,
        "parameters": [
            { "name": "rust", "type": "number", "value": 0.4 },
            { "name": "wall", "type": "picture", "value": "wall.png" },
            { "name": "none", "type": "picture" }
        ],
        "nodes": [
            { "id": 1, "kind": "picture", "set": { "picture": "wall" } },
            { "id": 2, "kind": "picture", "set": { "picture": "dirt.png" } },
            { "id": 3, "kind": "picture" }
        ] }"#;

    #[test]
    fn every_file_is_known_and_can_be_another_one() {
        let mut wall = file(WALL);
        let picture = |file: &str| (FileUse::Picture, file.to_owned());
        assert_eq!(
            wall.files(),
            [picture("dirt.png"), picture("wall.png")].into()
        );
        wall.files_mut(&mut |_, file| {
            *file = format!("art/{file}");
            Ok(())
        })
        .unwrap();
        assert_eq!(
            wall.files(),
            [picture("art/dirt.png"), picture("art/wall.png")].into()
        );
        let instance = file(
            r#"{ "format": "material", "version": 1, "of": "wall.bsmat",
                "values": { "rust": 1, "wall": "red.png", "none": "" } }"#,
        );
        let of = (FileUse::Material, "wall.bsmat".to_owned());
        assert_eq!(instance.files(), [picture("red.png"), of].into());
    }

    #[test]
    fn the_last_instance_counts_most() {
        let instance = |of: &str, values: &str| {
            let text = r#"{ "format": "material", "version": 1, "of": "OF", "values": {VALUES} }"#;
            file(&text.replace("OF", of).replace("VALUES", values))
        };
        let last = instance("b", r#""rust": 0.9, "gone": 2"#);
        let (def, wrong) = last
            .unfold(|path| match path {
                "b" => Ok(instance("a", r#""rust": 0.1, "wall": "red.png""#)),
                "a" => Ok(file(WALL)),
                _ => Err("is not there".into()),
            })
            .unwrap();
        assert_eq!(wrong, ["gone"]);
        let rust = &def.parameter("rust").unwrap().kind;
        assert!(matches!(rust, ParameterKind::Number { value, .. } if *value == 0.9));
        let wall = &def.parameter("wall").unwrap().kind;
        assert!(matches!(wall, ParameterKind::Picture(p) if p.file.as_deref() == Some("red.png")));
        let round = instance("me", "").unfold(|_| Ok(instance("me", "")));
        assert!(round.unwrap_err().contains("an instance of itself"));
        let lost = instance("far", "").unfold(|_| Err("is not there".into()));
        assert_eq!(lost.unwrap_err(), "`far`: is not there");
    }
}
