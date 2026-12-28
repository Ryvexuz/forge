//! One list of commands behind menus, toolbars, the palette and shortcuts.
//!
//! A command is described once. Whether someone picks it from a menu, presses
//! its shortcut or finds it in the palette, Studio gets the same id back.

use egui::{Context, Event, Key, Modifiers};
use reflect::command::Loose;

use crate::Icon;

/// A key with its modifiers, such as Ctrl+Shift+P.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Shortcut {
    pub modifiers: Modifiers,
    pub key: Key,
}

impl Shortcut {
    pub const fn new(modifiers: Modifiers, key: Key) -> Self {
        Self { modifiers, key }
    }

    pub const fn plain(key: Key) -> Self {
        Self::new(Modifiers::NONE, key)
    }

    pub const fn ctrl(key: Key) -> Self {
        Self::new(Modifiers::COMMAND, key)
    }

    pub const fn ctrl_shift(key: Key) -> Self {
        Self::new(Modifiers::COMMAND.plus(Modifiers::SHIFT), key)
    }

    pub const fn alt(key: Key) -> Self {
        Self::new(Modifiers::ALT, key)
    }

    /// The way it is written in menus: `Ctrl+Shift+P`.
    pub fn text(&self) -> String {
        let mut text = String::new();
        for (held, name) in [
            (self.modifiers.ctrl || self.modifiers.command, "Ctrl+"),
            (self.modifiers.alt, "Alt+"),
            (self.modifiers.shift, "Shift+"),
        ] {
            if held {
                text += name;
            }
        }
        text += match self.key {
            Key::ArrowUp => "Up",
            Key::ArrowDown => "Down",
            Key::ArrowLeft => "Left",
            Key::ArrowRight => "Right",
            Key::PageUp => "Page Up",
            Key::PageDown => "Page Down",
            Key::Minus => "-",
            Key::Plus => "+",
            Key::Equals => "=",
            Key::Comma => ",",
            Key::Period => ".",
            Key::Slash => "/",
            Key::Backslash => "\\",
            Key::Semicolon => ";",
            Key::Quote => "'",
            Key::OpenBracket => "[",
            Key::CloseBracket => "]",
            Key::Backtick => "`",
            key => key.name(),
        };
        text
    }

    /// Whether a text field needs this key itself while someone types.
    fn belongs_to_text(&self) -> bool {
        let m = self.modifiers;
        if !(m.ctrl || m.command || m.alt) {
            // Function keys type nothing.
            return !self.is_function_key();
        }
        if m.alt {
            return false;
        }
        matches!(
            self.key,
            Key::A
                | Key::C
                | Key::V
                | Key::X
                | Key::Y
                | Key::Z
                | Key::ArrowLeft
                | Key::ArrowRight
                | Key::ArrowUp
                | Key::ArrowDown
                | Key::Home
                | Key::End
                | Key::Backspace
                | Key::Delete
        )
    }

    fn is_function_key(&self) -> bool {
        let name = self.key.name();
        name.len() >= 2 && name.starts_with('F') && name[1..].bytes().all(|b| b.is_ascii_digit())
    }

    /// Takes the key out of this frame's input if it was pressed. Extra
    /// modifiers do not match: Ctrl+Shift+S is not Ctrl+S.
    pub fn consume(&self, ctx: &Context) -> bool {
        if ctx.text_edit_focused() && self.belongs_to_text() {
            return false;
        }
        ctx.input_mut(|input| {
            let before = input.events.len();
            input.events.retain(|event| {
                !matches!(event, Event::Key { key, pressed: true, modifiers, repeat: false, .. }
                    if *key == self.key && modifiers.matches_exact(self.modifiers))
            });
            input.events.len() != before
        })
    }
}

/// Something a person can ask Studio to do.
#[derive(Clone, Debug)]
pub struct Command {
    pub id: &'static str,
    pub title: String,
    /// The menu or area it belongs to. Shown in the palette.
    pub category: String,
    pub icon: Option<Icon>,
    pub shortcut: Option<Shortcut>,
    pub enabled: bool,
    /// `Some` for commands that switch something on and off.
    pub checked: Option<bool>,
    /// What it does: a command of the program's own table and the inputs for it, so that buttons,
    /// scripts and agents all do the same. See [`reflect::command`].
    pub call: Option<(String, Loose)>,
}

impl Command {
    pub fn new(id: &'static str, category: impl Into<String>, title: impl Into<String>) -> Self {
        Self {
            id,
            title: title.into(),
            category: category.into(),
            icon: None,
            shortcut: None,
            enabled: true,
            checked: None,
            call: None,
        }
    }

    pub fn calls(mut self, name: impl Into<String>, inputs: impl Into<Loose>) -> Self {
        self.call = Some((name.into(), inputs.into()));
        self
    }

    pub fn icon(mut self, icon: Icon) -> Self {
        self.icon = Some(icon);
        self
    }

    pub fn shortcut(mut self, shortcut: Shortcut) -> Self {
        self.shortcut = Some(shortcut);
        self
    }

    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    pub fn checked(mut self, checked: bool) -> Self {
        self.checked = Some(checked);
        self
    }
}

/// Every command, and which ones were used last.
#[derive(Clone, Debug, Default)]
pub struct CommandSet {
    commands: Vec<Command>,
    recent: Vec<&'static str>,
}

impl CommandSet {
    pub fn new(commands: impl IntoIterator<Item = Command>) -> Self {
        let mut set = Self::default();
        for command in commands {
            set.add(command);
        }
        set
    }

    /// Adds a command.
    ///
    /// # Panics
    /// If the id or the shortcut is already taken. Two commands on one shortcut
    /// is a mistake in the program, and one of them could never be reached.
    pub fn add(&mut self, command: Command) {
        for other in &self.commands {
            assert_ne!(other.id, command.id, "command id used twice");
            if let (Some(a), Some(b)) = (other.shortcut, command.shortcut) {
                assert!(
                    a != b,
                    "{} and {} share the shortcut {}",
                    other.id,
                    command.id,
                    a.text()
                );
            }
        }
        self.commands.push(command);
    }

    pub fn iter(&self) -> impl Iterator<Item = &Command> {
        self.commands.iter()
    }

    pub fn get(&self, id: &str) -> Option<&Command> {
        self.commands.iter().find(|command| command.id == id)
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut Command> {
        self.commands.iter_mut().find(|command| command.id == id)
    }

    /// Notes that a command was used, so the palette lists it first.
    pub fn note_used(&mut self, id: &'static str) {
        self.recent.retain(|&other| other != id);
        self.recent.insert(0, id);
        self.recent.truncate(12);
    }

    /// Place in the list of recently used commands, latest first.
    pub fn recency(&self, id: &str) -> Option<usize> {
        self.recent.iter().position(|&other| other == id)
    }

    /// The commands whose shortcut was pressed in this frame. Call it before
    /// the controls run. Keys that a focused text field needs stay with it, and
    /// nothing fires while a dialog is open.
    pub fn take_shortcuts(&mut self, ctx: &Context) -> Vec<&'static str> {
        if ctx.memory(|memory| memory.top_modal_layer().is_some()) {
            return Vec::new();
        }
        let pressed: Vec<_> = self
            .commands
            .iter()
            .filter(|command| {
                command.enabled
                    && command
                        .shortcut
                        .is_some_and(|shortcut| shortcut.consume(ctx))
            })
            .map(|command| command.id)
            .collect();
        for &id in &pressed {
            self.note_used(id);
        }
        pressed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcuts_are_written_the_usual_way() {
        assert_eq!(Shortcut::ctrl_shift(Key::P).text(), "Ctrl+Shift+P");
        assert_eq!(Shortcut::alt(Key::ArrowUp).text(), "Alt+Up");
        assert_eq!(Shortcut::plain(Key::F2).text(), "F2");
        assert_eq!(Shortcut::ctrl(Key::Equals).text(), "Ctrl+=");
    }

    #[test]
    fn typing_keeps_the_keys_it_needs() {
        assert!(Shortcut::plain(Key::W).belongs_to_text());
        assert!(Shortcut::plain(Key::Delete).belongs_to_text());
        assert!(Shortcut::ctrl(Key::Z).belongs_to_text());
        assert!(!Shortcut::plain(Key::F2).belongs_to_text());
        assert!(!Shortcut::ctrl(Key::S).belongs_to_text());
        assert!(!Shortcut::ctrl_shift(Key::P).belongs_to_text());
    }

    #[test]
    #[should_panic(expected = "share the shortcut Ctrl+S")]
    fn two_commands_cannot_share_a_shortcut() {
        CommandSet::new([
            Command::new("save", "File", "Save").shortcut(Shortcut::ctrl(Key::S)),
            Command::new("sync", "File", "Sync").shortcut(Shortcut::ctrl(Key::S)),
        ]);
    }
}
