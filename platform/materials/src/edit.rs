//! What an editor does with nodes, so that whatever comes out of it still fits together.

use std::collections::{BTreeMap, BTreeSet};

use crate::def::{MaterialDef, Node, ParameterKind, Value, Wire};
use crate::kinds::{inputs_of, kind_of, outputs_of};

impl MaterialDef {
    /// A number that no node has.
    pub fn free_id(&self) -> u32 {
        self.nodes.iter().map(|node| node.id).max().unwrap_or(0) + 1
    }

    /// Adds a node, and gives its number.
    pub fn add(&mut self, kind: &str, at: [f32; 2]) -> u32 {
        let id = self.free_id();
        self.nodes.push(Node::new(id, kind, at));
        id
    }

    /// Whether something goes from one node to another along the wires.
    pub fn leads_to(&self, from: u32, to: u32) -> bool {
        let nodes: BTreeMap<u32, &Node> = self.all().map(|node| (node.id, node)).collect();
        let mut seen = BTreeSet::new();
        let mut open = vec![to];
        while let Some(id) = open.pop() {
            if id == from {
                return true;
            }
            if seen.insert(id)
                && let Some(node) = nodes.get(&id)
            {
                open.extend(node.wires.values().map(|wire| wire.node));
            }
        }
        false
    }

    /// Connects an output with an input. What was connected to that input before no longer is.
    pub fn connect(&mut self, wire: Wire, to: u32, input: &str) -> Result<(), String> {
        let from = self.node(wire.node).filter(|node| node.id != 0);
        let from = from.ok_or_else(|| format!("there is no node {}", wire.node))?;
        let there = |name: &str| name.is_empty() || name == wire.output;
        if !wire.output.is_empty() && !outputs_of(from).iter().any(|port| there(port.name)) {
            return Err(format!("`{}` has no `{}`", from.title(), wire.output));
        }
        let node = self
            .node(to)
            .ok_or_else(|| format!("there is no node {to}"))?;
        if !inputs_of(node).iter().any(|(name, _)| name == input) {
            return Err(format!("`{}` has no `{input}`", node.title()));
        }
        if self.leads_to(to, wire.node) {
            return Err(format!(
                "the result of `{}` would go back into itself",
                node.title()
            ));
        }
        if let Some(node) = self.node_mut(to) {
            node.wires.insert(input.to_owned(), wire);
        }
        Ok(())
    }

    /// Takes nodes away with their wires. The output stays.
    pub fn remove(&mut self, ids: &BTreeSet<u32>) {
        self.nodes.retain(|node| !ids.contains(&node.id));
        for node in std::iter::once(&mut self.output).chain(&mut self.nodes) {
            node.wires
                .retain(|_, wire| wire.node == 0 || !ids.contains(&wire.node));
        }
    }

    /// Only some of the nodes, with their parameters: what somebody copies.
    pub fn part(&self, ids: &BTreeSet<u32>) -> Self {
        let nodes: Vec<Node> = (self.nodes.iter())
            .filter(|node| ids.contains(&node.id))
            .cloned()
            .collect();
        let asked: BTreeSet<&str> = (nodes.iter())
            .flat_map(|node| [node.text("name"), node.text("picture")])
            .collect();
        let parameters = self.parameters.iter();
        Self {
            parameters: parameters
                .filter(|parameter| asked.contains(parameter.name.as_str()))
                .cloned()
                .collect(),
            nodes,
            ..Self::default()
        }
    }

    /// Adds the nodes of another one as new ones, moved by some way, and gives their numbers.
    /// Wires from nodes that did not come along stay if there is such a node here. Parameters come
    /// along unless there is one of the same name.
    pub fn paste(&mut self, part: &Self, by: [f32; 2]) -> Vec<u32> {
        let mut free = self.free_id();
        let mut new = BTreeMap::new();
        for node in &part.nodes {
            new.insert(node.id, free);
            free += 1;
        }
        let there: BTreeSet<u32> = self.nodes.iter().map(|node| node.id).collect();
        for node in &part.nodes {
            let mut node = node.clone();
            node.id = new[&node.id];
            node.at = [node.at[0] + by[0], node.at[1] + by[1]];
            node.wires.retain(|_, wire| match new.get(&wire.node) {
                Some(id) => {
                    wire.node = *id;
                    true
                }
                None => there.contains(&wire.node),
            });
            self.nodes.push(node);
        }
        for parameter in &part.parameters {
            if self.parameter(&parameter.name).is_none() {
                self.parameters.push(parameter.clone());
            }
        }
        new.into_values().collect()
    }

    /// Gives a parameter another name, also in the nodes that read it.
    pub fn rename(&mut self, old: &str, new: &str) -> Result<(), String> {
        if old == new {
            return Ok(());
        }
        if new.is_empty() || new.trim() != new || new.contains([':', '\n', '.']) {
            return Err(format!("a parameter cannot be called `{new}`"));
        }
        if self.parameter(new).is_some() {
            return Err(format!("there is already a parameter called `{new}`"));
        }
        for parameter in &mut self.parameters {
            if parameter.name == old {
                new.clone_into(&mut parameter.name);
            }
        }
        for node in &mut self.nodes {
            let option = match node.kind.as_str() {
                "parameter" => "name",
                _ => "picture",
            };
            if let Some(Value::Text(text)) = node.set.get_mut(option)
                && text == old
            {
                new.clone_into(text);
            }
        }
        Ok(())
    }

    /// The same, but with what an instance says about parameters. Gives what it did not know.
    pub fn give(&mut self, values: &BTreeMap<String, Value>) -> Vec<String> {
        let mut wrong = Vec::new();
        for (name, value) in values {
            let parameter = self.parameters.iter_mut().find(|p| p.name == *name);
            let done = parameter.is_some_and(|parameter| parameter.kind.give(value));
            if !done {
                wrong.push(name.clone());
            }
        }
        wrong
    }

    /// A material that only shows what one output of a node has, to look at it.
    pub fn showing(&self, wire: Wire) -> Self {
        let mut def = self.clone();
        def.unlit = true;
        def.blend = crate::Blend::Solid;
        def.output.set.clear();
        def.output.wires.retain(|name, _| name == "offset");
        def.output.wires.insert("color".to_owned(), wire);
        def
    }
}

impl ParameterKind {
    /// Takes a value if it is of the right kind. One number is a gray, and three are a colour that
    /// covers as much as before.
    pub fn give(&mut self, value: &Value) -> bool {
        let numbers = value.numbers();
        match (self, numbers) {
            (Self::Number { value, .. }, [number]) => *value = *number,
            (Self::Color { value }, [gray]) => value[..3].fill(*gray),
            (Self::Color { value }, [_, _, _] | [_, _, _, _]) => {
                value[..numbers.len()].copy_from_slice(numbers);
            }
            (Self::Vector { value }, [one]) => value.fill(*one),
            (Self::Vector { value }, [x, y, z]) => *value = [*x, *y, *z],
            (Self::Picture(picture), []) => {
                let Some(path) = value.text() else {
                    return false;
                };
                picture.file = Some(path.to_owned()).filter(|path| !path.is_empty());
            }
            _ => return false,
        }
        true
    }
}

impl Node {
    /// Whether an input has something: a wire, or a value that is not the usual one.
    pub fn is_given(&self, input: &str) -> bool {
        self.wires.contains_key(input) || self.set.contains_key(input)
    }

    /// What people call one of its outputs.
    pub fn output_title(&self, output: &str) -> &'static str {
        let ports = kind_of(&self.kind).map_or(&[][..], |kind| kind.outputs);
        let port = match output {
            "" => ports.first(),
            _ => ports.iter().find(|port| port.name == output),
        };
        port.map_or("", |port| port.title)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Parameter;

    fn wire(node: u32, output: &str) -> Wire {
        Wire {
            node,
            output: output.to_owned(),
        }
    }

    #[test]
    fn wires_only_go_where_they_can() {
        let mut def = MaterialDef::default();
        let noise = def.add("noise", [0.0; 2]);
        let mix = def.add("mix", [200.0, 0.0]);
        def.connect(wire(noise, "edge"), mix, "share").unwrap();
        def.connect(wire(mix, ""), 0, "color").unwrap();
        assert!(def.leads_to(noise, 0) && !def.leads_to(0, noise));
        let wrong = def.connect(wire(mix, ""), noise, "scale").unwrap_err();
        assert!(wrong.contains("back into itself"), "{wrong}");
        assert!(def.connect(wire(mix, ""), mix, "a").is_err());
        assert!(def.connect(wire(noise, "nose"), mix, "a").is_err());
        assert!(def.connect(wire(noise, ""), mix, "c").is_err());
        assert!(def.connect(wire(0, ""), mix, "a").is_err());

        let new = def.paste(&def.part(&[noise, mix].into()), [10.0, 20.0]);
        assert_eq!(new, [3, 4]);
        assert_eq!(def.node(4).unwrap().wires["share"], wire(3, "edge"));
        assert_eq!(def.node(4).unwrap().at, [210.0, 20.0]);
        // Alone it goes on reading what the first one read.
        let new = def.paste(&def.part(&[mix].into()), [0.0; 2]);
        assert_eq!(def.node(new[0]).unwrap().wires["share"], wire(1, "edge"));

        def.remove(&[mix, 0].into());
        assert!(def.output.wires.is_empty() && def.node(mix).is_none());
    }

    #[test]
    fn a_parameter_keeps_its_nodes() {
        let mut def = MaterialDef::default();
        def.parameters.push(Parameter {
            name: "rust".to_owned(),
            about: String::new(),
            kind: ParameterKind::Color { value: [0.5; 4] },
        });
        let id = def.add("parameter", [0.0; 2]);
        let name = Value::Text("rust".to_owned());
        def.node_mut(id)
            .unwrap()
            .set
            .insert("name".to_owned(), name);
        def.rename("rust", "old iron").unwrap();
        assert_eq!(def.node(id).unwrap().text("name"), "old iron");
        assert!(def.rename("old iron", "").is_err());

        let values = [
            ("old iron".to_owned(), Value::of(&[1.0, 0.0, 0.0])),
            ("nobody".to_owned(), Value::Number(1.0)),
        ];
        assert_eq!(def.give(&values.into()), ["nobody"]);
        assert_eq!(def.parameters[0].kind.numbers(), [1.0, 0.0, 0.0, 0.5]);
    }
}
