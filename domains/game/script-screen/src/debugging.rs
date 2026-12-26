//! What a script that stands still has in its hands: the functions that called each other, their
//! values, and expressions that somebody watches.

use std::borrow::Cow;
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};

use game_script::EntityId;
use game_script::debug::{Frame, Go, Inside, Shown, Slot, Why};
use studio_ui::controls::button::{Button, checkbox, checkbox_with};
use studio_ui::controls::parts;
use studio_ui::controls::text::TextField;
use studio_ui::controls::tree::{Tree, TreeChange, TreeSource, TreeState};
use studio_ui::egui::{Key, Label, ScrollArea};
use studio_ui::{Icon, Palette, RichText, Ui, theme};

use crate::stops::{Stops, about};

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
    /// Put what an expression is worth there. The answer is empty.
    Set(Frame, Slot, String),
}

/// Who answers.
pub type Tell<'a> = &'a mut dyn FnMut(Question) -> Result<Vec<Shown>, String>;

/// How often scripts came by the breakpoint in a line of a file.
pub type Passes<'a> = &'a dyn Fn(&str, u32) -> u32;

/// What the person wants.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Wanted {
    Go(Go),
    /// See the line of the chosen function.
    See,
    /// Stop at whatever runs next.
    Pause,
    /// See this line of a file, counted from 1.
    Line(String, u32),
}

struct Node {
    parent: Option<u64>,
    label: String,
    icon: Option<Icon>,
    /// What is inside can be asked for.
    inside: Option<Inside>,
    /// It is one of the watched expressions.
    watched: Option<usize>,
    /// It can have another value.
    slot: Option<Slot>,
    /// What somebody begins with who wants to change it.
    code: String,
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
            slot: None,
            code: String::new(),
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
                slot: shown.slot,
                code: shown.code().unwrap_or_default(),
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

    /// What is typed is not a name but a value, or an expression to watch.
    fn can_rename(&self, key: u64) -> bool {
        let node = self.nodes.get(&key);
        node.is_some_and(|node| node.slot.is_some() || node.watched.is_some())
    }

    fn name(&self, key: u64) -> Cow<'_, str> {
        self.nodes.get(&key).map_or("", |node| &node.code).into()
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
    /// Why a value could not be changed.
    problem: Option<String>,
    /// The breakpoints show although a script stands still.
    lists: bool,
    /// The game was asked to stop, and no script ran since.
    pausing: bool,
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
        self.pausing = false;
        self.problem = None;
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
            let node = |label, inside, watched: Option<usize>, parent| Node {
                parent,
                label,
                icon: None,
                inside,
                watched,
                slot: None,
                code: watched.map_or(String::new(), |at| self.watched[at].clone()),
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

    /// The game was asked to stop at whatever runs next, or is over.
    pub fn set_pausing(&mut self, pausing: bool) {
        self.pausing = pausing;
    }

    /// `game` tells how often the scripts of a game that runs came by a breakpoint. Without a script
    /// that stands still the breakpoints show.
    pub fn show(
        &mut self,
        ui: &mut Ui,
        halt: Option<&Halt>,
        game: Option<Passes<'_>>,
        stops: &mut Stops,
        tell: Tell<'_>,
    ) -> Option<Wanted> {
        let mut wanted = None;
        ui.horizontal(|ui| {
            let pause = Button::new("Pause in Script").icon(Icon::Pause);
            let pause = pause.hint("Stops at the next line that any script runs");
            if ui
                .add_enabled(game.is_some() && halt.is_none() && !self.pausing, pause)
                .clicked()
            {
                wanted = Some(Wanted::Pause);
            }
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
            if halt.is_some() {
                let lists = Button::new("Breakpoints").selected(self.lists);
                if ui.add(lists).clicked() {
                    self.lists ^= true;
                }
            }
        });
        let Some(halt) = halt.filter(|_| !self.lists) else {
            if self.pausing {
                let text = "Waits for a script to run";
                ui.label(RichText::new(text).color(Palette::of(ui).text_weak));
            }
            return list(ui, stops, game).or(wanted);
        };
        let p = Palette::of(ui);
        let (why, color) = match &halt.why {
            Why::Breakpoint => ("Stopped at a breakpoint".to_owned(), p.text),
            Why::Step => ("Stopped after a step".to_owned(), p.text),
            Why::Pause => ("Paused".to_owned(), p.text),
            Why::Error(text) => (text.clone(), p.error),
            Why::Condition(text) => (format!("The breakpoint fails: {text}"), p.warning),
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
        if let Some(problem) = &self.problem {
            ui.label(RichText::new(problem).color(p.error));
        }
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
        if let Some(key) = shown.activated {
            if self.values.has_children(key) {
                self.tree.set_expanded(key, !self.tree.is_expanded(key));
                ui.ctx().request_repaint();
            } else if self.values.can_rename(key) {
                self.tree.rename(&self.values, key);
            }
        }
        match shown.change {
            Some(TreeChange::Delete { keys }) => {
                let mut gone: Vec<usize> = (keys.iter())
                    .filter_map(|key| self.values.nodes.get(key)?.watched)
                    .collect();
                gone.sort_unstable();
                for index in gone.into_iter().rev() {
                    self.watched.remove(index);
                }
                self.ask_again(ui);
            }
            Some(TreeChange::Rename { key, name }) => {
                let node = self.values.nodes.get(&key);
                let (watched, slot) = node.map_or((None, None), |node| (node.watched, node.slot));
                if let Some(watched) = watched {
                    self.watched[watched] = name;
                } else if let Some((slot, frame)) = slot.zip(self.frame(halt)) {
                    let done = tell(Question::Set(frame.clone(), slot, name));
                    self.problem = done.err().map(|why| format!("It stays as it is: {why}"));
                }
                self.ask_again(ui);
            }
            _ => {}
        }
        wanted
    }

    fn ask_again(&mut self, ui: &Ui) {
        self.stale = true;
        ui.ctx().request_repaint();
    }
}

/// All breakpoints of the project.
fn list(ui: &mut Ui, stops: &mut Stops, game: Option<Passes<'_>>) -> Option<Wanted> {
    if stops.is_empty() {
        let text = "Click beside the number of a line in a script to let the game stop there.";
        let color = Palette::of(ui).text_weak;
        ui.add(Label::new(RichText::new(text).color(color)).wrap());
        return None;
    }
    let mut wanted = None;
    let mut change = None;
    let all = stops.iter();
    let rows: Vec<_> = all
        .flat_map(|(path, list)| list.iter().map(move |one| (path, one)))
        .collect();
    ScrollArea::vertical()
        .id_salt("breakpoints")
        .auto_shrink(false)
        .show_rows(ui, theme::size::CONTROL, rows.len(), |ui, shown| {
            for (path, one) in &rows[shown] {
                let place = format!("{path}:{}", one.line);
                ui.push_id(&place, |ui| {
                    ui.horizontal(|ui| {
                        let mut on = [!one.off];
                        let name = format!("Use {place}");
                        if checkbox_with(ui, &name, &mut on, false).edit.committed {
                            change = Some(((*path).to_owned(), one.line, Some(!on[0])));
                        }
                        let name = format!("Remove {place}");
                        if ui.add(Button::icon_only(Icon::Close, &name)).clicked() {
                            change = Some(((*path).to_owned(), one.line, None));
                        }
                        let what = about(one);
                        let what = match what.as_str() {
                            "" => place.clone(),
                            what => format!("{place}   {what}"),
                        };
                        let passes = game.map(|game| match game(path, one.line) {
                            1 => "1 pass".to_owned(),
                            many => format!("{many} passes"),
                        });
                        let passes = passes.unwrap_or_default();
                        let line =
                            parts::line(ui, Icon::Script, "Breakpoint", &what, &passes, false);
                        if line.clicked() {
                            wanted = Some(Wanted::Line((*path).to_owned(), one.line));
                        }
                    });
                });
            }
        });
    if let Some((path, line, off)) = change {
        stops.change(&path, line, |one| {
            one.off = off.unwrap_or_default();
            off.is_some()
        });
        ui.ctx().request_repaint();
    }
    wanted
}
