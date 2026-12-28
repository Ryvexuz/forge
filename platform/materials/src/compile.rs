//! From nodes to WGSL.
//!
//! Each output is followed back along its wires, and only what is met on the way becomes a line.
//! There are three functions, because the points of a model and the passes that only want depth
//! need little of it: `graph_surface`, `graph_alpha` and `graph_offset`.

use std::collections::{BTreeMap, BTreeSet};

use crate::average::{Steps, steps};
use crate::def::{As, Blend, MaterialDef, Node, ParameterKind, PictureOf, Sides, Value, Wrap};
use crate::kinds::{Choice, Input, Port, Usual, Width, inputs_of, kind_of, names_of};
use crate::library::{UNTILED, laid, part, type_of};

/// How many pictures one material can have, besides those of the model.
pub const MAX_PICTURES: usize = 12;
/// How many times four numbers one material can have as parameters.
pub const MAX_ROWS: usize = 32;

/// Why nodes do not become a material.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fault {
    /// Where. The output is 0.
    pub node: Option<u32>,
    pub text: String,
}

impl std::fmt::Display for Fault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.node {
            Some(0) => write!(f, "the output: {}", self.text),
            Some(node) => write!(f, "node {node}: {}", self.text),
            None => f.write_str(&self.text),
        }
    }
}

/// Where the shader finds a number that can change without another shader.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Place {
    pub row: usize,
    pub first: usize,
    pub count: usize,
}

/// Whose number it is.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Slot {
    Parameter(String),
    /// What stands in a node. Only there for an editor, which wants to see it while it changes.
    Field {
        node: u32,
        input: String,
    },
}

/// One picture that the material reads.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct PictureUse {
    /// Another material can have another file here.
    pub parameter: Option<String>,
    pub file: Option<String>,
    pub shows: As,
    pub wrap: Wrap,
    /// How long its normals are where they are mixed counts, so all of its numbers have to stay.
    pub lengths: bool,
}

impl PictureUse {
    /// As what the graphics card has to have it.
    pub fn kept(&self) -> As {
        match self.lengths {
            true => As::Data,
            false => self.shows,
        }
    }
}

/// The shader text of a material, and what has to be there for it.
#[derive(Clone, Debug, PartialEq)]
pub struct Compiled {
    pub text: String,
    /// Whose line each one is.
    owners: Vec<Option<u32>>,
    slots: Vec<(Slot, Place)>,
    /// What is in `values` if nobody changes anything.
    pub rows: Vec<[f32; 4]>,
    /// `picture_0`, `picture_1` and so on.
    pub pictures: Vec<PictureUse>,
    pub blend: Blend,
    pub sides: Sides,
    pub unlit: bool,
    /// Metres that points move at most. Zero if they do not.
    pub reach: f32,
    /// It asks for the material of the model.
    pub own: bool,
    /// It needs to know which way pictures lie on the model.
    pub relief: bool,
    /// It moves points.
    pub offset: bool,
    /// It moves points with time, or as the eye does, so what they cast changes too.
    pub offset_moves: bool,
    /// It looks different as time goes by.
    pub moves: bool,
    /// For its colour on the whole.
    pub(crate) steps: Steps,
}

impl Compiled {
    /// Whose fault something in a line of the text is. The first line is 1.
    pub fn node_at(&self, line: usize) -> Option<u32> {
        self.owners.get(line.checked_sub(1)?).copied().flatten()
    }

    /// Where a parameter is. Nothing for one that no output needs, or for a picture.
    pub fn place(&self, parameter: &str) -> Option<Place> {
        let mut all = self.slots.iter();
        let found = all.find(|(slot, _)| matches!(slot, Slot::Parameter(p) if p == parameter));
        found.map(|(_, place)| *place)
    }

    pub fn slots(&self) -> &[(Slot, Place)] {
        &self.slots
    }

    /// Puts numbers where a parameter is. One number is for all of a colour, and what is missing
    /// stays as it was. Says whether there was such a parameter.
    pub fn put(&self, rows: &mut [[f32; 4]], parameter: &str, numbers: &[f32]) -> bool {
        let Some(place) = self.place(parameter) else {
            return false;
        };
        let Some(row) = rows.get_mut(place.row) else {
            return false;
        };
        let to = &mut row[place.first..place.first + place.count];
        match numbers {
            // Gray, and as much alpha as before.
            [one] => to.iter_mut().take(3).for_each(|to| *to = *one),
            _ => to
                .iter_mut()
                .zip(numbers)
                .for_each(|(to, from)| *to = *from),
        }
        true
    }
}

/// How somebody would write a number in WGSL.
pub fn literal(number: f32) -> String {
    match number {
        _ if !number.is_finite() => "0.0".to_owned(),
        _ if number.is_sign_negative() => format!("({number:?})"),
        _ => format!("{number:?}"),
    }
}

/// Makes the shader text. With `live` the numbers in the nodes can change without another one, as
/// far as there is room for them.
pub fn compile(def: &MaterialDef, live: bool) -> Result<Compiled, Fault> {
    let mut maker = Maker {
        def,
        nodes: def.all().map(|node| (node.id, node)).collect(),
        widths: widths(def),
        live,
        slots: Vec::new(),
        rows: Vec::new(),
        taken: Vec::new(),
        pictures: Vec::new(),
        reads: BTreeMap::new(),
        laid: BTreeMap::new(),
        deep: BTreeSet::new(),
        untiled: BTreeSet::new(),
        parts: Vec::new(),
        codes: BTreeSet::new(),
        own: false,
        relief: false,
    };
    // Parameters first, so that they always have room.
    let surface = maker.surface()?;
    let alpha = maker.alpha()?;
    let (offset, moved) = maker.offset()?;

    let mut text = Text::default();
    for name in &maker.parts {
        let (lines, _) = part(name).unwrap_or_default();
        text.put(None, &lines);
    }
    let sets: BTreeSet<[usize; 3]> = maker.laid.values().copied().collect();
    for all in sets {
        let used = |deep: bool| {
            let mut laid = maker.laid.iter();
            laid.any(|(id, own)| *own == all && maker.deep.contains(id) == deep)
        };
        text.put(None, &laid(all, used(false), used(true)));
    }
    for picture in &maker.untiled {
        text.put(None, &UNTILED.replace("PICTURE", &picture.to_string()));
    }
    for id in &maker.codes {
        maker.write_code(*id, &mut text)?;
    }
    let cut = match def.blend {
        Blend::Cut => literal(def.cut),
        _ => "own".to_owned(),
    };
    text.put(
        None,
        &format!("fn graph_cut(own: f32) -> f32 {{\n    return {cut};\n}}"),
    );
    text.put(None, "fn graph_surface(at: At) -> Graph {");
    surface.write(&mut text);
    text.put(None, "}\nfn graph_alpha(at: At) -> f32 {");
    alpha.write(&mut text);
    text.put(None, "}\nfn graph_offset(at: At) -> vec3<f32> {");
    offset.write(&mut text);
    text.put(None, "}");

    let timed = |body: &Body, words: &[&str]| {
        let told = |line: &str| words.iter().any(|word| line.contains(word));
        body.lines.iter().any(|(_, line)| told(line))
            || (body.done.iter())
                .filter(|id| maker.codes.contains(id))
                .any(|id| told(maker.nodes[id].text("code")))
    };
    let (moves, offset_moves) = (
        timed(&surface, &["at.seconds"]) || timed(&offset, &["at.seconds"]),
        timed(&offset, &["at.seconds", "at.view", "at.away"]),
    );
    let place = |name: &str| {
        let mut all = maker.slots.iter();
        all.find_map(|(slot, place)| {
            matches!(slot, Slot::Parameter(p) if p == name).then_some(*place)
        })
    };
    let steps = steps(def, &maker.reads, &maker.laid, &place);
    Ok(Compiled {
        text: text.text,
        owners: text.owners,
        slots: maker.slots,
        rows: maker.rows,
        pictures: maker.pictures,
        blend: def.blend,
        sides: def.sides,
        unlit: def.unlit,
        reach: match (moved, def.reach) {
            (false, _) => 0.0,
            // Nobody has said anything about it.
            (true, 0.0) => 1.0,
            (true, reach) => reach,
        },
        own: maker.own,
        relief: maker.relief,
        offset: moved,
        offset_moves,
        moves,
        steps,
    })
}

/// How many numbers each node gives. An editor shows it, and whether its wires fit.
pub fn widths(def: &MaterialDef) -> BTreeMap<u32, usize> {
    let nodes: BTreeMap<u32, &Node> = def.all().map(|node| (node.id, node)).collect();
    let mut known = BTreeMap::new();
    for id in nodes.keys() {
        width_of(def, &nodes, *id, &mut known);
    }
    known
}

fn width_of(
    def: &MaterialDef,
    nodes: &BTreeMap<u32, &Node>,
    id: u32,
    known: &mut BTreeMap<u32, usize>,
) -> usize {
    if let Some(width) = known.get(&id) {
        return *width;
    }
    // Whoever comes back here goes in a circle, which is said elsewhere.
    known.insert(id, 1);
    let Some((node, kind)) = nodes.get(&id).and_then(|n| Some((*n, kind_of(&n.kind)?))) else {
        return 1;
    };
    let width = match (kind.word, count(kind.width)) {
        ("parameter", _) => {
            let parameter = def.parameter(node.text("name"));
            parameter.map_or(1, |p| p.kind.numbers().len().max(1))
        }
        ("code", _) => word_of(node, "gives").parse().unwrap_or(1),
        (_, Some(width)) => width,
        _ => {
            let mut widest = 1;
            for input in kind.inputs.iter().filter(|i| i.width == Width::Any) {
                let given = match (node.wires.get(input.name), input.usual) {
                    (Some(wire), _) => {
                        let whole = width_of(def, nodes, wire.node, known);
                        let from = nodes.get(&wire.node);
                        from.and_then(|from| {
                            Some(gives(def, from, port(from, &wire.output)?, whole))
                        })
                        .unwrap_or(1)
                    }
                    (None, Usual::Numbers(usual)) => {
                        let set = node.set.get(input.name).map(Value::numbers);
                        set.unwrap_or(usual).len()
                    }
                    _ => 1,
                };
                widest = widest.max(given);
            }
            widest
        }
    };
    known.insert(id, width);
    width
}

const fn count(width: Width) -> Option<usize> {
    match width {
        Width::Any => None,
        Width::One => Some(1),
        Width::Two => Some(2),
        Width::Three => Some(3),
        Width::Four => Some(4),
    }
}

/// An output of a node. Without a name it is the first one.
pub(crate) fn port(node: &Node, name: &str) -> Option<&'static Port> {
    let all = crate::outputs_of(node);
    match name {
        "" => all.first(),
        _ => all.iter().find(|port| port.name == name),
    }
}

/// How many numbers an output has if all of the node has `whole`.
pub fn gives(def: &MaterialDef, node: &Node, port: &Port, whole: usize) -> usize {
    // The colour is by itself, as it is everywhere else.
    let color = node.kind == "parameter" && is_color(def, node);
    match count(port.width) {
        Some(count) => count,
        None if color => 3,
        None => whole,
    }
}

fn is_color(def: &MaterialDef, node: &Node) -> bool {
    let parameter = def.parameter(node.text("name"));
    parameter.is_some_and(|p| matches!(p.kind, ParameterKind::Color { .. }))
}

/// What stands for the word that an option has.
fn word_of(node: &Node, option: &str) -> &'static str {
    let options = kind_of(&node.kind).map_or(&[][..], |kind| kind.options);
    let Some(Choice::Words(words)) = options.iter().find(|o| o.name == option).map(|o| o.choice)
    else {
        return "";
    };
    let given = node.text(option);
    let found = words.iter().find(|(word, _)| *word == given);
    found.map_or("", |(_, stands)| *stands)
}

/// `to` numbers from `from`.
fn cast(text: String, from: usize, to: usize) -> String {
    let kind = type_of(to);
    match (from, to) {
        _ if from == to => text,
        (1, _) => format!("{kind}({text})"),
        (_, 1) => format!("{text}.x"),
        (_, 2) => format!("{text}.xy"),
        (4, _) => format!("{text}.xyz"),
        (2, 3) => format!("{kind}({text}, 0.0)"),
        (2, _) => format!("{kind}({text}, 0.0, 1.0)"),
        _ => format!("{kind}({text}, 1.0)"),
    }
}

#[derive(Default)]
struct Text {
    text: String,
    owners: Vec<Option<u32>>,
}

impl Text {
    fn put(&mut self, owner: Option<u32>, lines: &str) {
        for line in lines.lines() {
            self.text.push_str(line);
            self.text.push('\n');
            self.owners.push(owner);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    /// Pixels.
    Pixels,
    /// The points of the model, before there are any pixels.
    Points,
}

/// The lines of one function.
struct Body {
    stage: Stage,
    lines: Vec<(u32, String)>,
    done: BTreeSet<u32>,
    doing: BTreeSet<u32>,
}

impl Body {
    const fn new(stage: Stage) -> Self {
        Self {
            stage,
            lines: Vec::new(),
            done: BTreeSet::new(),
            doing: BTreeSet::new(),
        }
    }

    fn write(&self, text: &mut Text) {
        for (owner, line) in &self.lines {
            text.put(Some(*owner), &format!("    {line}"));
        }
    }
}

struct Maker<'a> {
    def: &'a MaterialDef,
    nodes: BTreeMap<u32, &'a Node>,
    widths: BTreeMap<u32, usize>,
    live: bool,
    slots: Vec<(Slot, Place)>,
    rows: Vec<[f32; 4]>,
    /// How much of each row has something in it.
    taken: Vec<usize>,
    pictures: Vec<PictureUse>,
    /// Which picture each node reads.
    reads: BTreeMap<u32, usize>,
    /// The same for those that read three: colour, relief and data.
    laid: BTreeMap<u32, [usize; 3]>,
    /// Those of them that have a real depth.
    deep: BTreeSet<u32>,
    /// Pictures that something reads without repeating them.
    untiled: BTreeSet<usize>,
    parts: Vec<&'static str>,
    codes: BTreeSet<u32>,
    own: bool,
    relief: bool,
}

fn fault<T>(node: u32, text: impl Into<String>) -> Result<T, Fault> {
    Err(Fault {
        node: Some(node),
        text: text.into(),
    })
}

impl<'a> Maker<'a> {
    fn surface(&mut self) -> Result<Body, Fault> {
        let mut body = Body::new(Stage::Pixels);
        let mut all = Vec::new();
        for name in [
            "color",
            "alpha",
            "metallic",
            "roughness",
            "normal",
            "glow",
            "occlusion",
        ] {
            all.push(match name {
                "alpha" => self.alpha_in(&mut body)?,
                _ => self.result(&mut body, name)?,
            });
        }
        body.lines
            .push((0, format!("return Graph({});", all.join(", "))));
        Ok(body)
    }

    fn alpha(&mut self) -> Result<Body, Fault> {
        let mut body = Body::new(Stage::Pixels);
        let alpha = match self.def.blend {
            Blend::Cut | Blend::Own => self.alpha_in(&mut body)?,
            Blend::Solid | Blend::Blended => "1.0".to_owned(),
        };
        body.lines.push((0, format!("return {alpha};")));
        Ok(body)
    }

    fn alpha_in(&mut self, body: &mut Body) -> Result<String, Fault> {
        let output = &self.def.output;
        let given = output.wires.contains_key("alpha") || output.set.contains_key("alpha");
        Ok(match self.def.blend {
            Blend::Solid => "1.0".to_owned(),
            Blend::Own if !given => {
                self.own = true;
                "own_material(at).color.w".to_owned()
            }
            _ => self.result(body, "alpha")?,
        })
    }

    fn offset(&mut self) -> Result<(Body, bool), Fault> {
        let mut body = Body::new(Stage::Points);
        let output = &self.def.output;
        let given = output.wires.contains_key("offset") || output.set.contains_key("offset");
        let offset = match given {
            true => self.result(&mut body, "offset")?,
            false => "vec3<f32>(0.0)".to_owned(),
        };
        body.lines.push((0, format!("return {offset};")));
        Ok((body, given))
    }

    fn result(&mut self, body: &mut Body, name: &str) -> Result<String, Fault> {
        let output = &self.def.output;
        let inputs = kind_of(crate::OUTPUT).map_or(&[][..], |kind| kind.inputs);
        match inputs.iter().find(|input| input.name == name) {
            Some(input) => self.input(body, output, name, input),
            None => fault(0, format!("has no `{name}`")),
        }
    }

    /// What an input of a node is, with as many numbers as it wants.
    fn input(
        &mut self,
        body: &mut Body,
        node: &'a Node,
        name: &str,
        input: &Input,
    ) -> Result<String, Fault> {
        let whole = self.widths.get(&node.id).copied().unwrap_or(1);
        let want = count(input.width).unwrap_or(whole);
        if let Some(wire) = node.wires.get(name) {
            let Some(from) = self.nodes.get(&wire.node).copied().filter(|n| n.id != 0) else {
                return fault(
                    node.id,
                    format!(
                        "`{name}` is connected to node {}, which is not there",
                        wire.node
                    ),
                );
            };
            let Some(port) = port(from, &wire.output) else {
                return fault(
                    node.id,
                    format!(
                        "`{name}` is connected to `{}` of node {}, which is not there",
                        wire.output, from.id
                    ),
                );
            };
            self.node(body, from)?;
            let whole = self.widths.get(&from.id).copied().unwrap_or(1);
            let have = gives(self.def, from, port, whole);
            let part = match (from.kind.as_str(), port.name) {
                ("parameter", "alpha") if !is_color(self.def, from) => {
                    return fault(from.id, "only a color has an alpha");
                }
                ("parameter", "out") if have < whole => ".xyz",
                _ => port.part,
            };
            return Ok(cast(format!("n{}{part}", from.id), have, want));
        }
        let numbers = match (node.set.get(name), input.usual) {
            (Some(value), _) if value.numbers().is_empty() => {
                return fault(node.id, format!("`{name}` needs a number"));
            }
            (Some(value), _) => value.numbers(),
            (None, Usual::Numbers(numbers)) => numbers,
            (None, Usual::Surface(text, _)) => return Ok(fill(node, text)),
            (None, Usual::Nothing) => return fault(node.id, format!("`{name}` needs a wire")),
        };
        let text = self.constant(node.id, name, numbers);
        Ok(cast(text, numbers.len(), want))
    }

    /// Numbers that stand in a node.
    fn constant(&mut self, node: u32, input: &str, numbers: &[f32]) -> String {
        if self.live {
            let slot = Slot::Field {
                node,
                input: input.to_owned(),
            };
            if let Some(place) = self.place(slot, numbers) {
                return read(place);
            }
        }
        let all: Vec<String> = numbers.iter().map(|number| literal(*number)).collect();
        match all.as_slice() {
            [one] => one.clone(),
            _ => format!("{}({})", type_of(all.len()), all.join(", ")),
        }
    }

    /// Room for numbers, unless there is none left.
    fn place(&mut self, slot: Slot, numbers: &[f32]) -> Option<Place> {
        if let Some((_, place)) = self.slots.iter().find(|(known, _)| *known == slot) {
            return Some(*place);
        }
        let count = numbers.len();
        // What stands in nodes leaves room for the parameters that come later.
        let needed = match slot {
            Slot::Parameter(_) => 0,
            Slot::Field { .. } => {
                let there = |name: &str| {
                    (self.slots.iter()).any(|(s, _)| matches!(s, Slot::Parameter(p) if p == name))
                };
                let left = self.def.parameters.iter();
                left.filter(|p| !p.kind.numbers().is_empty() && !there(&p.name))
                    .count()
            }
        };
        let free = self.taken.iter().position(|taken| taken + count <= 4);
        let row = match free {
            Some(row) => row,
            None if self.rows.len() + needed < MAX_ROWS => {
                self.rows.push([0.0; 4]);
                self.taken.push(0);
                self.rows.len() - 1
            }
            None => return None,
        };
        let first = self.taken[row];
        self.rows[row][first..first + count].copy_from_slice(numbers);
        self.taken[row] += count;
        let place = Place { row, first, count };
        self.slots.push((slot, place));
        Some(place)
    }

    /// Writes the line of a node, after those of all that it needs.
    fn node(&mut self, body: &mut Body, node: &'a Node) -> Result<(), Fault> {
        if body.done.contains(&node.id) {
            return Ok(());
        }
        if !body.doing.insert(node.id) {
            return fault(node.id, "its result goes back into itself");
        }
        let Some(kind) = kind_of(&node.kind) else {
            return fault(node.id, format!("there is no kind called `{}`", node.kind));
        };
        if body.stage == Stage::Points && !kind.points {
            return fault(
                node.id,
                format!(
                    "`{}` knows only pixels, so it cannot move the points of a model",
                    kind.title
                ),
            );
        }
        let line = match kind.word {
            "parameter" => self.parameter(node)?,
            "code" => self.call(body, node)?,
            _ => {
                let mut line = kind.code.to_owned();
                if kind.word == "surface" {
                    // One without depth has nothing of what that takes.
                    let depth = node.set.get("depth").map_or(&[][..], Value::numbers);
                    let none = depth.first().is_none_or(|metres| *metres <= 0.0);
                    if none && !self.live && !node.wires.contains_key("depth") {
                        line = line
                            .replace("_deep_", "_")
                            .replace(", at.view, {depth}", "");
                    } else {
                        self.deep.insert(node.id);
                    }
                }
                // The words of options first, since some of them are in what an input usually is.
                for option in kind.options {
                    let slot = format!("{{{}}}", option.name);
                    let stands = match option.choice {
                        Choice::Picture => {
                            let which = self.picture(node, option.name)?;
                            let of_three = ["color", "relief", "data"];
                            match of_three.iter().position(|name| *name == option.name) {
                                Some(at) => self.laid.entry(node.id).or_default()[at] = which,
                                None => {
                                    self.reads.insert(node.id, which);
                                }
                            }
                            which.to_string()
                        }
                        // Points of a model are too far apart for anybody to see that.
                        _ if option.name == "repeats" && body.stage == Stage::Points => {
                            "picture".to_owned()
                        }
                        _ => {
                            let stands = word_of(node, option.name);
                            if stands.is_empty() {
                                let given = node.text(option.name);
                                return fault(
                                    node.id,
                                    format!("`{}` cannot be `{given}`", option.name),
                                );
                            }
                            stands.to_owned()
                        }
                    };
                    line = line.replace(&slot, &stands);
                }
                for input in kind.inputs {
                    let value = self.input(body, node, input.name, input)?;
                    line = line.replace(&format!("{{{}}}", input.name), &value);
                }
                let whole = self.widths.get(&node.id).copied().unwrap_or(1);
                let (level, sharp) = match body.stage {
                    Stage::Pixels => ("", ""),
                    Stage::Points => ("_level", ", 0.0"),
                };
                line.replace("{any}", type_of(whole))
                    .replace("{count}", &whole.to_string())
                    .replace("{level}", level)
                    .replace("{sharp}", sharp)
            }
        };
        self.own |= kind.word == "own";
        self.relief |= matches!(kind.word, "own" | "relief");
        for need in kind.needs {
            self.need(need);
        }
        // Each model has a foot of its own.
        self.own |= kind.word == "edges";
        if node.text("repeats") == "no" && body.stage == Stage::Pixels {
            self.need("laying");
            self.untiled.extend(self.reads.get(&node.id));
        }
        body.lines
            .push((node.id, format!("let n{} = {line};", node.id)));
        body.doing.remove(&node.id);
        body.done.insert(node.id);
        Ok(())
    }

    fn need(&mut self, name: &'static str) {
        if self.parts.contains(&name) {
            return;
        }
        if let Some((_, needs)) = part(name) {
            for need in needs {
                self.need(need);
            }
        }
        self.parts.push(name);
    }

    fn parameter(&mut self, node: &Node) -> Result<String, Fault> {
        let name = node.text("name");
        let Some(parameter) = self.def.parameter(name) else {
            return fault(node.id, format!("there is no parameter called `{name}`"));
        };
        let numbers = parameter.kind.numbers();
        if numbers.is_empty() {
            return fault(
                node.id,
                format!("`{name}` is a picture, and needs a node that reads pictures"),
            );
        }
        match self.place(Slot::Parameter(name.to_owned()), numbers) {
            Some(place) => Ok(read(place)),
            None => fault(
                node.id,
                format!(
                    "there is only room for {} numbers as parameters",
                    MAX_ROWS * 4
                ),
            ),
        }
    }

    /// The number of the picture that one of a node's options names.
    fn picture(&mut self, node: &Node, option: &str) -> Result<usize, Fault> {
        let name = node.text(option);
        let relief =
            option == "relief" || matches!(node.kind.as_str(), "relief" | "triplanar_relief");
        let from = self.def.parameter(name).map(|parameter| &parameter.kind);
        let (parameter, of) = match from {
            Some(ParameterKind::Picture(picture)) => (Some(name.to_owned()), picture.clone()),
            Some(_) => return fault(node.id, format!("the parameter `{name}` is not a picture")),
            None if !name.is_empty() && !name.contains('.') => {
                return fault(
                    node.id,
                    format!("`{name}` is neither a parameter nor the path of a picture"),
                );
            }
            None => {
                let shows = match (relief, node.text("as")) {
                    (true, _) => As::Relief,
                    (_, "data") => As::Data,
                    _ if option == "data" => As::Data,
                    _ => As::Color,
                };
                let file = Some(name.to_owned()).filter(|name| !name.is_empty());
                let wrap = Wrap::Repeat;
                (None, PictureOf { file, shows, wrap })
            }
        };
        if relief != (of.shows == As::Relief) {
            return fault(
                node.id,
                match relief {
                    true => format!("`{name}` is not a relief, but this node bends light with it"),
                    false => format!("`{name}` is a relief, which only the relief nodes can read"),
                },
            );
        }
        let wanted = PictureUse {
            parameter,
            file: of.file,
            shows: of.shows,
            wrap: of.wrap,
            lengths: option == "relief",
        };
        if let Some(at) = self.pictures.iter().position(|known| *known == wanted) {
            return Ok(at);
        }
        if self.pictures.len() == MAX_PICTURES {
            return fault(
                node.id,
                format!("a material can have at most {MAX_PICTURES} pictures"),
            );
        }
        self.pictures.push(wanted);
        Ok(self.pictures.len() - 1)
    }

    /// The call of a function that somebody wrote.
    fn call(&mut self, body: &mut Body, node: &'a Node) -> Result<String, Fault> {
        let code = node.text("code");
        let pixels = ["dpdx", "dpdy", "fwidth"];
        if let Some(word) = pixels.iter().find(|word| code.contains(*word))
            && body.stage == Stage::Points
        {
            return fault(
                node.id,
                format!("`{word}` knows only pixels, so it cannot move the points of a model"),
            );
        }
        if let Err(text) = names_of(node) {
            return fault(node.id, text);
        }
        let mut all = vec!["at".to_owned()];
        for (name, input) in inputs_of(node) {
            all.push(self.input(body, node, &name, &input)?);
        }
        self.codes.insert(node.id);
        Ok(format!("graph_code_{}({})", node.id, all.join(", ")))
    }

    fn write_code(&self, id: u32, text: &mut Text) -> Result<(), Fault> {
        let node = self.nodes[&id];
        let code = node.text("code");
        if !closed(code) {
            return fault(id, "every { needs its }");
        }
        let takes = names_of(node).unwrap_or_default().into_iter();
        let takes: String = takes
            .map(|(name, width)| format!(", {name}: {}", type_of(count(width).unwrap_or(1))))
            .collect();
        let gives = type_of(self.widths.get(&id).copied().unwrap_or(1));
        text.put(
            Some(id),
            &format!("fn graph_code_{id}(at: At{takes}) -> {gives} {{"),
        );
        text.put(Some(id), code);
        text.put(Some(id), "}");
        Ok(())
    }
}

fn read(place: Place) -> String {
    let Place { row, first, count } = place;
    let parts = &"xyzw"[first..first + count];
    match count {
        4 => format!("values[{row}]"),
        _ => format!("values[{row}].{parts}"),
    }
}

/// Puts what options stand for into what an input usually is.
fn fill(node: &Node, text: &str) -> String {
    let mut text = text.to_owned();
    for option in kind_of(&node.kind).map_or(&[][..], |kind| kind.options) {
        let slot = format!("{{{}}}", option.name);
        if text.contains(&slot) {
            text = text.replace(&slot, word_of(node, option.name));
        }
    }
    text
}

/// Whether what somebody wrote stays inside its own function.
fn closed(code: &str) -> bool {
    let mut open = 0_i32;
    let mut rest = code;
    while let Some(next) = rest.chars().next() {
        if rest.starts_with("//") {
            rest = rest.split_once('\n').map_or("", |(_, rest)| rest);
            continue;
        }
        if rest.starts_with("/*") {
            match rest.split_once("*/") {
                Some((_, after)) => rest = after,
                None => return false,
            }
            continue;
        }
        match next {
            '{' => open += 1,
            '}' => open -= 1,
            _ => {}
        }
        if open < 0 {
            return false;
        }
        rest = &rest[next.len_utf8()..];
    }
    open == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Parameter, Wire};

    /// A node in a short form: number, kind, wires and values.
    type Short<'a> = (
        u32,
        &'a str,
        &'a [(&'a str, &'a str)],
        &'a [(&'a str, Value)],
    );

    fn wrong(nodes: &[Short]) -> String {
        compile(&def(nodes), false).unwrap_err().to_string()
    }

    fn def(nodes: &[Short]) -> MaterialDef {
        let mut def = MaterialDef::default();
        for (id, kind, wires, set) in nodes {
            let node = match id {
                0 => &mut def.output,
                _ => {
                    def.nodes.push(Node::new(*id, kind, [0.0; 2]));
                    def.nodes.last_mut().unwrap()
                }
            };
            for (input, from) in *wires {
                let (from, output) = from.split_once('.').unwrap_or((from, ""));
                let wire = Wire {
                    node: from.parse().unwrap(),
                    output: output.to_owned(),
                };
                node.wires.insert((*input).to_owned(), wire);
            }
            for (name, value) in *set {
                node.set.insert((*name).to_owned(), value.clone());
            }
        }
        def
    }

    fn text(text: &str) -> Value {
        Value::Text(text.to_owned())
    }

    fn number(name: &str, value: f32) -> Parameter {
        Parameter {
            name: name.to_owned(),
            about: String::new(),
            kind: ParameterKind::Number { value, range: None },
        }
    }

    #[test]
    fn only_what_an_output_needs_is_there() {
        let def = def(&[
            (1, "noise", &[], &[("style", text("cells"))]),
            (
                2,
                "mix",
                &[("share", "1.edge")],
                &[("b", Value::of(&[1.0, 0.5, 0.0]))],
            ),
            (3, "checker", &[], &[]),
            (0, "", &[("color", "2"), ("roughness", "2")], &[]),
        ]);
        let made = compile(&def, false).unwrap();
        let line = "let n1 = graph_cells(at.world * 1.0, 1.0, 0.5);";
        assert!(made.text.contains(line), "{}", made.text);
        let line = "let n2 = mix(vec3<f32>(0.0), vec3<f32>(1.0, 0.5, 0.0), n1.z);";
        assert!(made.text.contains(line), "{}", made.text);
        assert!(!made.text.contains("n3") && !made.text.contains("fn graph_checker"));
        assert!(
            made.text
                .contains("return Graph(n2, 1.0, 0.0, n2.x, at.normal,")
        );
        assert!(made.rows.is_empty() && !made.offset && !made.moves && !made.own);
        assert_eq!(widths(&def)[&2], 3);

        let at = made.text.lines().position(|line| line.contains("let n2"));
        assert_eq!(made.node_at(at.unwrap() + 1), Some(2));
    }

    #[test]
    fn numbers_that_change_have_a_place() {
        let mut def = def(&[
            (1, "parameter", &[], &[("name", text("rust"))]),
            (2, "parameter", &[], &[("name", text("paint"))]),
            (3, "multiply", &[("a", "1"), ("b", "2")], &[]),
            (0, "", &[("color", "3"), ("alpha", "2.alpha")], &[]),
        ]);
        def.blend = Blend::Blended;
        def.parameters = vec![
            number("rust", 0.25),
            number("nobody", 1.0),
            Parameter {
                name: "paint".to_owned(),
                about: String::new(),
                kind: ParameterKind::Color {
                    value: [0.1, 0.2, 0.3, 0.9],
                },
            },
        ];
        let made = compile(&def, false).unwrap();
        assert_eq!(made.rows, [[0.25, 0.0, 0.0, 0.0], [0.1, 0.2, 0.3, 0.9]]);
        assert!(
            made.text.contains("let n3 = (vec3<f32>(n1) * n2.xyz);"),
            "{}",
            made.text
        );
        assert!(made.text.contains("return Graph(n3, n2.w,"));
        assert_eq!(made.place("nobody"), None);
        let mut rows = made.rows.clone();
        assert!(made.put(&mut rows, "paint", &[1.0, 0.5, 0.0]));
        assert!(made.put(&mut rows, "rust", &[2.0]) && !made.put(&mut rows, "nobody", &[2.0]));
        assert_eq!(rows, [[2.0, 0.0, 0.0, 0.0], [1.0, 0.5, 0.0, 0.9]]);

        // For an editor, what stands in the nodes has a place too.
        let live = compile(&def, true).unwrap();
        assert!(
            live.text.contains("return Graph(n3, n2.w, values["),
            "{}",
            live.text
        );
        def.output
            .set
            .insert("metallic".to_owned(), Value::Number(0.7));
        let other = compile(&def, true).unwrap();
        assert!(other.text == live.text && other.rows != live.rows);
    }

    #[test]
    fn mistakes_name_their_node() {
        let circle = wrong(&[
            (1, "add", &[("a", "2")], &[]),
            (2, "add", &[("a", "1")], &[]),
            (0, "", &[("color", "1")], &[]),
        ]);
        assert_eq!(circle, "node 1: its result goes back into itself");
        let gone = wrong(&[(0, "", &[("color", "4")], &[])]);
        assert_eq!(
            gone,
            "the output: `color` is connected to node 4, which is not there"
        );
        let pixels = wrong(&[(1, "side", &[], &[]), (0, "", &[("offset", "1")], &[])]);
        assert!(
            pixels.starts_with("node 1: `Side` knows only pixels"),
            "{pixels}"
        );
        let nobody = wrong(&[
            (5, "parameter", &[], &[("name", text("rust"))]),
            (0, "", &[("color", "5")], &[]),
        ]);
        assert_eq!(nobody, "node 5: there is no parameter called `rust`");
        let open = wrong(&[
            (5, "code", &[], &[("code", text("return x; } // {"))]),
            (0, "", &[("color", "5")], &[]),
        ]);
        assert_eq!(open, "node 5: every { needs its }");
        let word = wrong(&[
            (5, "noise", &[], &[("style", text("loud"))]),
            (0, "", &[("color", "5")], &[]),
        ]);
        assert_eq!(word, "node 5: `style` cannot be `loud`");
        // Nobody asks for this one, so it does not matter.
        let unused = def(&[(5, "parameter", &[], &[("name", text("rust"))])]);
        assert!(compile(&unused, false).is_ok());
    }

    #[test]
    fn points_move_with_a_function_of_their_own() {
        let mut def = def(&[
            (
                1,
                "picture",
                &[],
                &[("picture", text("waves.png")), ("as", text("data"))],
            ),
            (2, "time", &[], &[]),
            (3, "multiply", &[("a", "1.r"), ("b", "2.wave")], &[]),
            (4, "own", &[], &[]),
            (
                0,
                "",
                &[("offset", "3"), ("color", "1"), ("normal", "4.normal")],
                &[],
            ),
        ]);
        def.blend = Blend::Own;
        let made = compile(&def, false).unwrap();
        let after = made.text.split("fn graph_offset").nth(1).unwrap();
        assert!(after.contains("picture_level_0(at.uv, 0.0)"), "{after}");
        assert!(made.text.contains("let n1 = picture_0(at.uv);"));
        assert!(made.offset && made.offset_moves && made.moves && made.own && made.relief);
        assert_eq!(made.pictures.len(), 1);
        assert_eq!(made.pictures[0].shows, As::Data);
        // The passes for depth ask the model for its holes.
        assert!(
            made.text
                .contains("fn graph_alpha(at: At) -> f32 {\n    return own_material(at).color.w;")
        );
    }

    #[test]
    fn own_code_is_a_function() {
        let def = def(&[
            (1, "position", &[], &[]),
            (
                2,
                "code",
                &[("p", "1"), ("k", "1.y")],
                &[
                    ("takes", text("p vector, k number")),
                    ("gives", text("vector")),
                    ("code", text("let q = p * k;\nreturn q; // }")),
                ],
            ),
            (0, "", &[("color", "2")], &[]),
        ]);
        let made = compile(&def, false).unwrap();
        let head = "fn graph_code_2(at: At, p: vec3<f32>, k: f32) -> vec3<f32> {";
        assert!(made.text.contains(head), "{}", made.text);
        assert!(made.text.contains("let n2 = graph_code_2(at, n1, n1.y);"));
        let line = made.text.lines().position(|line| line.starts_with("let q"));
        assert_eq!(made.node_at(line.unwrap() + 1), Some(2));
    }

    #[test]
    fn numbers_can_be_read_back() {
        for (number, text) in [
            (1.0, "1.0"),
            (-0.5, "(-0.5)"),
            (1e-7, "1e-7"),
            (f32::NAN, "0.0"),
        ] {
            assert_eq!(literal(number), text);
        }
        assert_eq!(cast("a".to_owned(), 3, 4), "vec4<f32>(a, 1.0)");
        assert_eq!(cast("a".to_owned(), 4, 2), "a.xy");
        assert_eq!(cast("a".to_owned(), 1, 2), "vec2<f32>(a)");
    }
}
