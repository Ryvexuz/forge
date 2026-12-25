//! Whether a mind makes sense.

use crate::def::{Again, Does, Goal, MindDef, NodeDef, Value};
use crate::test::is_name;

/// How many levels of nodes there can be in one file.
const MAX_DEPTH: usize = 64;

fn within(name: &str, value: f32, low: f32, high: f32) -> Result<(), String> {
    match value {
        v if v >= low && v <= high => Ok(()),
        _ => Err(format!("`{name}`: needs {low} to {high}")),
    }
}

fn named(field: &str, name: &str) -> Result<(), String> {
    match is_name(name) {
        true => Ok(()),
        false => Err(format!("`{field}`: needs a name of letters, digits and _")),
    }
}

fn filled(field: &str, text: &str) -> Result<(), String> {
    match text.trim().is_empty() {
        true => Err(format!("`{field}` is empty")),
        false => Ok(()),
    }
}

fn goal(field: &str, goal: &Goal) -> Result<(), String> {
    match goal {
        Goal::Key(key) => named(field, key),
        Goal::Point(_) => Ok(()),
    }
}

fn known(value: &Option<Value>) -> Result<(), String> {
    match value {
        Some(Value::Entity(_)) => Err("`value`: a file cannot name an entity".into()),
        _ => Ok(()),
    }
}

impl NodeDef {
    /// What people see: its own name, or what it does.
    pub fn title(&self) -> String {
        if !self.name.is_empty() {
            return self.name.clone();
        }
        let goal = |goal: &Goal| match goal {
            Goal::Key(key) => key.clone(),
            Goal::Point(at) => format!("{} {} {}", at.x, at.y, at.z),
        };
        match &self.does {
            Does::First { .. } => "First that can".into(),
            Does::All { .. } => "One after the other".into(),
            Does::Random { .. } => "One by chance".into(),
            Does::Best { .. } => "The best one".into(),
            Does::Together { .. } => "Together".into(),
            Does::Mind { file } => {
                let name = file.rsplit('/').next().unwrap_or(file);
                name.strip_suffix(".bsmind").unwrap_or(name).to_owned()
            }
            Does::Wait { seconds, spread } if *spread > 0.0 => {
                format!(
                    "Wait {} to {} s",
                    (seconds - spread).max(0.0),
                    seconds + spread
                )
            }
            Does::Wait { seconds, .. } => format!("Wait {seconds} s"),
            Does::Go { to, away, .. } if *away > 0.0 => format!("Go away from {}", goal(to)),
            Does::Go { to, .. } => format!("Go to {}", goal(to)),
            Does::Face { to, .. } => format!("Turn to {}", goal(to)),
            Does::Animate { name, .. } => format!("Animate {name}"),
            Does::Play { clip, .. } => format!("Play {clip}"),
            Does::Sound { sound } => format!("Sound {sound}"),
            Does::Set { key, value: None } => format!("Forget {key}"),
            Does::Set { key, .. } => format!("Remember {key}"),
            Does::Tell {
                event, to: None, ..
            } => format!("Tell {event}"),
            Does::Tell {
                event,
                to: Some(to),
                ..
            } => format!("Tell {to} {event}"),
            Does::Task { task, .. } => format!("Task {task}"),
            Does::Find { key, .. } => format!("Find {key}"),
            Does::Nothing => "Nothing".into(),
        }
    }

    fn check(&self, depth: usize) -> Result<(), String> {
        if depth > MAX_DEPTH {
            return Err(format!("more than {MAX_DEPTH} levels"));
        }
        self.own().map_err(|e| format!("{}: {e}", self.title()))?;
        self.children()
            .iter()
            .try_for_each(|child| child.check(depth + 1))
    }

    /// Everything but the children.
    fn own(&self) -> Result<(), String> {
        const DAY: f32 = 86_400.0;
        within("chance", self.chance, 0.0, 1.0)?;
        within("cooldown", self.cooldown, 0.0, DAY)?;
        within("limit", self.limit, 0.0, DAY)?;
        if matches!(self.again, Again::Times(0 | 1)) {
            return Err("`again`: needs a number from 2".into());
        }
        for service in &self.during {
            within("every", service.every, 0.02, DAY)?;
            named("task", &service.task)?;
        }
        match &self.does {
            Does::First { .. } | Does::All { .. } | Does::Together { .. } | Does::Nothing => Ok(()),
            Does::Random { children, weights } => {
                if !weights.is_empty() && weights.len() != children.len() {
                    return Err("`weights`: needs one for each child, or none".into());
                }
                if !weights.is_empty() && weights.iter().all(|weight| *weight == 0.0) {
                    return Err("`weights`: one of them needs to be more than 0".into());
                }
                (weights.iter()).try_for_each(|weight| within("weights", *weight, 0.0, 1000.0))
            }
            Does::Best {
                children,
                scores,
                loyal,
            } => {
                within("loyal", *loyal, 0.0, 1.0)?;
                if scores.len() != children.len() {
                    return Err("`scores`: needs a list for each child".into());
                }
                let mut all = scores.iter().flatten();
                match all.any(|score| score.from == score.to) {
                    true => Err("`scores`: `from` and `to` need to differ".into()),
                    false => Ok(()),
                }
            }
            Does::Mind { file } => filled("file", file),
            Does::Wait { seconds, spread } => {
                within("seconds", *seconds, 0.0, DAY)?;
                within("spread", *spread, 0.0, DAY)
            }
            Does::Go {
                to,
                near,
                speed,
                away,
            } => {
                goal("to", to)?;
                within("near", *near, 0.0, 1000.0)?;
                within("away", *away, 0.0, 1000.0)?;
                within("speed", speed.unwrap_or(1.0), 0.01, 1000.0)
            }
            Does::Face {
                to,
                within: by,
                speed,
            } => {
                goal("to", to)?;
                within("within", *by, 0.1, 180.0)?;
                within("speed", *speed, 1.0, 100_000.0)
            }
            Does::Animate { name, value } => {
                filled("parameter", name)?;
                match value {
                    None | Some(Value::Bool(_) | Value::Number(_)) => Ok(()),
                    _ => Err("`value`: needs a number, true or false".into()),
                }
            }
            Does::Play { clip, blend } => {
                filled("clip", clip)?;
                within("blend", *blend, 0.0, 10.0)
            }
            Does::Sound { sound } => filled("sound", sound),
            Does::Set { key, value } => {
                named("key", key)?;
                known(value)
            }
            Does::Tell { event, value, to } => {
                filled("event", event)?;
                to.as_ref().map_or(Ok(()), |to| named("to", to))?;
                known(value)
            }
            Does::Task { task, with } => {
                named("task", task)?;
                known(with)
            }
            Does::Find { key, spots } => {
                named("key", key)?;
                spots.check()
            }
        }
    }
}

impl MindDef {
    pub fn check(&self) -> Result<(), String> {
        self.root.check(0)
    }

    /// The files of other minds that it goes on in.
    pub fn files(&self) -> Vec<&str> {
        fn look<'a>(node: &'a NodeDef, out: &mut Vec<&'a str>) {
            if let Does::Mind { file } = &node.does {
                out.push(file);
            }
            node.children().iter().for_each(|child| look(child, out));
        }
        let mut out = Vec::new();
        look(&self.root, &mut out);
        out
    }
}
