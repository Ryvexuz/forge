//! The editor for one script.

use std::ops::Range;
use std::path::Path;

use script_check::{Answer, Ask, Asked, Completion, Hover, Place, Severity, SignatureHelp};
use studio_ui::controls::button::Button;
use studio_ui::controls::menu::{MenuEntry, context_menu};
use studio_ui::controls::parts;
use studio_ui::controls::text::{TextField, select_all};
use studio_ui::document::Contents;
use studio_ui::egui::output::IMEOutput;
use studio_ui::egui::text_edit::TextEditState;
use studio_ui::egui::{Area, Event, EventFilter, IMEPurpose, ImeEvent, Order, WidgetInfo};
use studio_ui::input::{middle_click_paste, offer_selection};
use studio_ui::{
    Command, CommandSet, Context, CursorIcon, Frame, Icon, Id, Key, Margin, Modifiers, Palette,
    Panel, PointerButton, Pos2, Rect, Response, RichText, ScrollArea, Sense, Shortcut, Ui,
    accesskit, theme, vec2,
};

use crate::colors::{Colors, Part};
use crate::document::{Caret, Document, Kind};
use crate::editing::{self, Move};
use crate::find::{Asks, Find};
use crate::popups::{self, List};
use crate::project::Scripts;
use crate::stops::{Breakpoint, about, carry};
use crate::text::{Edit, follow};
use crate::view::{Look, Mark, Stop, View};

/// The step that replacing in all scripts makes in one of them.
const REPLACED: &str = "Replace in Scripts";
/// Seconds that the pointer rests on something before it is explained.
const REST: f64 = 0.35;

/// Something that leads out of this script.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Wish {
    /// Show a place in another script. The person comes from this place in this one.
    Show {
        path: String,
        at: Place,
        from: Place,
    },
    /// Go back to where the person was before this script.
    Back,
}

/// A question with a field, over the caret or at the top.
struct Prompt {
    kind: PromptKind,
    text: String,
    fresh: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PromptKind {
    /// The name at this place is to be another one.
    Rename(usize),
    Line,
    /// The breakpoint in the line of this place.
    Condition(usize),
    Skip(usize),
    Log(usize),
}

/// What the pointer or the caret rests on.
#[derive(Default)]
struct About {
    /// The part of the text, and since when.
    over: Option<(Range<usize>, f64)>,
    asked: bool,
    ticket: Option<u64>,
    hover: Option<Hover>,
    /// What it is worth in a game that stands still can be asked with this.
    expression: Option<String>,
    /// The person asked with the keyboard. It stays until a key is pressed.
    by_key: bool,
    /// Where it shows, so that the pointer can go there.
    area: Option<Rect>,
}

struct Use {
    path: String,
    at: Place,
    line: String,
}

/// A script that is open.
pub struct ScriptScreen {
    document: Document,
    colors: Colors,
    view: View,
    find: Find,
    marks: Vec<Mark>,
    /// The number that [`Scripts`] had when `marks` came from there.
    marked: Option<u64>,
    /// Lines at which the game stops.
    stops: Vec<Stop>,
    /// What [`Scripts`] got of them, and the texts that this is for.
    noted: Option<(Vec<Breakpoint>, (u64, u64))>,
    /// The line at which it stands still, by the number of the stop.
    standing: Option<(u64, Option<usize>)>,
    /// The text that [`Scripts`] has.
    told: Option<u64>,
    list: Option<List>,
    /// The question that the list waits for.
    listing: Option<u64>,
    help: Option<SignatureHelp>,
    helping: Option<u64>,
    about: About,
    defining: Option<u64>,
    using: Option<u64>,
    uses: Option<Vec<Use>>,
    renaming: Option<(u64, u64)>,
    prompt: Option<Prompt>,
    /// Something to tell the person, until the next key.
    notice: Option<String>,
    /// Places in this script that a jump came from.
    trail: Vec<usize>,
    wish: Option<Wish>,
    commands: CommandSet,
    /// Commands from outside that need the interface.
    waiting: Vec<String>,
    wants_focus: bool,
    /// The text has the keyboard.
    listens: bool,
    /// Tab leaves the text, for people without a mouse.
    tab_leaves: bool,
    preedit: String,
    /// What a drag of the mouse started with.
    dragged: Option<Range<usize>>,
    now: f64,
}

/// The menu on the text.
const MENU: [&str; 19] = [
    "cut",
    "copy",
    "paste",
    "",
    "define",
    "uses",
    "rename",
    "explain",
    "",
    "comment",
    "format",
    "find",
    "replace",
    "line",
    "",
    "stop",
    "condition",
    "skip",
    "log",
];
/// Commands of the level that mean something else here, or nothing.
const OTHERS: [&str; 9] = [
    "undo",
    "redo",
    "save",
    "duplicate",
    "delete",
    "select_all",
    "select_none",
    "group",
    "to_top",
];

fn commands() -> CommandSet {
    let new = |id, title: &str| Command::new(id, "Script", title);
    let (plain, ctrl) = (Shortcut::plain, Shortcut::ctrl);
    CommandSet::new([
        new("cut", "Cut").shortcut(ctrl(Key::X)),
        new("copy", "Copy").shortcut(ctrl(Key::C)),
        new("paste", "Paste").shortcut(ctrl(Key::V)),
        new("define", "Go to Definition").shortcut(plain(Key::F12)),
        new("uses", "Find Uses").shortcut(Shortcut::new(Modifiers::SHIFT, Key::F12)),
        new("rename", "Rename…").shortcut(plain(Key::F2)),
        new("explain", "What Is This").shortcut(ctrl(Key::I)),
        new("comment", "Comment").shortcut(ctrl(Key::Slash)),
        new("format", "Put in Order")
            .shortcut(Shortcut::new(Modifiers::SHIFT | Modifiers::ALT, Key::F)),
        new("find", "Find…").shortcut(ctrl(Key::F)),
        new("replace", "Replace…").shortcut(ctrl(Key::H)),
        new("line", "Go to Line…").shortcut(ctrl(Key::G)),
        new("stop", "Breakpoint").shortcut(plain(Key::F9)),
        new("condition", "Condition of Breakpoint…")
            .shortcut(Shortcut::new(Modifiers::SHIFT, Key::F9)),
        new("skip", "Passes Before Breakpoint…"),
        new("log", "Write Instead of Stopping…"),
    ])
}

impl ScriptScreen {
    /// `path` starts at the project folder `root`.
    pub fn open(root: &Path, path: &str) -> Result<Self, String> {
        Ok(Self {
            document: Document::open(root, path)?,
            colors: Colors::default(),
            view: View::default(),
            find: Find::default(),
            marks: Vec::new(),
            stops: Vec::new(),
            noted: None,
            standing: None,
            marked: None,
            told: None,
            list: None,
            listing: None,
            help: None,
            helping: None,
            about: About::default(),
            defining: None,
            using: None,
            uses: None,
            renaming: None,
            prompt: None,
            notice: None,
            trail: Vec::new(),
            wish: None,
            commands: commands(),
            waiting: Vec::new(),
            wants_focus: true,
            listens: false,
            tab_leaves: false,
            preedit: String::new(),
            dragged: None,
            now: 0.0,
        })
    }

    pub fn path(&self) -> &str {
        self.document.path()
    }

    /// The script as it is here, saved or not. Its lines end with `\n`.
    pub fn text(&self) -> &str {
        self.document.text().as_str()
    }

    /// Where the caret is, or the last one of several.
    pub fn caret(&self) -> Place {
        self.document.text().place(self.document.caret().head)
    }

    /// Everything that is selected, in the order of the text.
    pub fn selected(&self) -> Vec<&str> {
        let carets = self.document.carets().iter();
        carets.map(|caret| &self.text()[caret.range()]).collect()
    }

    pub fn is_dirty(&self) -> bool {
        self.document.is_dirty()
    }

    pub fn undo_label(&self) -> Option<&str> {
        self.document.undo_label()
    }

    pub fn redo_label(&self) -> Option<&str> {
        self.document.redo_label()
    }

    pub fn save(&mut self) -> Result<(), String> {
        self.document.save()
    }

    /// Changes a text that somebody else has seen, and saves it if there was nothing to save before.
    /// Tells whether it is saved.
    pub(crate) fn replace(&mut self, before: &str, edits: Vec<Edit>) -> Result<bool, String> {
        if self.text() != before || self.document.is_contested() {
            return Err(format!(
                "{} changed meanwhile and stays as it is",
                self.path()
            ));
        }
        let clean = !self.is_dirty();
        let kind = (Kind::Whole, self.now);
        self.document.change(REPLACED, kind, edits, None);
        if clean {
            self.save()?;
        }
        Ok(clean)
    }

    /// Goes back from one text to the one before, if the last step made it.
    pub(crate) fn take_back(&mut self, after: &str, before: &str) -> Result<bool, String> {
        let clean = !self.is_dirty();
        if self.text() == after && self.undo_label() == Some(REPLACED) {
            self.document.undo();
        }
        if self.text() != before {
            return Err(format!(
                "{} changed meanwhile and stays as it is",
                self.path()
            ));
        }
        if clean {
            self.save()?;
        }
        Ok(clean)
    }

    /// Another program may have changed the file.
    pub fn refresh(&mut self) {
        self.document.look_again();
    }

    /// Gives the keyboard to the text in the next frame.
    pub fn focus(&mut self) {
        self.wants_focus = true;
    }

    /// A place of the file, where it is in the text here.
    pub fn place_of(&self, line: u32) -> Place {
        let (file, _) = self.document.in_file();
        let line = carry(&file, self.text(), line as usize).unwrap_or(line as usize);
        Place::new(line as u32, 0)
    }

    /// Puts the caret at a place and shows it.
    pub fn go_to(&mut self, at: Place) {
        let at = self.document.text().offset(at);
        self.document.set_caret(Caret::at(at));
        self.view.reveal(at);
        self.close_popups();
        self.wants_focus = true;
    }

    /// Where the person wants to be, if it is not in this script.
    pub fn take_wish(&mut self) -> Option<Wish> {
        self.wish.take()
    }

    /// What it says as plain values, for commands.
    pub fn contents(&mut self) -> &mut dyn Contents {
        &mut self.document
    }

    /// Everything that it can be asked to do.
    pub fn commands(&self) -> &CommandSet {
        &self.commands
    }

    pub fn takes(&self, command: &str) -> bool {
        OTHERS.contains(&command) || self.commands.get(command).is_some()
    }

    /// Does what a command says. Those of other screens are ignored.
    pub fn command(&mut self, id: &str) {
        match id {
            "undo" => self.document.undo(),
            "redo" => self.document.redo(),
            "duplicate" => editing::select_next(&mut self.document),
            "delete" => editing::erase(&mut self.document, true, false, self.now),
            "select_all" => return editing::select_all(&mut self.document),
            "select_none" => {
                let head = self.document.caret().head;
                self.document.set_caret(Caret::at(head));
            }
            "group" => self.waiting.push("line".to_owned()),
            _ if self.commands.get(id).is_some() => self.waiting.push(id.to_owned()),
            _ => return,
        }
        self.show_caret();
    }

    fn show_caret(&mut self) {
        self.view.reveal(self.document.caret().head);
        self.view.still = self.now;
    }

    fn close_popups(&mut self) {
        (self.list, self.listing) = (None, None);
        (self.help, self.helping) = (None, None);
        self.about = About::default();
    }

    // --- The checker -------------------------------------------------------

    /// Colours what changed, moves marks with their text and tells [`Scripts`] the new text.
    fn follow(&mut self, ctx: &Context, scripts: &mut Scripts) {
        for (touched, edits) in self.document.take_touched() {
            self.colors.follow(self.document.text(), touched.as_ref());
            for mark in &mut self.marks {
                let end = follow(&edits, mark.range.end);
                mark.range = follow(&edits, mark.range.start).min(end)..end;
            }
            for at in &mut self.trail {
                *at = follow(&edits, *at);
            }
            for stop in &mut self.stops {
                stop.at = follow(&edits, stop.at);
            }
            if let Some((_, Some(at))) = &mut self.standing {
                *at = follow(&edits, *at);
            }
        }
        let state = self.document.state();
        if self.told != Some(state) {
            self.told = Some(state);
            scripts.write(ctx, self.document.path(), self.document.text().as_str());
        }
        self.keep_stops(scripts);
        if self.marked != Some(scripts.revision()) {
            self.marked = Some(scripts.revision());
            let problems = scripts.problems().get(self.document.path());
            let problems = problems.into_iter().flatten();
            let text = self.document.text();
            self.marks = problems
                .map(|problem| Mark {
                    range: text.range(problem.range),
                    severity: problem.severity,
                    text: problem.text.clone(),
                })
                .collect();
        }
    }

    /// Tells [`Scripts`] at which lines of the file the game stops, and takes over what others say
    /// about that. A line that is not in the file is kept until it is.
    pub fn keep_stops(&mut self, scripts: &mut Scripts) {
        let path = self.document.path();
        let text = self.document.text();
        let first = |line: usize| {
            let content = text.line(line);
            text.line_range(line).start + content.len() - content.trim_start().len()
        };
        if let Some(standing) = scripts.standing.as_ref().filter(|now| now.path == path) {
            if self.standing.is_none_or(|(stop, _)| stop != standing.stop) {
                let (file, _) = self.document.in_file();
                let line = (standing.line as usize).saturating_sub(1);
                let line = carry(&file, text.as_str(), line).filter(|line| *line < text.lines());
                self.standing = Some((standing.stop, line.map(first)));
            }
        } else {
            self.standing = None;
        }

        let theirs = scripts.stops.of(path);
        let versions = self.document.versions();
        let news = !matches!(&self.noted, Some((known, _)) if known == theirs);
        if news {
            // Somebody else changed them, or this script was just opened.
            let (file, _) = self.document.in_file();
            self.stops.retain(|stop| !stop.known);
            for one in theirs {
                let line = carry(&file, text.as_str(), (one.line as usize).saturating_sub(1));
                if let Some(line) = line.filter(|line| *line < text.lines()) {
                    self.stops.push(Stop {
                        at: first(line),
                        what: one.clone(),
                        known: true,
                    });
                }
            }
            self.noted = Some((theirs.to_vec(), versions));
        } else if self
            .noted
            .as_ref()
            .is_none_or(|(_, then)| *then != versions)
        {
            self.note_stops(scripts);
        }
    }

    fn note_stops(&mut self, scripts: &mut Scripts) {
        let text = self.document.text();
        // Lines that became one have one breakpoint.
        let mut lines = Vec::new();
        self.stops.sort_by_key(|stop| stop.at);
        self.stops.retain(|stop| {
            let line = text.line_of(stop.at.min(text.len()));
            let new = !lines.contains(&line);
            lines.push(line);
            new
        });
        let mut list = Vec::new();
        if !self.stops.is_empty() {
            let (file, _) = self.document.in_file();
            for stop in &mut self.stops {
                let line = carry(text.as_str(), &file, text.line_of(stop.at.min(text.len())));
                stop.known = line.is_some();
                list.extend(line.map(|line| Breakpoint {
                    line: line as u32 + 1,
                    ..stop.what.clone()
                }));
            }
        }
        scripts.stops.set(self.document.path(), list);
        let theirs = scripts.stops.of(self.document.path()).to_vec();
        self.noted = Some((theirs, self.document.versions()));
    }

    /// The breakpoint in the line of a place.
    fn stop_at(&self, at: usize) -> Option<usize> {
        let text = self.document.text();
        let line = text.line_of(at);
        let mut stops = self.stops.iter();
        stops.position(|stop| text.line_of(stop.at.min(text.len())) == line)
    }

    /// Sets a breakpoint in the line of a place, or takes away the one that is there.
    fn switch_stop(&mut self, scripts: &mut Scripts, at: usize) {
        match self.stop_at(at) {
            Some(there) => _ = self.stops.remove(there),
            None => _ = self.set_stop(at),
        }
        self.note_stops(scripts);
    }

    /// The breakpoint in the line of a place, which gets one if it has none.
    fn set_stop(&mut self, at: usize) -> &mut Breakpoint {
        let there = self.stop_at(at).unwrap_or_else(|| {
            let text = self.document.text();
            let line = text.line_of(at);
            let content = text.line(line);
            self.stops.push(Stop {
                at: text.line_range(line).start + content.len() - content.trim_start().len(),
                what: Breakpoint::default(),
                known: false,
            });
            self.stops.len() - 1
        });
        &mut self.stops[there].what
    }

    /// The names from the first one of a chain to the end of this word, such as `a.b.c`.
    fn chain(&self, word: &Range<usize>) -> Option<String> {
        let text = self.document.text();
        let part = self.colors.part_at(text, word.start);
        if matches!(part, Part::Keyword | Part::Comment | Part::String) {
            return None;
        }
        let line = text.line_range(text.line_of(word.start));
        let before = &text.as_str()[line.start..word.start];
        let more =
            before.trim_end_matches(|c: char| c == '.' || c == '_' || c.is_ascii_alphanumeric());
        let chain = &text.as_str()[line.start + more.len()..word.end];
        // Behind a bracket or a colon, more belongs to it than names.
        let whole = !chain.starts_with('.') && !(more.ends_with(':') && !more.ends_with("::"));
        (whole && !chain.starts_with(|c: char| c.is_ascii_digit())).then(|| chain.to_owned())
    }

    fn ask(&mut self, ctx: &Context, scripts: &mut Scripts, at: usize, ask: Ask) -> u64 {
        // The question is about the text as it is now.
        self.follow(ctx, scripts);
        let at = self.document.text().place(at);
        scripts.ask(ctx, self.document.path(), at, ask)
    }

    fn receive(&mut self, scripts: &mut Scripts) {
        for asked in scripts.answers(self.document.path()) {
            self.take(asked, scripts);
        }
    }

    fn take(&mut self, asked: Asked, scripts: &Scripts) {
        let ticket = Some(asked.ticket);
        match asked.answer {
            Answer::Completions(found) if self.listing == ticket => {
                self.listing = None;
                let text = self.document.text();
                let caret = self.document.caret();
                let start = text.offset(found.range.start);
                self.list = None;
                if caret.is_empty() && start <= caret.head && !found.list.is_empty() {
                    let typed = &text.as_str()[start..caret.head];
                    let mut list = List::new(start, found.list, typed);
                    self.list = list.filter(typed).then_some(list);
                }
            }
            Answer::Signature(help) if self.helping == ticket => {
                (self.help, self.helping) = (help, None);
            }
            Answer::Hover(hover) if self.about.ticket == ticket => {
                (self.about.hover, self.about.ticket) = (hover, None);
            }
            Answer::Definition(target) if self.defining == ticket => {
                self.defining = None;
                match target {
                    Some(target) => match target.script {
                        Some(path) => self.jump(path, target.range.start),
                        // The engine makes it. What it is good for is all there is to see.
                        None => self.waiting.push("explain".to_owned()),
                    },
                    None => self.notice = Some("Nobody knows where this is made".to_owned()),
                }
            }
            Answer::Uses(uses) if self.using == ticket => {
                self.using = None;
                if uses.is_empty() {
                    self.notice = Some("There is no name here".to_owned());
                    return;
                }
                let own = self.document.text();
                let uses = uses.into_iter().map(|(path, range)| {
                    let at = range.start;
                    let line = at.line as usize;
                    let line = if path == self.document.path() {
                        let known = line < own.lines();
                        if known { own.line(line) } else { "" }.to_owned()
                    } else {
                        scripts.line(&path, line)
                    };
                    let line = line.trim().to_owned();
                    Use { path, at, line }
                });
                self.uses = Some(uses.collect());
            }
            Answer::Rename(done) => {
                let Some((_, state)) = self.renaming.take_if(|(wanted, _)| *wanted == asked.ticket)
                else {
                    return;
                };
                let ranges = match done {
                    Ok(ranges) => ranges,
                    Err(problem) => {
                        self.notice = Some(problem);
                        return;
                    }
                };
                let Some(prompt) = self.prompt.take() else {
                    return;
                };
                if state != self.document.state() {
                    self.notice = Some("The script changed meanwhile. Try again".to_owned());
                    return;
                }
                let text = self.document.text();
                let edits = ranges
                    .into_iter()
                    .map(|range| Edit::new(text.range(range), &*prompt.text));
                let mut edits: Vec<Edit> = edits.collect();
                edits.sort_by_key(|edit| edit.range.start);
                self.document
                    .change("Rename", (Kind::Whole, self.now), edits, None);
                self.wants_focus = true;
            }
            // Of a question that nobody has any more.
            _ => {}
        }
    }

    fn jump(&mut self, path: String, at: Place) {
        let from = self.document.caret().head;
        if path == self.document.path() {
            self.trail.push(from);
            self.go_to(at);
        } else {
            let from = self.document.text().place(from);
            self.wish = Some(Wish::Show { path, at, from });
        }
    }

    fn back(&mut self) {
        match self.trail.pop() {
            Some(at) => self.go_to(self.document.text().place(at)),
            None => self.wish = Some(Wish::Back),
        }
    }

    /// Asks what the caret or the pointer is on.
    fn explain(&mut self, ctx: &Context, scripts: &mut Scripts, over: Range<usize>, by_key: bool) {
        let ticket = self.ask(ctx, scripts, over.start, Ask::Hover);
        let expression = match &mut scripts.standing {
            Some(standing) => self.chain(&over).inspect(|text| {
                standing.point_at(text);
                ctx.request_repaint();
            }),
            None => None,
        };
        self.about = About {
            expression,
            over: Some((over, self.now)),
            asked: true,
            ticket: Some(ticket),
            by_key,
            ..About::default()
        };
    }

    fn next_problem(&mut self, forward: bool) {
        let at = self.document.caret().head;
        let bad = self
            .marks
            .iter()
            .filter(|mark| mark.severity != Severity::Unused);
        let mut places: Vec<usize> = bad.map(|mark| mark.range.start).collect();
        places.sort_unstable();
        let next = if forward {
            places.iter().find(|&&place| place > at).or(places.first())
        } else {
            places.iter().rfind(|&&place| place < at).or(places.last())
        };
        match next {
            Some(&next) => {
                self.document.set_caret(Caret::at(next));
                self.show_caret();
            }
            None => self.notice = Some("Nothing is wrong here".to_owned()),
        }
    }

    // --- Keys --------------------------------------------------------------

    fn perform(&mut self, ctx: &Context, scripts: &mut Scripts, id: &str) {
        let at = self.document.caret().head;
        match id {
            "cut" | "copy" => {
                let (text, lines) = editing::copied(&self.document);
                let key = Id::unique("copied script lines");
                ctx.data_mut(|data| data.insert_temp(key, lines.then(|| text.clone())));
                ctx.copy_text(text);
                if id == "cut" {
                    editing::cut(&mut self.document, self.now);
                    self.show_caret();
                }
            }
            "paste" => {
                ctx.send_viewport_cmd(studio_ui::egui::ViewportCommand::RequestPaste);
                self.wants_focus = true;
            }
            "define" => self.defining = Some(self.ask(ctx, scripts, at, Ask::Definition)),
            "uses" => self.using = Some(self.ask(ctx, scripts, at, Ask::Uses)),
            "explain" => {
                let word = self.document.text().word(at);
                self.explain(ctx, scripts, word, true);
            }
            "rename" => {
                let word = self.document.text().word(at);
                let text = self.text()[word.clone()].to_owned();
                if text.is_empty() {
                    self.notice = Some("There is no name here".to_owned());
                    return;
                }
                self.close_popups();
                self.ask_for(PromptKind::Rename(word.start), text);
            }
            "line" => self.ask_for(PromptKind::Line, String::new()),
            "stop" => self.switch_stop(scripts, at),
            "condition" | "skip" | "log" => {
                let there = self.stop_at(at).map(|there| &self.stops[there].what);
                let known = there.cloned().unwrap_or_default();
                let (kind, text) = match id {
                    "condition" => (PromptKind::Condition(at), known.condition),
                    "skip" => {
                        let skip = (known.skip > 0).then(|| known.skip.to_string());
                        (PromptKind::Skip(at), skip)
                    }
                    _ => (PromptKind::Log(at), known.log),
                };
                self.close_popups();
                self.ask_for(kind, text.unwrap_or_default());
            }
            "comment" => {
                editing::comment(&mut self.document, self.now);
                self.show_caret();
            }
            "format" => {
                let unit = editing::indent_unit(self.document.text());
                match crate::format::format(self.text(), unit) {
                    Ok(edits) if edits.is_empty() => {
                        self.notice = Some("The script is in order".to_owned());
                    }
                    Ok(edits) => {
                        let kind = (Kind::Whole, self.now);
                        self.document.change("Put in Order", kind, edits, None);
                    }
                    Err(problem) => self.notice = Some(problem),
                }
            }
            "find" | "replace" => {
                self.close_popups();
                self.find.start(&self.document, id == "replace");
            }
            _ => {}
        }
    }

    fn ask_for(&mut self, kind: PromptKind, text: String) {
        self.prompt = Some(Prompt {
            kind,
            text,
            fresh: true,
        });
    }

    fn keys(&mut self, ui: &Ui, id: Id, scripts: &mut Scripts) {
        let ctx = ui.ctx().clone();
        let filter = EventFilter {
            tab: !self.tab_leaves,
            horizontal_arrows: true,
            vertical_arrows: true,
            escape: true,
        };
        ui.memory_mut(|memory| memory.set_focus_lock_filter(id, filter));
        let events = ui.input(|input| input.filtered_events(&filter));
        for event in events {
            let before = (self.document.state(), self.document.carets().to_vec());
            match event {
                Event::Copy => self.perform(&ctx, scripts, "copy"),
                Event::Cut => self.perform(&ctx, scripts, "cut"),
                Event::Paste(text) => {
                    let key = Id::unique("copied script lines");
                    let lines = ctx
                        .data(|data| data.get_temp::<Option<String>>(key))
                        .flatten();
                    let lines = lines.as_ref() == Some(&text);
                    let document = &mut self.document;
                    editing::paste(document, &self.colors, &text, lines, self.now);
                }
                Event::Text(text) if !text.chars().any(char::is_control) => {
                    self.write(&ctx, scripts, &text);
                }
                Event::Ime(ImeEvent::Commit(text)) => {
                    self.preedit.clear();
                    if !text.chars().any(char::is_control) {
                        self.write(&ctx, scripts, &text);
                    }
                }
                Event::Ime(ImeEvent::Preedit { text, .. }) => {
                    self.preedit = text;
                    self.view.still = self.now;
                }
                Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } if self.preedit.is_empty() => {
                    self.key(&ctx, scripts, key, modifiers);
                }
                _ => {}
            }
            if before.0 != self.document.state() || before.1 != self.document.carets() {
                self.notice = None;
                self.about = About::default();
                self.show_caret();
                self.follow(&ctx, scripts);
                self.keep_popups(&ctx, scripts);
            }
        }
    }

    /// Writes what was typed, and opens what helps with the next letter.
    fn write(&mut self, ctx: &Context, scripts: &mut Scripts, text: &str) {
        editing::insert(&mut self.document, &self.colors, text, self.now);
        self.follow(ctx, scripts);
        let mut letters = text.chars();
        let (Some(typed), None) = (letters.next(), letters.next()) else {
            return;
        };
        let at = self.document.caret().head;
        if self.list.is_none()
            && self.listing.is_none()
            && editing::asks_for_list(&self.document, &self.colors, typed)
            || matches!(typed, '.' | ':')
                && editing::asks_for_list(&self.document, &self.colors, typed)
        {
            self.list = None;
            self.listing = Some(self.ask(ctx, scripts, at, Ask::Complete));
        }
        if matches!(typed, '(' | ',') && self.help.is_none() {
            self.helping = Some(self.ask(ctx, scripts, at, Ask::Signature));
        }
    }

    /// After a change or a step of the caret: what is open fits the new place or goes.
    fn keep_popups(&mut self, ctx: &Context, scripts: &mut Scripts) {
        let caret = self.document.caret();
        let text = self.document.text().as_str();
        if let Some(list) = &mut self.list {
            let inside = caret.is_empty() && list.start <= caret.head;
            let typed = text.get(list.start..caret.head).filter(|_| inside);
            if !typed.is_some_and(|typed| list.filter(typed)) {
                self.list = None;
            }
        }
        if self.help.is_some() {
            self.helping = Some(self.ask(ctx, scripts, caret.head, Ask::Signature));
        }
    }

    fn key(&mut self, ctx: &Context, scripts: &mut Scripts, key: Key, held: Modifiers) {
        let now = self.now;
        let (ctrl, shift, alt) = (held.command || held.ctrl, held.shift, held.alt);
        if self.about.by_key {
            self.about = About::default();
        }
        if !ctrl && !alt && self.in_list(key, shift) {
            return;
        }
        let page = self.view.page();
        let document = &mut self.document;
        let mut go = |to: Move| editing::go(document, to, shift);
        match (key, ctrl, alt) {
            (Key::ArrowUp | Key::ArrowDown, true, true) => {
                editing::add_caret(document, key == Key::ArrowDown);
            }
            (Key::ArrowUp | Key::ArrowDown, false, true) if shift => {
                editing::double_lines(document, key == Key::ArrowDown, now);
            }
            (Key::ArrowUp | Key::ArrowDown, false, true) => {
                editing::move_lines(document, key == Key::ArrowDown, now);
            }
            (Key::ArrowLeft, false, true) => self.back(),
            (Key::ArrowLeft, true, false) => go(Move::WordLeft),
            (Key::ArrowRight, true, false) => go(Move::WordRight),
            (Key::ArrowLeft, false, false) => go(Move::Left),
            (Key::ArrowRight, false, false) => go(Move::Right),
            (Key::ArrowUp, false, false) => go(Move::Up),
            (Key::ArrowDown, false, false) => go(Move::Down),
            (Key::PageUp, false, false) => go(Move::Pages(-page)),
            (Key::PageDown, false, false) => go(Move::Pages(page)),
            (Key::Home, true, false) => go(Move::TextStart),
            (Key::End, true, false) => go(Move::TextEnd),
            (Key::Home, false, false) => go(Move::LineStart),
            (Key::End, false, false) => go(Move::LineEnd),
            (Key::Enter, false, false) => editing::new_line(document, &self.colors, now),
            (Key::Enter, true, false) => {
                // Below this line, wherever the caret is in it.
                editing::go(document, Move::LineEnd, false);
                editing::new_line(document, &self.colors, now);
            }
            (Key::Backspace, _, false) => editing::erase(document, false, ctrl, now),
            (Key::Delete, _, false) => editing::erase(document, true, ctrl, now),
            (Key::Tab, false, false) if !self.tab_leaves => match shift {
                true => editing::outdent(document, now),
                false => editing::indent(document, now),
            },
            (Key::A, true, false) => editing::select_all(document),
            (Key::D, true, false) => editing::select_next(document),
            (Key::K, true, false) if shift => editing::delete_lines(document, now),
            (Key::M, true, false) => {
                self.tab_leaves ^= true;
                let text = match self.tab_leaves {
                    true => "Tab goes to the next control. Ctrl+M changes it back",
                    false => "Tab indents",
                };
                self.notice = Some(text.to_owned());
            }
            (Key::B, true, false) if shift => editing::to_partner(document, &self.colors),
            (Key::Z, true, false) if shift => document.redo(),
            (Key::Z, true, false) => document.undo(),
            (Key::Y, true, false) => document.redo(),
            (Key::Space, true, false) => {
                let (at, ask) = (
                    document.caret().head,
                    if shift { Ask::Signature } else { Ask::Complete },
                );
                let ticket = Some(self.ask(ctx, scripts, at, ask));
                if shift {
                    self.helping = ticket;
                } else {
                    self.listing = ticket;
                }
            }
            (Key::F8, false, false) => self.next_problem(!shift),
            (Key::F3, false, false) => {
                self.find.open = true;
                self.find.step(document, !shift);
            }
            (Key::Escape, false, false) => {
                if self.list.is_some() || self.help.is_some() || self.listing.is_some() {
                    self.close_popups();
                } else if document.carets().len() > 1 || !document.caret().is_empty() {
                    let head = document.caret().head;
                    document.set_caret(Caret::at(head));
                } else if self.find.open {
                    self.find.open = false;
                } else {
                    self.uses = None;
                }
            }
            _ => {
                let own = self.commands.iter().find(|command| {
                    command.shortcut.is_some_and(|shortcut| {
                        shortcut.key == key && held.matches_exact(shortcut.modifiers)
                    })
                });
                // Cut, copy and paste come as events of their own.
                let own = own.map(|command| command.id);
                if let Some(id) = own.filter(|id| !matches!(*id, "cut" | "copy" | "paste")) {
                    self.perform(ctx, scripts, id);
                }
            }
        }
    }

    /// Keys that belong to the list while it is open.
    fn in_list(&mut self, key: Key, shift: bool) -> bool {
        let Some(list) = &mut self.list else {
            return false;
        };
        match key {
            Key::ArrowDown if !shift => list.step(1),
            Key::ArrowUp if !shift => list.step(-1),
            Key::PageDown => list.step(9),
            Key::PageUp => list.step(-9),
            Key::Enter if list.is_written() => {
                self.list = None;
                return false;
            }
            Key::Enter | Key::Tab if !shift => {
                let chosen = list.chosen().cloned();
                let start = list.start;
                self.list = None;
                if let Some(chosen) = chosen {
                    self.accept(start, &chosen);
                }
            }
            _ => return false,
        }
        true
    }

    /// Writes an entry of the list, at every caret behind the same letters.
    fn accept(&mut self, start: usize, chosen: &Completion) {
        let text = self.document.text();
        let main = self.document.caret().head;
        let typed = text.as_str()[start..main].to_owned();
        let mut edits = Vec::new();
        let mut carets = Vec::new();
        let mut moved = 0_isize;
        for caret in self.document.carets() {
            let at = caret.head;
            if !caret.is_empty() || !text.as_str()[..at].ends_with(&typed) {
                continue;
            }
            let start = at - typed.len();
            let mut range = start..at;
            let mut new = chosen.insert.clone();
            if chosen.needs_colon && text.char_before(start) == Some('.') {
                range.start -= 1;
                new.insert(0, ':');
            }
            let end = range.start.wrapping_add_signed(moved) + new.len();
            carets.push(Caret::at(end - chosen.back.min(new.len())));
            moved += new.len() as isize - range.len() as isize;
            edits.push(Edit::new(range, new));
        }
        self.document
            .change("Complete", (Kind::Whole, self.now), edits, Some(carets));
        self.show_caret();
    }

    // --- The mouse ---------------------------------------------------------

    fn mouse(&mut self, ui: &Ui, response: &Response, scripts: &mut Scripts) {
        let ctx = ui.ctx();
        let (held, pressed) = ui.input(|input| (input.modifiers, input.pointer.primary_pressed()));
        let Some(pos) = response.interact_pointer_pos().or(response.hover_pos()) else {
            if !self.about.by_key {
                self.about = About::default();
            }
            return;
        };
        let look = self.look(None);
        let at = self.view.at(ui, &look, pos);
        let word = self.view.word_at(ui, &look, pos);
        let text = self.document.text();
        let line = text.line_of(at);
        let whole = text.line_range(line).start..(text.line_range(line).end + 1).min(text.len());
        let command = held.command || held.ctrl;
        let own = response.is_pointer_button_down_on();
        if own && pressed {
            self.close_popups();
            self.notice = None;
            if let Some(line) = self.view.stop_line(pos) {
                self.dragged = None;
                if line < self.document.text().lines() {
                    self.switch_stop(scripts, whole.start);
                }
            } else if self.view.is_beside(pos) {
                self.document.set_caret(Caret::new(whole.start, whole.end));
                self.dragged = Some(whole.clone());
            } else if held.shift {
                let anchor = self.document.caret().anchor;
                self.document.set_caret(Caret::new(anchor, at));
                self.dragged = Some(anchor..anchor);
            } else if held.alt {
                let mut carets = self.document.carets().to_vec();
                // A second click takes it away.
                match carets.iter().position(|caret| *caret == Caret::at(at)) {
                    Some(same) if carets.len() > 1 => _ = carets.remove(same),
                    _ => carets.push(Caret::at(at)),
                }
                let main = carets.len() - 1;
                self.document.set_carets(carets, main);
            } else {
                self.document.set_caret(Caret::at(at));
                self.dragged = Some(at..at);
            }
            self.view.still = self.now;
            if command && !held.alt && !held.shift {
                self.dragged = None;
                self.perform(ctx, scripts, "define");
            }
        } else if response.dragged_by(PointerButton::Primary)
            && let Some(from) = self.dragged.clone()
        {
            let caret = if at < from.start {
                Caret::new(from.end, at)
            } else {
                let lines = !from.is_empty();
                Caret::new(
                    from.start,
                    if lines {
                        whole.end.max(from.end)
                    } else {
                        at.max(from.end)
                    },
                )
            };
            if caret != self.document.caret() {
                self.document.set_caret(caret);
                self.show_caret();
            }
        }
        if !self.view.is_beside(pos) && !command {
            if response.triple_clicked() {
                self.document.set_caret(Caret::new(whole.start, whole.end));
            } else if response.double_clicked() {
                let word = self.document.text().word(at);
                if !word.is_empty() {
                    self.document.set_caret(Caret::new(word.start, word.end));
                }
            }
        }
        if response.drag_stopped() || response.clicked() {
            self.dragged = None;
            let caret = self.document.caret();
            if !caret.is_empty() {
                offer_selection(ctx, self.text()[caret.range()].to_owned());
            }
        }
        if response.secondary_clicked() {
            // The menu is about what is under the pointer, or about the selection there.
            let caret = self.document.caret();
            if !caret.range().contains(&at) {
                self.document.set_caret(Caret::at(at));
            }
            self.close_popups();
        }
        let middle = ui.input(|input| input.pointer.button_pressed(PointerButton::Middle));
        if response.contains_pointer()
            && middle
            && let Some(pasted) = middle_click_paste(ctx)
        {
            self.document.set_caret(Caret::at(at));
            editing::paste(&mut self.document, &self.colors, &pasted, false, self.now);
            self.wants_focus = true;
        }
        self.rest(ctx, response, scripts, word, pos);
    }

    /// Explains what the pointer rests on.
    fn rest(
        &mut self,
        ctx: &Context,
        response: &Response,
        scripts: &mut Scripts,
        word: Option<Range<usize>>,
        pos: Pos2,
    ) {
        if self.about.by_key {
            return;
        }
        let pressed = ctx.input(|input| input.pointer.any_down());
        // On the way to the box, the pointer crosses other words.
        let inside = self
            .about
            .area
            .is_some_and(|area| area.expand(6.0).contains(pos));
        let word = word.filter(|_| response.contains_pointer() && !pressed);
        let same = self.about.over.as_ref().map(|(over, _)| over) == word.as_ref();
        if !same && !inside {
            self.about = About::default();
            self.about.over = word.map(|word| (word, self.now));
        }
        let Some((over, since)) = self.about.over.clone() else {
            return;
        };
        let waited = self.now - since;
        if waited < REST {
            ctx.request_repaint_after(std::time::Duration::from_secs_f64(REST - waited));
        } else if !self.about.asked {
            self.explain(ctx, scripts, over, false);
            // It has rested already.
            if let Some((_, start)) = &mut self.about.over {
                *start = since;
            }
        }
    }

    // --- Showing -----------------------------------------------------------

    fn look(&self, link: Option<Range<usize>>) -> Look<'_> {
        Look {
            document: &self.document,
            colors: &self.colors,
            marks: &self.marks,
            stops: &self.stops,
            standing: self.standing.and_then(|(_, at)| at),
            hits: self.find.hits(),
            preedit: &self.preedit,
            focused: self.listens,
            link,
        }
    }

    /// Shows the script in all the space of `ui`.
    pub fn show(&mut self, ui: &mut Ui, scripts: &mut Scripts) {
        let ctx = ui.ctx().clone();
        self.now = ctx.input(|input| input.time);
        self.document.watch(&ctx);
        self.follow(&ctx, scripts);
        self.receive(scripts);
        for id in std::mem::take(&mut self.waiting) {
            self.perform(&ctx, scripts, &id);
        }
        let id = ui.make_persistent_id("script");
        let p = Palette::of(ui);
        let bar = Frame::new()
            .fill(p.bar)
            .inner_margin(Margin::symmetric(6, 3));

        if self.document.is_contested() {
            Panel::top(id.with("contested"))
                .frame(bar)
                .show(ui, |ui| self.contest(ui));
        }
        if self.find.open {
            let shown = Panel::top(id.with("find bar")).frame(bar);
            let asks = shown
                .show(ui, |ui| self.find.show(ui, id, &mut self.document))
                .inner;
            match asks {
                Some(Asks::Show) => self.show_caret(),
                Some(Asks::Leave) => self.wants_focus = true,
                None => {}
            }
        }
        Panel::bottom(id.with("place")).frame(bar).show(ui, |ui| {
            ui.label(RichText::new(self.status()).color(p.text_weak));
        });
        if self.uses.is_some() {
            let panel = Panel::bottom(id.with("uses")).frame(bar).resizable(true);
            panel.default_size(150.0).show(ui, |ui| self.show_uses(ui));
        }

        let rect = ui.available_rect_before_wrap();
        let response = ui.interact(rect, id, Sense::click_and_drag());
        if std::mem::take(&mut self.wants_focus) || response.is_pointer_button_down_on() {
            response.request_focus();
        }
        self.listens = response.has_focus();
        if self.listens {
            // Whoever asks whether somebody types has to know.
            TextEditState::default().store(&ctx, id);
            self.keys(ui, id, scripts);
        } else {
            self.preedit.clear();
        }
        self.mouse(ui, &response, scripts);
        self.follow(&ctx, scripts);
        self.find.update(&self.document);

        let command = ctx.input(|input| input.modifiers.command || input.modifiers.ctrl);
        let over = response.hover_pos().filter(|_| response.contains_pointer());
        let link = over
            .filter(|_| command)
            .and_then(|pos| self.view.word_at(ui, &self.look(None), pos));
        if response.contains_pointer() {
            let beside = over.is_some_and(|pos| self.view.is_beside(pos));
            let stop = over.and_then(|pos| self.view.stop_line(pos));
            ctx.set_cursor_icon(match (link.is_some() || stop.is_some(), beside) {
                (true, _) => CursorIcon::PointingHand,
                (_, true) => CursorIcon::Default,
                _ => CursorIcon::Text,
            });
        }
        let look = Look {
            document: &self.document,
            colors: &self.colors,
            marks: &self.marks,
            stops: &self.stops,
            standing: self.standing.and_then(|(_, at)| at),
            hits: self.find.hits(),
            preedit: &self.preedit,
            focused: self.listens,
            link,
        };
        self.view.show(ui, id, rect, &look);
        self.describe(&ctx, &response);
        if self.listens {
            self.blink(ui, rect);
        }
        self.popups(ui, id, scripts);
        let entries = MENU.map(|id| match id {
            "" => MenuEntry::Separator,
            id => MenuEntry::Command(id),
        });
        if let Some(picked) = context_menu(&response, &mut self.commands, &entries) {
            self.waiting.push(picked.to_owned());
            self.wants_focus = !matches!(picked, "find" | "replace" | "line" | "rename");
        }
        if let Some(prompt) = self.prompt.take() {
            self.prompt(ui, id, rect, prompt, scripts);
        }
        if !self.waiting.is_empty() {
            ctx.request_repaint();
        }
    }

    fn contest(&mut self, ui: &mut Ui) {
        let p = Palette::of(ui);
        ui.horizontal(|ui| {
            ui.label(RichText::new("Another program changed the file.").color(p.warning));
            if ui.add(Button::new("Read Again")).clicked() {
                self.notice = self.document.reload().err();
            }
            if ui.add(Button::new("Keep Mine")).clicked() {
                self.notice = self.document.save().err();
            }
        });
    }

    fn status(&self) -> String {
        if let Some(notice) = &self.notice {
            return notice.clone();
        }
        let text = self.document.text();
        let at = self.document.caret().head;
        let line = text.line_of(at);
        let start = text.line_range(line).start;
        let column = text.as_str()[start..at].chars().count();
        let mut status = format!("Line {}, column {}", line + 1, column + 1);
        match self.document.carets().len() {
            1 => {}
            many => status += &format!("   ·   {many} carets"),
        }
        if let Some(stop) = self.stop_at(at).map(|there| &self.stops[there]) {
            status += "   ·   Breakpoint";
            let what = about(&stop.what);
            if !what.is_empty() {
                status += &format!(" {what}");
            }
            if !stop.known {
                status += ", once this is saved";
            }
        }
        let range = text.line_range(line);
        let here = |mark: &&Mark| mark.range.start <= range.end && mark.range.end >= range.start;
        if let Some(mark) = self
            .marks
            .iter()
            .filter(here)
            .min_by_key(|mark| mark.severity)
        {
            let first = mark.text.lines().next().unwrap_or_default();
            status += &format!("   ·   {first}");
        }
        status
    }

    fn show_uses(&mut self, ui: &mut Ui) {
        let mut close = false;
        let mut picked = None;
        if let Some(uses) = &self.uses {
            ui.horizontal(|ui| {
                let count = match uses.len() {
                    1 => "1 place".to_owned(),
                    many => format!("{many} places"),
                };
                ui.label(count);
                close = ui
                    .add(Button::icon_only(Icon::Close, "Close uses"))
                    .clicked();
            });
            let row = theme::size::CONTROL;
            ScrollArea::vertical()
                .auto_shrink(false)
                .show_rows(ui, row, uses.len(), |ui, rows| {
                    for one in &uses[rows] {
                        let place = format!("{}:{}", one.path, one.at.line + 1);
                        ui.push_id((&one.path, one.at.line, one.at.column), |ui| {
                            if parts::line(ui, Icon::Script, "Use", &one.line, &place, false)
                                .clicked()
                            {
                                picked = Some((one.path.clone(), one.at));
                            }
                        });
                    }
                });
        }
        if let Some((path, at)) = picked {
            self.jump(path, at);
        }
        if close {
            self.uses = None;
            self.wants_focus = true;
        }
    }

    /// What screen readers and tests hear of the text: the part that shows is enough, and the
    /// whole of it would be sent again with every key.
    fn describe(&self, ctx: &Context, response: &Response) {
        response.widget_info(|| {
            let text = self.document.text();
            let shown = (0..text.lines())
                .filter(|&line| self.view.shows(text, text.line_range(line).start));
            let shown: Vec<&str> = shown.map(|line| text.line(line)).collect();
            let mut info = WidgetInfo::text_edit(true, "", shown.join("\n"), "");
            info.label = Some(self.document.path().to_owned());
            info
        });
        ctx.accesskit_node_builder(response.id, |node| {
            node.set_role(accesskit::Role::MultilineTextInput);
            node.set_label(self.document.path());
        });
    }

    /// Keeps the caret blinking, and tells input methods where it is.
    fn blink(&self, ui: &Ui, rect: Rect) {
        let ctx = ui.ctx();
        if ui.visuals().text_cursor.blink {
            ctx.request_repaint_after(std::time::Duration::from_millis(500));
        }
        let at = self.document.caret().head;
        if let Some(caret) = self.view.rect_of(ui, &self.look(None), at..at) {
            ctx.output_mut(|output| {
                output.ime = Some(IMEOutput {
                    purpose: IMEPurpose::Normal,
                    rect,
                    cursor_rect: caret,
                    should_interrupt_composition: false,
                });
            });
        }
    }

    fn popups(&mut self, ui: &Ui, id: Id, scripts: &mut Scripts) {
        let ctx = ui.ctx();
        let at = self.document.caret().head;
        if !self.listens {
            (self.list, self.listing, self.help) = (None, None, None);
        }
        let look = self.look(None);
        let text = self.document.text();
        let caret = self
            .view
            .rect_of(ui, &look, at..at)
            .filter(|_| self.view.shows(text, at));
        if let (Some(place), Some(help)) = (caret, &self.help) {
            popups::signature(ctx, id.with("signature"), place, help);
        }
        let start = self.list.as_ref().map(|list| list.start);
        let place = start.and_then(|start| self.view.rect_of(ui, &look, start..start));
        if let (Some(place), Some(_), Some(list)) = (place, caret, &mut self.list)
            && list.show(ctx, id.with("list"), place)
        {
            let (start, chosen) = (list.start, list.chosen().cloned());
            self.list = None;
            if let Some(chosen) = chosen {
                self.accept(start, &chosen);
                self.follow(ctx, scripts);
            }
        }
        let Some((over, _)) = self.about.over.clone() else {
            return;
        };
        // An answer that is still to come would make the box jump.
        if self.about.ticket.is_some() || self.list.is_some() {
            return;
        }
        let waited = self
            .about
            .over
            .as_ref()
            .is_some_and(|(_, since)| self.now - since > REST);
        let touches = |mark: &&Mark| mark.range.start <= over.end && mark.range.end >= over.start;
        let marks: Vec<&Mark> = self.marks.iter().filter(touches).collect();
        let expression = self.about.expression.as_deref();
        let worth = scripts.standing.as_ref().zip(expression);
        let worth = worth.and_then(|(standing, text)| {
            let worth = standing.worth(text)?;
            Some(format!("{text} = {worth}"))
        });
        let nothing = marks.is_empty() && self.about.hover.is_none() && worth.is_none();
        if nothing || !(waited || self.about.by_key) {
            return;
        }
        if let Some(place) = self.view.rect_of(ui, &self.look(None), over) {
            let hover = (self.about.hover.as_ref(), worth.as_deref());
            self.about.area = Some(popups::hover(ctx, id.with("about"), place, hover, &marks));
        }
    }

    fn prompt(&mut self, ui: &Ui, id: Id, rect: Rect, mut prompt: Prompt, scripts: &mut Scripts) {
        let ctx = ui.ctx();
        let (name, place) = match prompt.kind {
            PromptKind::Rename(at) => ("New name", self.view.rect_of(ui, &self.look(None), at..at)),
            PromptKind::Line => ("Line", None),
            PromptKind::Condition(at) | PromptKind::Skip(at) | PromptKind::Log(at) => (
                match prompt.kind {
                    PromptKind::Condition(_) => "Only if this is true",
                    PromptKind::Skip(_) => "Passes to let go by",
                    _ => "Write this, such as: speed is {speed}",
                },
                self.view.rect_of(ui, &self.look(None), at..at),
            ),
        };
        let place = place.map_or(rect.center_top() - vec2(100.0, -20.0), |place| {
            place.left_bottom()
        });
        let field = id.with("prompt");
        let (enter, escape) = ctx.input(|input| {
            (
                input.key_pressed(Key::Enter),
                input.key_pressed(Key::Escape),
            )
        });
        let area = Area::new(id.with("prompt area"))
            .order(Order::Foreground)
            .fixed_pos(place);
        let shown = area.show(ctx, |ui| {
            let p = Palette::of(ui);
            let frame = Frame::new().fill(p.panel).inner_margin(Margin::same(6));
            let frame = frame.stroke(studio_ui::Stroke::new(1.0, p.border));
            frame
                .show(ui, |ui| {
                    let shown = TextField::new(name)
                        .hint(name)
                        .id(field)
                        .width(200.0)
                        .code();
                    let shown = shown.show(ui, &mut prompt.text);
                    if std::mem::take(&mut prompt.fresh) {
                        shown.response.request_focus();
                        select_all(ui, field, &prompt.text);
                    }
                    if let Some(notice) = &self.notice {
                        ui.label(RichText::new(notice).color(p.error));
                    }
                    shown.response.lost_focus()
                })
                .inner
        });
        if escape {
            self.notice = None;
            self.wants_focus = true;
            return;
        }
        if !shown.inner || !enter {
            // A click somewhere else gives it up.
            if !shown.inner || self.renaming.is_some() {
                self.prompt = Some(prompt);
            }
            return;
        }
        match prompt.kind {
            PromptKind::Condition(at) | PromptKind::Skip(at) | PromptKind::Log(at) => {
                let text = prompt.text.trim();
                let some = (!text.is_empty()).then(|| text.to_owned());
                let skip = match prompt.kind {
                    PromptKind::Skip(_) if some.is_some() => match text.parse() {
                        Ok(skip) => skip,
                        Err(_) => {
                            self.notice = Some("This is no number of passes".to_owned());
                            prompt.fresh = true;
                            self.prompt = Some(prompt);
                            return;
                        }
                    },
                    _ => 0,
                };
                let stop = self.set_stop(at);
                match prompt.kind {
                    PromptKind::Condition(_) => stop.condition = some,
                    PromptKind::Skip(_) => stop.skip = skip,
                    _ => stop.log = some,
                }
                self.notice = None;
                self.note_stops(scripts);
                self.wants_focus = true;
            }
            PromptKind::Line => {
                if let Ok(line) = prompt.text.trim().parse::<u32>() {
                    self.trail.push(self.document.caret().head);
                    self.go_to(Place::new(line.saturating_sub(1), 0));
                }
                self.wants_focus = true;
            }
            PromptKind::Rename(at) => {
                let ask = Ask::Rename(prompt.text.trim().to_owned());
                prompt.text = prompt.text.trim().to_owned();
                self.notice = None;
                let ticket = self.ask(ctx, scripts, at, ask);
                self.renaming = Some((ticket, self.document.state()));
                // It stays for another try if the name does not do.
                prompt.fresh = true;
                self.prompt = Some(prompt);
            }
        }
    }
}
