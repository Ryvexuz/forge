//! Screens that somebody made in an editor, as they are kept in files.

use std::collections::{BTreeMap, BTreeSet};

use crate::make::{Part, Values, is_state, state_props};
use crate::node::{Kind, Node, Span};
use crate::ui::Options;
use crate::value::Value;

/// Most parts of one screen, and how deep they lie in each other.
pub const MAX_PARTS: usize = 5_000;
pub const MAX_DEPTH: usize = 48;

/// A piece of a label with a look of its own.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PieceDef {
    pub text: String,
    pub values: Values,
}

/// Looks that several parts of a screen share.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LookDef {
    pub values: Values,
    /// `hover`, `enter` and the like.
    pub states: BTreeMap<String, Values>,
}

/// A part with everything in it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PartDef {
    /// For editors, to know a part again when others come and go. It is not in the file.
    pub id: u32,
    pub part: Part,
    /// What scripts call it. No other part of the screen has the same. It may be empty.
    pub name: String,
    /// One of [`ScreenDef::looks`], or empty.
    pub look: String,
    /// Of a label.
    pub text: Vec<PieceDef>,
    pub values: Values,
    pub states: BTreeMap<String, Values>,
    pub children: Vec<PartDef>,
}

/// A screen: a menu, a display, a window or a piece of one.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ScreenDef {
    pub layer: i32,
    pub modal: bool,
    pub looks: BTreeMap<String, LookDef>,
    pub root: PartDef,
}

/// What a file is for that a screen names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum FileUse {
    Picture,
    Font,
}

impl PartDef {
    pub fn new(part: Part) -> Self {
        Self {
            part,
            ..Self::default()
        }
    }

    pub fn label(text: &str) -> Self {
        Self {
            text: vec![PieceDef {
                text: text.to_owned(),
                values: Values::new(),
            }],
            ..Self::new(Part::Label)
        }
    }

    #[must_use]
    pub fn named(mut self, name: &str) -> Self {
        self.name = name.to_owned();
        self
    }

    #[must_use]
    pub fn with(mut self, name: &str, value: impl Into<Value>) -> Self {
        self.values.insert(name.to_owned(), value.into());
        self
    }

    #[must_use]
    pub fn holding(mut self, children: impl IntoIterator<Item = Self>) -> Self {
        self.children.extend(children);
        self
    }

    /// The part at the end of `path`, which counts the children from 0.
    pub fn at(&self, path: &[usize]) -> Option<&Self> {
        path.iter()
            .try_fold(self, |part, &child| part.children.get(child))
    }

    pub fn at_mut(&mut self, path: &[usize]) -> Option<&mut Self> {
        path.iter()
            .try_fold(self, |part, &child| part.children.get_mut(child))
    }

    /// Calls `with` for this part and all in it, from the outside to the inside.
    pub fn walk<'a>(&'a self, with: &mut dyn FnMut(&[usize], &'a Self)) {
        fn go<'a>(
            part: &'a PartDef,
            path: &mut Vec<usize>,
            with: &mut dyn FnMut(&[usize], &'a PartDef),
        ) {
            with(path, part);
            for (at, child) in part.children.iter().enumerate() {
                path.push(at);
                go(child, path, with);
                path.pop();
            }
        }
        go(self, &mut Vec::new(), with);
    }

    pub fn walk_mut(&mut self, with: &mut dyn FnMut(&mut Self)) {
        with(self);
        for child in &mut self.children {
            child.walk_mut(with);
        }
    }

    fn title(&self) -> String {
        match &*self.name {
            "" => self.part.word().to_owned(),
            name => format!("{} `{name}`", self.part.word()),
        }
    }
}

impl From<f32> for Value {
    fn from(value: f32) -> Self {
        Self::Number(value)
    }
}

impl From<bool> for Value {
    fn from(value: bool) -> Self {
        Self::Flag(value)
    }
}

impl From<&str> for Value {
    fn from(value: &str) -> Self {
        Self::Text(value.to_owned())
    }
}

impl<const N: usize> From<[f32; N]> for Value {
    fn from(value: [f32; N]) -> Self {
        Self::List(value.map(Self::Number).to_vec())
    }
}

impl ScreenDef {
    pub fn options(&self) -> Options {
        Options {
            layer: self.layer,
            modal: self.modal,
            placed: false,
        }
    }

    /// Values and looks in states, with those of the shared look below its own.
    pub fn looks_of(&self, part: &PartDef) -> (Values, BTreeMap<String, Values>) {
        let shared = self.looks.get(&part.look);
        let (mut values, mut states) = match shared {
            Some(look) => (look.values.clone(), look.states.clone()),
            None => Default::default(),
        };
        values.extend(part.values.clone());
        for (state, own) in &part.states {
            let below = states.entry(state.clone()).or_default();
            below.extend(own.clone());
        }
        (values, states)
    }

    /// The screen for [`crate::Ui::show`]. The names of the parts are their keys.
    pub fn node(&self) -> Result<Node, String> {
        for (name, look) in &self.looks {
            let inside = |e| format!("in the look `{name}`: {e}");
            check_look(look).map_err(inside)?;
        }
        let mut names = BTreeSet::new();
        self.make(&self.root, 0, &mut names, &mut 0)
    }

    /// Says what is wrong with it, if something is.
    pub fn check(&self) -> Result<(), String> {
        self.node().map(|_| ())
    }

    fn make<'a>(
        &self,
        part: &'a PartDef,
        depth: usize,
        names: &mut BTreeSet<&'a str>,
        count: &mut usize,
    ) -> Result<Node, String> {
        *count += 1;
        if *count > MAX_PARTS || depth > MAX_DEPTH {
            return Err(format!(
                "the screen is too large: at most {MAX_PARTS} parts and {MAX_DEPTH} levels"
            ));
        }
        let inside = |e: String| format!("in the {}: {e}", part.title());
        if !part.name.is_empty() && !names.insert(&part.name) {
            return Err(format!("two parts are called `{}`", part.name));
        }
        let mut node = self.make_alone(part).map_err(inside)?;
        for child in &part.children {
            let child = self.make(child, depth + 1, names, count).map_err(inside)?;
            node.children.push(child);
        }
        Ok(node)
    }

    /// A part without its children.
    fn make_alone(&self, part: &PartDef) -> Result<Node, String> {
        if !part.look.is_empty() && !self.looks.contains_key(&part.look) {
            return Err(format!("there is no look `{}`", part.look));
        }
        if !part.children.is_empty() && !part.part.holds() {
            return Err("nothing can be inside".to_owned());
        }
        if !part.text.is_empty() && part.part != Part::Label {
            return Err("only a label has text pieces".to_owned());
        }
        let (mut values, states) = self.looks_of(part);
        let own = (part.part.own().iter())
            .filter_map(|name| values.remove_entry(*name))
            .collect();
        let mut node = Node::make(part.part, &own)?;
        if let Kind::Text(spans) = &mut node.kind {
            let pieces = part.text.iter();
            let pieces = pieces.map(|piece| Span::make(piece.text.clone(), &piece.values));
            *spans = pieces.collect::<Result<_, _>>()?;
        }
        for (name, value) in &values {
            node.set(part.part, name, value)?;
        }
        for (state, values) in &states {
            if !node.set_state(state, state_props(state, values)?) {
                return Err(format!("there is no state `{state}`"));
            }
        }
        node.key = (!part.name.is_empty()).then(|| part.name.clone());
        Ok(node)
    }

    /// Calls `with` for every file that the screen names, so that it can name another.
    pub fn files_mut(
        &mut self,
        with: &mut dyn FnMut(FileUse, &mut String) -> Result<(), String>,
    ) -> Result<(), String> {
        let mut problem = Ok(());
        let mut look = |values: &mut Values, picture: bool| {
            for (name, what) in [("picture", FileUse::Picture), ("font", FileUse::Font)] {
                if what == FileUse::Picture && !picture {
                    continue;
                }
                if let Some(Value::Text(file)) = values.get_mut(name)
                    && !file.is_empty()
                    && problem.is_ok()
                {
                    problem = with(what, file);
                }
            }
        };
        for shared in self.looks.values_mut() {
            look(&mut shared.values, false);
            shared.states.values_mut().for_each(|v| look(v, false));
        }
        self.root.walk_mut(&mut |part| {
            look(&mut part.values, part.part == Part::Image);
            part.states.values_mut().for_each(|v| look(v, false));
            part.text
                .iter_mut()
                .for_each(|p| look(&mut p.values, false));
        });
        problem
    }

    /// The files that the screen names, without repeats.
    pub fn files(&self) -> BTreeSet<(FileUse, String)> {
        let mut files = BTreeSet::new();
        let seen = self.clone().files_mut(&mut |what, file| {
            files.insert((what, file.clone()));
            Ok(())
        });
        debug_assert!(seen.is_ok(), "nothing is refused");
        files
    }
}

/// A shared look has only what all parts can have.
fn check_look(look: &LookDef) -> Result<(), String> {
    let mut node = Node::default();
    for (name, value) in &look.values {
        node.set(Part::Column, name, value)
            .map_err(|e| e.replacen("a column has", "a look has", 1))?;
    }
    for (state, values) in &look.states {
        if !is_state(state) {
            return Err(format!("there is no state `{state}`"));
        }
        state_props(state, values)?;
    }
    Ok(())
}
