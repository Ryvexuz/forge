//! What a material is made of, as plain data.

use std::collections::BTreeMap;

use crate::kinds::Choice;

/// What somebody wrote into a field of a node, or gave a parameter.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Number(f32),
    /// Two to four of them: a direction, a place or a colour.
    Numbers(Vec<f32>),
    Text(String),
}

impl Value {
    /// The numbers, or nothing for text.
    pub fn numbers(&self) -> &[f32] {
        match self {
            Self::Number(number) => std::slice::from_ref(number),
            Self::Numbers(numbers) => numbers,
            Self::Text(_) => &[],
        }
    }

    pub fn text(&self) -> Option<&str> {
        match self {
            Self::Text(text) => Some(text),
            _ => None,
        }
    }

    /// One number for one, and otherwise all of them.
    pub fn of(numbers: &[f32]) -> Self {
        match numbers {
            [number] => Self::Number(*number),
            _ => Self::Numbers(numbers.to_vec()),
        }
    }
}

/// How it covers what is behind it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Blend {
    #[default]
    Solid,
    /// It has holes where its alpha is below [`MaterialDef::cut`].
    Cut,
    /// As much as its alpha says.
    Blended,
    /// As the material of the model that it is on.
    Own,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Sides {
    /// As the material of the model that it is on.
    #[default]
    Own,
    Front,
    Both,
}

/// A material that is made of nodes.
#[derive(Clone, Debug, PartialEq)]
pub struct MaterialDef {
    pub blend: Blend,
    pub cut: f32,
    pub sides: Sides,
    /// No light falls on it, and it shows its colour as it is.
    pub unlit: bool,
    /// Metres that its offset moves anything at most, so that nothing is left out of a picture
    /// that it moves into. Zero stands for 1.
    pub reach: f32,
    /// What whatever wears it is like to touch.
    pub touch: Touch,
    /// In the order in which people see them.
    pub parameters: Vec<Parameter>,
    pub nodes: Vec<Node>,
    /// What all of it is for. Its number is 0.
    pub output: Node,
    pub notes: Vec<Note>,
}

/// What a surface is like for whoever steps on it or hits it. The game plays none of it by itself:
/// scripts find it where a ray, a blow or a wheel meets the surface. How hard it is to slide on it
/// and how far it throws back belongs to the collider.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Touch {
    /// How well tyres hold on it, 1 as on a dry road. `None` goes by the friction of the collider.
    pub grip: Option<f32>,
    /// Sounds of a foot on it, and of something that hits it, from the folder of the file.
    pub step: Option<String>,
    pub hit: Option<String>,
    /// Effect of what flies up.
    pub dust: Option<String>,
}

/// What a node `surface` lays, for the ground of a level, which has a shader of its own.
#[derive(Clone, Debug, PartialEq)]
pub struct Laying {
    /// Colour, relief, and occlusion with roughness and height. Empty for one that is not there.
    pub pictures: [String; 3],
    /// Metres that the pictures cover, across and up.
    pub size: [f32; 2],
    /// Pieces in the pictures, across and up.
    pub cells: [f32; 2],
    /// As the node counts them: 0 loose, 1 bricks, 2 tiles, 3 boards, 4 a roof.
    pub kind: u8,
    pub turned: bool,
    pub relief: f32,
    /// The parameter `tint`, or white.
    pub tint: [f32; 3],
    /// The parameters `dirt` and `dirt_color`, if it has both.
    pub dirt: Option<(f32, [f32; 3])>,
    /// Metres between the lowest and the highest that the third picture knows.
    pub depth: f32,
}

/// Something that others may change without touching a node.
#[derive(Clone, Debug, PartialEq)]
pub struct Parameter {
    pub name: String,
    pub about: String,
    pub kind: ParameterKind,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ParameterKind {
    Number {
        value: f32,
        /// From where to where an editor lets one drag it.
        range: Option<[f32; 2]>,
    },
    /// Linear, with alpha.
    Color {
        value: [f32; 4],
    },
    Vector {
        value: [f32; 3],
    },
    Picture(PictureOf),
}

/// A picture file, and how it is read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PictureOf {
    /// From the folder of the file. Without one it is white, or flat if it is a relief.
    pub file: Option<String>,
    pub shows: As,
    pub wrap: Wrap,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum As {
    /// Stored in sRGB.
    #[default]
    Color,
    /// Numbers, such as roughness.
    Data,
    /// The directions of a normal map.
    Relief,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Wrap {
    #[default]
    Repeat,
    Mirror,
    /// Its edges go on.
    Clamp,
}

/// One box on the canvas.
#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    /// Another one for each.
    pub id: u32,
    /// The word of one of [`crate::KINDS`].
    pub kind: String,
    /// For people. Empty for one that is called after what it does.
    pub name: String,
    pub at: [f32; 2],
    /// Options, and values of inputs that nothing is connected to. What is missing has its usual one.
    pub set: BTreeMap<String, Value>,
    /// By input.
    pub wires: BTreeMap<String, Wire>,
}

/// Where the value of an input comes from.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Wire {
    pub node: u32,
    pub output: String,
}

/// A frame with words around some nodes, or only words.
#[derive(Clone, Debug, PartialEq)]
pub struct Note {
    pub text: String,
    pub at: [f32; 2],
    pub size: [f32; 2],
    pub color: [f32; 3],
}

/// A material with the nodes of another one and values of its own.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct InstanceDef {
    /// From the folder of the file. It may be an instance as well.
    pub of: String,
    /// By parameter. Pictures are paths from the folder of this file.
    pub values: BTreeMap<String, Value>,
}

/// What can be in a file.
#[derive(Clone, Debug, PartialEq)]
pub enum MaterialFile {
    Nodes(Box<MaterialDef>),
    Instance(InstanceDef),
}

impl Default for MaterialDef {
    fn default() -> Self {
        Self {
            blend: Blend::Solid,
            cut: 0.5,
            sides: Sides::Own,
            unlit: false,
            reach: 0.0,
            touch: Touch::default(),
            parameters: Vec::new(),
            nodes: Vec::new(),
            output: Node::new(0, crate::OUTPUT, [0.0; 2]),
            notes: Vec::new(),
        }
    }
}

impl MaterialDef {
    /// The first node of the kind `surface`, as far as the ground can lay it: with the numbers that
    /// are in the node or that a parameter gives it directly.
    pub fn laying(&self) -> Option<Laying> {
        let node = self.nodes.iter().find(|node| node.kind == "surface")?;
        let inputs = crate::inputs_of(node);
        let numbers = |name: &str| -> [f32; 2] {
            let wire = node.wires.get(name);
            let from = wire.and_then(|wire| self.node(wire.node));
            let from = from.filter(|from| from.kind == "parameter");
            let given = match from.and_then(|from| self.parameter(from.text("name"))) {
                Some(parameter) => parameter.kind.numbers(),
                None => node.set.get(name).map_or(&[][..], Value::numbers),
            };
            let usual = inputs.iter().find(|(input, _)| input == name);
            let usual = usual.map_or(&[][..], |(_, input)| match input.usual {
                crate::kinds::Usual::Numbers(numbers) => numbers,
                _ => &[],
            });
            let given = if given.is_empty() { usual } else { given };
            let first = given.first().copied().unwrap_or_default();
            [first, given.get(1).copied().unwrap_or(first)]
        };
        let file = |option: &str| {
            let text = node.text(option);
            match self.parameter(text).map(|parameter| &parameter.kind) {
                Some(ParameterKind::Picture(picture)) => picture.file.clone().unwrap_or_default(),
                _ => text.to_owned(),
            }
        };
        let words = ["loose", "bricks", "tiles", "boards", "roof"];
        let kind = words.iter().position(|word| *word == node.text("lay"));
        let scale = numbers("scale")[0].max(0.001);
        let color = |name: &str| match self.parameter(name)?.kind {
            ParameterKind::Color {
                value: [r, g, b, _],
            } => Some([r, g, b]),
            _ => None,
        };
        let dirt = match self.parameter("dirt").map(|parameter| &parameter.kind) {
            Some(ParameterKind::Number { value, .. }) => color("dirt_color").map(|c| (*value, c)),
            _ => None,
        };
        Some(Laying {
            pictures: ["color", "relief", "data"].map(file),
            size: numbers("size").map(|metres| (metres * scale).max(0.001)),
            cells: numbers("cells").map(|count| count.round().max(1.0)),
            kind: kind.unwrap_or(0) as u8,
            turned: numbers("turn")[0] > 0.5,
            relief: numbers("strength")[0],
            tint: color("tint").unwrap_or([1.0; 3]),
            dirt,
            depth: numbers("depth")[0],
        })
    }

    /// Also the output, whose number is 0.
    pub fn node(&self, id: u32) -> Option<&Node> {
        self.all().find(|node| node.id == id)
    }

    pub fn node_mut(&mut self, id: u32) -> Option<&mut Node> {
        match id {
            0 => Some(&mut self.output),
            _ => self.nodes.iter_mut().find(|node| node.id == id),
        }
    }

    /// Every node, the output first.
    pub fn all(&self) -> impl Iterator<Item = &Node> {
        std::iter::once(&self.output).chain(&self.nodes)
    }

    pub fn parameter(&self, name: &str) -> Option<&Parameter> {
        self.parameters.iter().find(|known| known.name == name)
    }
}

impl Node {
    pub fn new(id: u32, kind: &str, at: [f32; 2]) -> Self {
        Self {
            id,
            kind: kind.to_owned(),
            name: String::new(),
            at,
            set: BTreeMap::new(),
            wires: BTreeMap::new(),
        }
    }

    /// What people call it.
    pub fn title(&self) -> &str {
        match crate::kind_of(&self.kind) {
            _ if !self.name.is_empty() => &self.name,
            Some(kind) => kind.title,
            None => &self.kind,
        }
    }

    pub fn text(&self, option: &str) -> &str {
        let given = self.set.get(option).and_then(Value::text);
        given.unwrap_or_else(|| {
            let kind = crate::kind_of(&self.kind);
            let option = kind.and_then(|kind| kind.options.iter().find(|o| o.name == option));
            option.map_or("", |option| option.usual)
        })
    }

    /// The options of its kind that say a picture.
    pub fn picture_options(&self) -> impl Iterator<Item = &'static str> + use<> {
        let options = crate::kind_of(&self.kind).map_or(&[][..], |kind| kind.options);
        let pictures = options
            .iter()
            .filter(|option| option.choice == Choice::Picture);
        pictures.map(|option| option.name)
    }

    /// Whether it reads the parameter of this name.
    pub fn reads(&self, parameter: &str) -> bool {
        self.text("name") == parameter
            || (self.picture_options()).any(|option| self.text(option) == parameter)
    }
}

impl ParameterKind {
    /// What it is without anybody changing it, as numbers. Nothing for a picture.
    pub fn numbers(&self) -> &[f32] {
        match self {
            Self::Number { value, .. } => std::slice::from_ref(value),
            Self::Color { value } => value,
            Self::Vector { value } => value,
            Self::Picture(_) => &[],
        }
    }

    pub const fn word(&self) -> &'static str {
        match self {
            Self::Number { .. } => "number",
            Self::Color { .. } => "color",
            Self::Vector { .. } => "vector",
            Self::Picture(_) => "picture",
        }
    }
}
