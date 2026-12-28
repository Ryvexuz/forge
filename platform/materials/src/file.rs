//! Materials as JSON. What has its usual value is not there.

use std::collections::BTreeMap;

use foundation::json::{JsonOptions, JsonValue, parse_json_with_options, to_json_pretty};
use foundation::json_form::{Fields, Form, Record, Types};
use foundation::{json_record, json_words};

use crate::def::{
    As, Blend, InstanceDef, MaterialDef, MaterialFile, Node, Note, Parameter, ParameterKind,
    PictureOf, Sides, Touch, Value, Wire, Wrap,
};

/// Value of `format` in a saved material.
pub const MATERIAL_FORMAT: &str = "material";
/// Version that is written and read.
pub const MATERIAL_VERSION: u32 = 1;
pub const MAX_FILE_BYTES: usize = 4 << 20;
/// More would not fit into one picture of the editor, let alone into a shader.
const MAX_NODES: usize = 1000;

json_words!(Blend, "solid" => Blend::Solid, "cut" => Blend::Cut, "blended" => Blend::Blended,
    "own" => Blend::Own);
json_words!(Sides, "own" => Sides::Own, "front" => Sides::Front, "both" => Sides::Both);
json_words!(As, "color" => As::Color, "data" => As::Data, "relief" => As::Relief);
json_words!(Wrap, "repeat" => Wrap::Repeat, "mirror" => Wrap::Mirror, "clamp" => Wrap::Clamp);

impl Form for Value {
    fn read(value: &JsonValue) -> Result<Self, String> {
        match value {
            JsonValue::String(text) => Ok(Self::Text(text.clone())),
            JsonValue::Array(_) => {
                let numbers = Vec::<f32>::read(value)?;
                match numbers.len() {
                    2..=4 => Ok(Self::Numbers(numbers)),
                    count => Err(format!("needs two to four numbers, but has {count}")),
                }
            }
            _ => f32::read(value)
                .map(Self::Number)
                .map_err(|_| "needs a number, several in [ ], or text".into()),
        }
    }
    fn write(&self) -> JsonValue {
        match self {
            Self::Number(number) => number.write(),
            Self::Numbers(numbers) => numbers.write(),
            Self::Text(text) => text.write(),
        }
    }
    fn describe(types: &mut Types) -> String {
        types.alias::<Self>("Two to four numbers are a list.", |_| {
            "number | { number } | string".to_owned()
        })
    }
}

/// `"5"` is the first output of node 5, and `"5.alpha"` another one.
impl Form for Wire {
    fn read(value: &JsonValue) -> Result<Self, String> {
        let wrong = || "needs a node and its output, such as \"5\" or \"5.alpha\"".to_owned();
        let text = value.as_str().ok_or_else(wrong)?;
        let (node, output) = text.split_once('.').unwrap_or((text, ""));
        Ok(Self {
            node: node.parse().map_err(|_| wrong())?,
            output: output.to_owned(),
        })
    }
    fn write(&self) -> JsonValue {
        let Self { node, output } = self;
        JsonValue::String(match output.is_empty() {
            true => node.to_string(),
            false => format!("{node}.{output}"),
        })
    }
    fn describe(types: &mut Types) -> String {
        types.alias::<Self>(
            "A node and its output, such as \"5\" or \"5.alpha\".",
            |_| "string".to_owned(),
        )
    }
}

/// A map whose names somebody chose.
#[derive(Clone, Debug, PartialEq)]
struct Named<T>(BTreeMap<String, T>);

impl<T: Form> Form for Named<T> {
    fn read(value: &JsonValue) -> Result<Self, String> {
        let all = value.as_object().ok_or("needs { }")?.iter();
        let all = all.map(|(name, value)| match T::read(value) {
            Ok(value) => Ok((name.clone(), value)),
            Err(why) => Err(format!("`{name}`: {why}")),
        });
        all.collect::<Result<_, _>>().map(Self)
    }
    fn write(&self) -> JsonValue {
        let all = self.0.iter();
        JsonValue::Object(
            all.map(|(name, value)| (name.clone(), value.write()))
                .collect(),
        )
    }
    fn describe(types: &mut Types) -> String {
        format!("{{ [string]: {} }}", T::describe(types))
    }
}

fn named<T: Form>(
    f: &mut Fields,
    key: &'static str,
    map: &mut BTreeMap<String, T>,
) -> Result<(), String> {
    let mut all = Named(std::mem::take(map));
    let done = f.field(key, &mut all, &Named(BTreeMap::new()));
    *map = all.0;
    done
}

impl Record for Node {
    fn fields(&mut self, f: &mut Fields) -> Result<(), String> {
        // The output is there once and has a field of its own in the file.
        if self.kind != crate::OUTPUT {
            f.needed("id", &mut self.id)?;
            f.needed("kind", &mut self.kind)?;
        }
        f.field("name", &mut self.name, &String::new())?;
        f.field("at", &mut self.at, &[0.0; 2])?;
        named(f, "set", &mut self.set)?;
        named(f, "in", &mut self.wires)
    }
}
json_record!(Node, Node::new(0, "", [0.0; 2]));

/// The node that a material has once.
#[derive(Clone, Debug, PartialEq)]
struct Output(Node);

impl Record for Output {
    fn fields(&mut self, f: &mut Fields) -> Result<(), String> {
        self.0.fields(f)
    }
}
json_record!(Output, Output(Node::new(0, crate::OUTPUT, [0.0; 2])));

impl Record for Note {
    fn fields(&mut self, f: &mut Fields) -> Result<(), String> {
        f.field("text", &mut self.text, &String::new())?;
        f.field("at", &mut self.at, &[0.0; 2])?;
        f.field("size", &mut self.size, &[0.0; 2])?;
        f.field("color", &mut self.color, &NOTE)
    }
}
/// The colour of a note that nobody gave one.
const NOTE: [f32; 3] = [0.25, 0.3, 0.38];
json_record!(
    Note,
    Note {
        text: String::new(),
        at: [0.0; 2],
        size: [0.0; 2],
        color: NOTE,
    }
);

/// A colour of three numbers is not see-through.
#[derive(PartialEq)]
struct Paint([f32; 4]);

impl Form for Paint {
    fn read(value: &JsonValue) -> Result<Self, String> {
        if value.as_array().is_some_and(|numbers| numbers.len() == 3) {
            let [r, g, b] = Form::read(value)?;
            return Ok(Self([r, g, b, 1.0]));
        }
        Form::read(value).map(Self)
    }
    fn write(&self) -> JsonValue {
        self.0.write()
    }
    fn describe(types: &mut Types) -> String {
        types.alias::<Self>("{ red, green, blue, opacity }.", |_| {
            "{ number }".to_owned()
        })
    }
}

impl Record for Parameter {
    fn fields(&mut self, f: &mut Fields) -> Result<(), String> {
        f.needed("name", &mut self.name)?;
        f.field("about", &mut self.about, &String::new())?;
        f.needed("type", &mut String::from(self.kind.word()))?;
        match &mut self.kind {
            ParameterKind::Number { value, range } => {
                f.field("value", value, &0.0)?;
                f.field("range", range, &None)
            }
            ParameterKind::Color { value } => {
                let mut paint = Paint(*value);
                f.field("value", &mut paint, &Paint([1.0; 4]))?;
                *value = paint.0;
                Ok(())
            }
            ParameterKind::Vector { value } => f.field("value", value, &[0.0; 3]),
            ParameterKind::Picture(picture) => {
                f.field("value", &mut picture.file, &None)?;
                f.field("as", &mut picture.shows, &As::Color)?;
                f.field("wrap", &mut picture.wrap, &Wrap::Repeat)
            }
        }
    }
}

/// Each kind with its usual value.
fn usual_parameters() -> [ParameterKind; 4] {
    [
        ParameterKind::Number {
            value: 0.0,
            range: None,
        },
        ParameterKind::Color { value: [1.0; 4] },
        ParameterKind::Vector { value: [0.0; 3] },
        ParameterKind::Picture(PictureOf {
            file: None,
            shows: As::Color,
            wrap: Wrap::Repeat,
        }),
    ]
}

const fn unnamed(kind: ParameterKind) -> Parameter {
    Parameter {
        name: String::new(),
        about: String::new(),
        kind,
    }
}

impl Form for Parameter {
    fn read(value: &JsonValue) -> Result<Self, String> {
        let word = value.as_object().ok_or("needs { }")?.get("type");
        let word = word.and_then(JsonValue::as_str);
        let kind = usual_parameters()
            .into_iter()
            .find(|kind| word == Some(kind.word()));
        let kind = kind.ok_or("`type`: needs one of number color vector picture")?;
        foundation::json_form::read_record(value, unnamed(kind))
    }
    fn write(&self) -> JsonValue {
        foundation::json_form::write_record(self)
    }
    fn describe(types: &mut Types) -> String {
        types.kinds(
            "type",
            usual_parameters().map(|kind| (kind.word(), unnamed(kind))),
        )
    }
}

impl Record for Touch {
    fn fields(&mut self, f: &mut Fields) -> Result<(), String> {
        f.field("grip", &mut self.grip, &None)?;
        f.field("step", &mut self.step, &None)?;
        f.field("hit", &mut self.hit, &None)?;
        f.field("dust", &mut self.dust, &None)
    }
}
json_record!(Touch, Touch::default());

impl Record for MaterialDef {
    fn fields(&mut self, f: &mut Fields) -> Result<(), String> {
        let usual = Self::default();
        f.needed("format", &mut String::from(MATERIAL_FORMAT))?;
        f.needed("version", &mut { MATERIAL_VERSION })?;
        f.field("blend", &mut self.blend, &usual.blend)?;
        f.field("cut", &mut self.cut, &usual.cut)?;
        f.field("sides", &mut self.sides, &usual.sides)?;
        f.field("unlit", &mut self.unlit, &usual.unlit)?;
        f.field("reach", &mut self.reach, &usual.reach)?;
        f.field("touch", &mut self.touch, &usual.touch)?;
        f.field("parameters", &mut self.parameters, &Vec::new())?;
        f.field("nodes", &mut self.nodes, &Vec::new())?;
        let mut output = Output(self.output.clone());
        let done = f.field("output", &mut output, &Output(usual.output));
        self.output = output.0;
        done?;
        f.field("notes", &mut self.notes, &Vec::new())
    }
}
json_record!(MaterialDef, MaterialDef::default());

impl Record for InstanceDef {
    fn fields(&mut self, f: &mut Fields) -> Result<(), String> {
        f.needed("format", &mut String::from(MATERIAL_FORMAT))?;
        f.needed("version", &mut { MATERIAL_VERSION })?;
        f.needed("of", &mut self.of)?;
        named(f, "values", &mut self.values)
    }
}
json_record!(InstanceDef, InstanceDef::default());

impl MaterialFile {
    /// Reads and checks a file. Whether its nodes fit together is up to [`crate::compile`].
    pub fn from_json(text: &str) -> Result<Self, String> {
        if text.len() > MAX_FILE_BYTES {
            return Err(format!("is larger than {MAX_FILE_BYTES} bytes"));
        }
        let value = parse_json_with_options(text, JsonOptions::default())
            .map_err(|error| error.to_string())?;
        let head = value.as_object().ok_or("needs { }")?;
        if head.get("format").and_then(JsonValue::as_str) != Some(MATERIAL_FORMAT) {
            return Err(format!("`format`: needs \"{MATERIAL_FORMAT}\""));
        }
        let version = head.get("version").and_then(JsonValue::as_u32);
        if version != Some(MATERIAL_VERSION) {
            return Err(format!("`version`: needs {MATERIAL_VERSION}"));
        }
        if head.contains_key("of") {
            return InstanceDef::read(&value).map(Self::Instance);
        }
        let def = MaterialDef::read(&value)?;
        def.check()?;
        Ok(Self::Nodes(Box::new(def)))
    }

    pub fn to_json(&self) -> Result<String, String> {
        let value = match self {
            Self::Nodes(def) => def.write(),
            Self::Instance(def) => def.write(),
        };
        to_json_pretty(&value).map_err(|error| error.0)
    }

    /// What such a file can say, for scripts and for people: either nodes, or another material with
    /// other values. After that the kinds of nodes.
    pub fn describe() -> String {
        let mut types = Types::default();
        types.record(MaterialDef::default());
        types.record(InstanceDef::default());
        types.text() + &crate::kinds::describe()
    }
}

impl MaterialDef {
    /// What no file may say. An editor asks before each change.
    pub fn check(&self) -> Result<(), String> {
        if self.nodes.len() > MAX_NODES {
            return Err(format!("has more than {MAX_NODES} nodes"));
        }
        if (self.touch.grip).is_some_and(|grip| !(0.0..=10.0).contains(&grip)) {
            return Err("`touch`: `grip` needs a number from 0 to 10".to_owned());
        }
        let mut ids = std::collections::BTreeSet::from([0]);
        for node in &self.nodes {
            if !ids.insert(node.id) {
                return Err(format!("two nodes have the number {}", node.id));
            }
            if crate::kind_of(&node.kind).is_none() || node.kind == crate::OUTPUT {
                return Err(format!(
                    "node {}: there is no kind of node called `{}`",
                    node.id, node.kind
                ));
            }
        }
        let mut names = std::collections::BTreeSet::new();
        for parameter in &self.parameters {
            let name = parameter.name.as_str();
            if name.is_empty() || name.trim() != name || name.contains([':', '\n', '.']) {
                return Err(format!("a parameter cannot be called `{name}`"));
            }
            if !names.insert(name) {
                return Err(format!("two parameters are called `{name}`"));
            }
        }
        if !(0.0..=1000.0).contains(&self.reach) {
            return Err("`reach`: needs 0 to 1000 metres".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: &str = r#"{
        "format": "material", "version": 1, "blend": "cut", "reach": 0.5,
        "parameters": [
            { "name": "rust", "type": "number", "value": 0.4, "range": [0, 1], "about": "How much" },
            { "name": "paint", "type": "color", "value": [0.1, 0.2, 0.3, 1] },
            { "name": "wall", "type": "picture", "value": "wall.png", "as": "relief", "wrap": "mirror" }
        ],
        "nodes": [
            { "id": 3, "kind": "noise", "at": [-300, 40], "set": { "style": "cells", "scale": 4 } },
            { "id": 7, "kind": "mix", "name": "Rusty", "in": { "a": "3.cell", "share": "3" }, "set": { "b": [1, 0, 0] } }
        ],
        "output": { "at": [100, 0], "in": { "color": "7" }, "set": { "metallic": 1 } },
        "notes": [{ "text": "Rust", "at": [0, 0], "size": [200, 100] }]
    }"#;

    #[test]
    fn a_file_comes_back_as_it_was() {
        let file = MaterialFile::from_json(TEXT).unwrap();
        let MaterialFile::Nodes(def) = &file else {
            panic!("{file:?}");
        };
        assert_eq!(
            (def.blend, def.reach, def.nodes.len()),
            (Blend::Cut, 0.5, 2)
        );
        let mix = def.node(7).unwrap();
        assert_eq!(mix.title(), "Rusty");
        assert_eq!(mix.wires["a"].output, "cell");
        assert_eq!(mix.set["b"], Value::Numbers(vec![1.0, 0.0, 0.0]));
        assert_eq!(def.node(0).unwrap().wires["color"].node, 7);
        assert_eq!(
            MaterialFile::from_json(&file.to_json().unwrap()).unwrap(),
            file
        );

        let of = r#"{ "format": "material", "version": 1, "of": "rust.bsmat",
            "values": { "rust": 1, "paint": [1, 1, 1, 1], "wall": "other.png" } }"#;
        let file = MaterialFile::from_json(of).unwrap();
        let MaterialFile::Instance(instance) = &file else {
            panic!("{file:?}");
        };
        assert_eq!(instance.values["wall"].text(), Some("other.png"));
        assert_eq!(
            MaterialFile::from_json(&file.to_json().unwrap()).unwrap(),
            file
        );
    }

    #[test]
    fn a_color_of_three_numbers_is_not_see_through() {
        let paint = |numbers: &str| {
            let text = TEXT.replace("[0.1, 0.2, 0.3, 1]", numbers);
            assert!(numbers == "[0.1, 0.2, 0.3, 1]" || text != TEXT);
            MaterialFile::from_json(&text)
        };
        let full = paint("[0.1, 0.2, 0.3, 1]");
        assert!(full.is_ok());
        assert_eq!(paint("[0.1, 0.2, 0.3]"), full);
        assert_ne!(paint("[0.1, 0.2, 0.3, 0.5]"), full);
        let two = paint("[0.1, 0.2]").unwrap_err();
        assert!(two.contains("needs 4 values, but has 2"), "{two}");
    }

    #[test]
    fn a_wrong_file_says_where() {
        let wrong = |from: &str, to: &str| {
            assert!(TEXT.contains(from), "{from}");
            MaterialFile::from_json(&TEXT.replace(from, to)).unwrap_err()
        };
        assert!(wrong("\"noise\"", "\"nose\"").contains("node 3: there is no kind"));
        assert!(wrong("\"id\": 7", "\"id\": 3").contains("two nodes have the number 3"));
        assert!(wrong("\"paint\"", "\"rust\"").contains("two parameters are called `rust`"));
        assert!(wrong("\"3.cell\"", "\"cell\"").contains("such as \"5\""));
        assert!(wrong("\"version\": 1", "\"version\": 2").contains("needs 1"));
        assert!(wrong("\"share\"", "\"share\": 3, \"x\"").contains("number 2: `in.share`"));
    }
}
