//! What a script that stands still has in its hands: the functions that called each other, their
//! values, and expressions that somebody watches.

use std::borrow::Cow;
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};

use game_script::EntityId;
use game_script::debug::{Frame, Go, Inside, Shown, Why};
use studio_ui::controls::button::{Button, checkbox};
use studio_ui::controls::parts;
use studio_ui::controls::text::TextField;
use studio_ui::controls::tree::{Tree, TreeChange, TreeSource, TreeState};
use studio_ui::egui::{Key, Label, ScrollArea};
use studio_ui::{Icon, Palette, RichText, Ui, theme};

/// Functions that show at once. The others can be scrolled to.
const CALLS: usize = 6;

/// A script that stands still.
#[derive(Clone, Debug)]
pub struct Halt {
    pub why: Why,
    pub entity: EntityId,
    /// What the object is called.
    pub name: String,
    /// The innermost first. There is at least one.
    pub frames: Vec<Frame>,
}

/// Something to ask about a script that stands still.
#[derive(Clone, Debug)]
pub enum Question {
    Locals(Frame),
    Outer(Frame),
    Globals(Frame),
    Inside(Inside),
    Value(Frame, String),
}

/// Who answers.
pub type Tell<'a> = &'a mut dyn FnMut(Question) -> Result<Vec<Shown>, String>;

/// What the person wants.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Wanted {
    Go(Go),
    /// See the line of the chosen function.
    See,
}

struct Node {
    parent: Option<u64>,
    label: String,
    icon: Option<Icon>,
    /// What is inside can be asked for.
    inside: Option<Inside>,
    /// It is one of the watched expressions.
    watched: Option<usize>,
    /// Known once somebody wants to see them.
    children: Option<Vec<u64>>,
}

/// The values, as a tree. Their keys are made of their names, so what is open stays open from one
/// line to the next.
#[derive(Default)]
struct Values {
    top: Vec<u64>,
    nodes: HashMap<u64, Node>,
    revision: u64,
}

fn key_of(parent: Option<u64>, name: &str, place: usize) -> u64 {
    let mut hasher = DefaultHasher::new();
    (parent, name, place).hash(&mut hasher);
    hasher.finish()
}

fn label(shown: &Shown) -> String {
    if shown.text.is_empty() {
        shown.name.clone()
    } else {
        format!("{} = {}", shown.name, shown.text)
    }
}

impl Values {
    fn clear(&mut self) {
        self.top.clear();
        self.nodes.clear();
        self.revision += 1;
    }

    fn add(&mut self, parent: Option<u64>, name: &str, node: Node) -> u64 {
        // Two of the same name cannot be told apart by it.
        let mut key = key_of(parent, name, 0);
        let mut place = 0;
        while self.nodes.contains_key(&key) {
            place += 1;
            key = key_of(parent, name, place);
        }
        self.nodes.insert(key, node);
        key
    }

    fn section(&mut self, title: &str, children: Vec<Shown>) {
        let node = Node {
            parent: None,
            label: title.to_owned(),
            icon: Some(Icon::Folder),
            inside: None,
            watched: None,
            children: None,
        };
        let key = self.add(None, title, node);
        self.top.push(key);
        self.fill(key, children);
    }

    fn fill(&mut self, parent: u64, children: Vec<Shown>) {
        let keys = children.into_iter().map(|shown| {
            let node = Node {
                parent: Some(parent),
                label: label(&shown),
                icon: None,
                inside: shown.inside,
                watched: None,
                children: None,
            };
            self.add(Some(parent), &shown.name, node)
        });
        let keys = keys.collect();
        if let Some(node) = self.nodes.get_mut(&parent) {
            node.children = Some(keys);
        }
        self.revision += 1;
    }

    /// Asks for what is inside of everything that is open.
    fn open(&mut self, state: &TreeState<u64>, tell: Tell<'_>) {
        loop {
            let wanted = self.nodes.iter().find_map(|(key, node)| {
                let inside = node.inside.filter(|_| node.children.is_none())?;
                state.is_expanded(*key).then_some((*key, inside))
            });
            let Some((key, inside)) = wanted else {
                return;
            };
            let children = tell(Question::Inside(inside)).unwrap_or_default();
            self.fill(key, children);
        }
    }
}

impl TreeSource for Values {
    type Key = u64;

    fn revision(&self) -> u64 {
        self.revision
    }

    fn children(&self, parent: Option<u64>, out: &mut Vec<u64>) {
        match parent {
            None => out.extend(&self.top),
            Some(parent) => {
                let node = self.nodes.get(&parent);
                out.extend(
                    node.and_then(|node| node.children.as_ref())
                        .into_iter()
                        .flatten(),
                );
            }
        }
    }

    fn has_children(&self, key: u64) -> bool {
        self.nodes
            .get(&key)
            .is_some_and(|node| match &node.children {
                Some(children) => !children.is_empty(),
                None => node.inside.is_some(),
            })
    }

    fn parent(&self, key: u64) -> Option<u64> {
        self.nodes.get(&key)?.parent
    }

    fn contains(&self, key: u64) -> bool {
        self.nodes.contains_key(&key)
    }

    fn label(&self, key: u64) -> Cow<'_, str> {
        self.nodes.get(&key).map_or("", |node| &node.label).into()
    }

    fn icon(&self, key: u64) -> Option<Icon> {
        self.nodes.get(&key)?.icon
    }

    fn can_rename(&self, _: u64) -> bool {
        false
    }

    fn can_move(&self, _: u64) -> bool {
        false
    }

    fn can_delete(&self, key: u64) -> bool {
        self.nodes
            .get(&key)
            .is_some_and(|node| node.watched.is_some())
    }
}

#[derive(Default)]
pub struct DebugPanel {
    /// Which of the functions is looked at.
    frame: usize,
    values: Values,
    tree: TreeState<u64>,
    watched: Vec<String>,
    /// An expression that is being written.
    new: String,
    /// The values have to be asked for.
    stale: bool,
    /// Whether the sections were opened once.
    opened: bool,
    /// Scripts stop where they fail.
    pub at_errors: bool,
}

impl DebugPanel {
    /// A script stopped, or stands at another line now.
    pub fn halted(&mut self) {
        self.frame = 0;
        self.stale = true;
    }

    /// The function whose values show.
    pub fn frame<'a>(&self, halt: &'a Halt) -> Option<&'a Frame> {
        halt.frames.get(self.frame)
    }

    fn ask(&mut self, frame: &Frame, tell: Tell<'_>) {
        self.stale = false;
        self.values.clear();
        if !self.watched.is_empty() {
            let mut keys = Vec::new();
            let node = |label, inside, watched, parent| Node {
                parent,
                label,
                icon: None,
                inside,
                watched,
                children: None,
            };
            let mut section = node("Watched".to_owned(), None, None, None);
            section.icon = Some(Icon::Visible);
            let top = self.values.add(None, "Watched", section);
            for (index, text) in self.watched.iter().enumerate() {
                let (label, inside) = match tell(Question::Value(frame.clone(), text.clone())) {
                    Ok(all) => match all.first() {
                        Some(shown) => (label(shown), shown.inside),
                        None => (text.clone(), None),
                    },
                    Err(problem) => (format!("{text}: {problem}"), None),
                };
                let node = node(label, inside, Some(index), Some(top));
                keys.push(self.values.add(Some(top), text, node));
            }
            self.values.top.push(top);
            if let Some(node) = self.values.nodes.get_mut(&top) {
                node.children = Some(keys);
            }
        }
        for (title, question) in [
            ("Local", Question::Locals(frame.clone())),
            ("Around the Function", Question::Outer(frame.clone())),
            ("Global in the Script", Question::Globals(frame.clone())),
        ] {
            let all = tell(question).unwrap_or_default();
            if !all.is_empty() {
                self.values.section(title, all);
            }
        }
        if !self.opened {
            self.opened = true;
            for title in ["Watched", "Local", "Around the Function"] {
                self.tree.set_expanded(key_of(None, title, 0), true);
            }
        }
    }

    /// Without a script that stands still there is not much to see.
    pub fn show(&mut self, ui: &mut Ui, halt: Option<&Halt>, tell: Tell<'_>) -> Option<Wanted> {
        let mut wanted = None;
        ui.horizontal(|ui| {
            for (icon, name, go) in [
                (Icon::Play, "Continue", Go::On),
                (Icon::StepForward, "Step Over", Go::Over),
                (Icon::ChevronDown, "Step Into", Go::Into),
                (Icon::ChevronUp, "Step Out", Go::Out),
            ] {
                let button = Button::new(name).icon(icon);
                if ui.add_enabled(halt.is_some(), button).clicked() {
                    wanted = Some(Wanted::Go(go));
                }
            }
            let mut on = [self.at_errors];
            if checkbox(ui, "Stop at errors", &mut on).edit.committed {
                self.at_errors = on[0];
            }
        });
        let Some(halt) = halt else {
            let text = "No script stands still. Click beside the number of a line in a script to let \
                        the game stop there.";
            let color = Palette::of(ui).text_weak;
            ui.add(Label::new(RichText::new(text).color(color)).wrap());
            return wanted;
        };
        let p = Palette::of(ui);
        let (why, color) = match &halt.why {
            Why::Breakpoint => ("Stopped at a breakpoint".to_owned(), p.text),
            Why::Step => ("Stopped after a step".to_owned(), p.text),
            Why::Error(text) => (text.clone(), p.error),
            Why::Condition(text) => (format!("The condition fails: {text}"), p.warning),
        };
        let why = format!("{why}   ·   {}", halt.name);
        ui.add(Label::new(RichText::new(why).color(color)).wrap());

        let height = halt.frames.len().min(CALLS) as f32 * theme::size::CONTROL;
        ScrollArea::vertical()
            .id_salt("calls")
            .max_height(height)
            .min_scrolled_height(height)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                for (index, frame) in halt.frames.iter().enumerate() {
                    let name = frame.function.as_deref().unwrap_or("(without a name)");
                    let place = format!("{}:{}", frame.file, frame.line);
                    let on = index == self.frame;
                    let line = ui.push_id(index, |ui| {
                        parts::line(ui, Icon::Script, "Call", name, &place, on)
                    });
                    if line.inner.clicked() {
                        self.frame = index;
                        self.stale = true;
                        wanted = Some(Wanted::See);
                    }
                }
            });

        ui.horizontal(|ui| {
            let field = TextField::new("Watch an expression")
                .hint("Watch an expression, such as entity.position.y")
                .code()
                .width((ui.available_width() - 8.0).max(80.0));
            let shown = field.show(ui, &mut self.new);
            let enter = ui.input(|input| input.key_pressed(Key::Enter));
            if shown.response.lost_focus() && enter && !self.new.trim().is_empty() {
                self.watched.push(self.new.trim().to_owned());
                self.new.clear();
                self.stale = true;
                shown.response.request_focus();
            }
        });
        if self.stale
            && let Some(frame) = halt.frames.get(self.frame)
        {
            self.ask(frame, tell);
        }
        self.values.open(&self.tree, tell);
        let shown = Tree::new("Values")
            .empty_text("Nothing has a value here")
            .double_click_opens()
            .show(ui, &mut self.tree, &self.values);
        if let Some(TreeChange::Delete { keys }) = shown.change {
            let mut gone: Vec<usize> = (keys.iter())
                .filter_map(|key| self.values.nodes.get(key)?.watched)
                .collect();
            gone.sort_unstable();
            for index in gone.into_iter().rev() {
                self.watched.remove(index);
            }
            self.stale = true;
            ui.ctx().request_repaint();
        }
        wanted
    }
}
