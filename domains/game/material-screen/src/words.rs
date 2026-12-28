//! What nodes and their values are called.

use materials::{
    Choice, Input, MaterialDef, Node, Parameter, ParameterKind, Usual, Value, Wire, inputs_of,
    kind_of,
};
use studio_ui::Color32;
use studio_ui::egui::Rgba;

/// What people call a node. A parameter goes by its own name.
pub fn title(node: &Node) -> String {
    match node.text("name") {
        name if node.kind == "parameter" && node.name.is_empty() && !name.is_empty() => {
            name.to_owned()
        }
        _ => node.title().to_owned(),
    }
}

/// The same, but no other node is called like that.
pub fn full_title(node: &Node) -> String {
    match node.id {
        0 => title(node),
        id => format!("{} {id}", title(node)),
    }
}

/// An output of a node, for a list of all of them.
pub fn wire(def: &MaterialDef, wire: &Wire) -> String {
    let Some(node) = def.node(wire.node) else {
        return format!("node {}, which is gone", wire.node);
    };
    format!("{} · {}", full_title(node), node.output_title(&wire.output))
}

pub fn input_title<'a>(name: &'a str, input: &Input) -> &'a str {
    if input.title.is_empty() {
        name
    } else {
        input.title
    }
}

/// The numbers that an input has without a wire. Nothing for one that is something else then.
pub fn numbers<'a>(node: &'a Node, name: &str, input: &'a Input) -> Option<&'a [f32]> {
    match (node.set.get(name).map(Value::numbers), input.usual) {
        (Some(set), _) if !set.is_empty() => Some(set),
        (_, Usual::Numbers(usual)) => Some(usual),
        _ => None,
    }
}

pub fn list(numbers: &[f32]) -> String {
    let short = |v: &f32| format!("{}", (f64::from(*v) * 1000.0).round() / 1000.0);
    let all: Vec<String> = numbers.iter().map(short).collect();
    all.join(", ")
}

/// Linear light as a colour of the screen.
pub fn shade(rgb: &[f32]) -> Color32 {
    let at = |i: usize| rgb.get(i).or(rgb.first()).copied().unwrap_or(0.0);
    Rgba::from_rgb(at(0).min(1.0), at(1).min(1.0), at(2).min(1.0)).into()
}

/// What is chosen in a node, or what its parameter is now.
pub fn below(def: &MaterialDef, node: &Node) -> String {
    let options = kind_of(&node.kind).map_or(&[][..], |kind| kind.options);
    let parts = options.iter().filter_map(|option| {
        let text = node.text(option.name);
        Some(match option.choice {
            Choice::Words(_) => text.to_owned(),
            Choice::Parameter => value(def.parameter(text)),
            Choice::Picture if text.is_empty() => "no picture".to_owned(),
            Choice::Picture => file_name(text).to_owned(),
            Choice::Code => return None,
            Choice::Names => {
                let names = inputs_of(node).into_iter().map(|(name, _)| name);
                names.collect::<Vec<_>>().join(", ")
            }
        })
    });
    let parts: Vec<String> = parts.filter(|part| !part.is_empty()).collect();
    parts.join(" · ")
}

fn value(parameter: Option<&Parameter>) -> String {
    match parameter.map(|parameter| &parameter.kind) {
        None => "choose a parameter".to_owned(),
        Some(ParameterKind::Picture(_)) => "is a picture".to_owned(),
        Some(kind) => list(kind.numbers()),
    }
}

pub fn file_name(path: &str) -> &str {
    path.rsplit_once('/').map_or(path, |(_, name)| name)
}
