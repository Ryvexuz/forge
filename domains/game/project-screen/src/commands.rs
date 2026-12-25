//! What can be done with files, for the menus and the keyboard.

use studio_ui::controls::menu::MenuEntry;
use studio_ui::{Command, CommandSet, Icon, Key, Modifiers, Shortcut};

pub fn all() -> CommandSet {
    let new = |id, title: &str| Command::new(id, "Files", title);
    let (ctrl, ctrl_shift) = (Shortcut::ctrl, Shortcut::ctrl_shift);
    let alt = |key| Shortcut::new(Modifiers::ALT, key);
    CommandSet::new([
        new("open", "Open"),
        new("rename", "Rename")
            .icon(Icon::Letter)
            .shortcut(Shortcut::plain(Key::F2)),
        new("delete", "Delete…")
            .icon(Icon::Trash)
            .shortcut(Shortcut::plain(Key::Delete)),
        new("new_folder", "New Folder")
            .icon(Icon::Plus)
            .shortcut(ctrl_shift(Key::N)),
        // With both of these, files are moved without dragging.
        new("cut", "Cut").shortcut(ctrl(Key::X)),
        new("paste", "Move Here").shortcut(ctrl(Key::V)),
        new("users", "Find What Uses It").icon(Icon::Search),
        new("copy_path", "Copy Path")
            .icon(Icon::Copy)
            .shortcut(ctrl_shift(Key::C)),
        new("undo", "Undo").icon(Icon::Undo).shortcut(ctrl(Key::Z)),
        new("redo", "Redo")
            .icon(Icon::Redo)
            .shortcut(ctrl_shift(Key::Z)),
        new("back", "Back")
            .icon(Icon::ChevronLeft)
            .shortcut(alt(Key::ArrowLeft)),
        new("forward", "Forward")
            .icon(Icon::ChevronRight)
            .shortcut(alt(Key::ArrowRight)),
        new("up", "Folder Above")
            .icon(Icon::ChevronUp)
            .shortcut(alt(Key::ArrowUp)),
        new("deleted", "Deleted Files…").icon(Icon::Trash),
        new("look", "Look for Changes Now"),
        new("folders", "Show Folders").checked(true),
        new("details", "Show Details").checked(true),
    ])
}

/// On files and folders.
pub const ON_FILES: [MenuEntry; 12] = [
    MenuEntry::Command("open"),
    MenuEntry::Separator,
    MenuEntry::Command("cut"),
    MenuEntry::Command("paste"),
    MenuEntry::Separator,
    MenuEntry::Command("rename"),
    MenuEntry::Command("delete"),
    MenuEntry::Command("new_folder"),
    MenuEntry::Separator,
    MenuEntry::Command("users"),
    MenuEntry::Command("copy_path"),
    MenuEntry::Command("undo"),
];

/// Behind the button at the top.
pub const MORE: [MenuEntry; 10] = [
    MenuEntry::Command("new_folder"),
    MenuEntry::Command("undo"),
    MenuEntry::Command("redo"),
    MenuEntry::Separator,
    MenuEntry::Command("deleted"),
    MenuEntry::Command("look"),
    MenuEntry::Separator,
    MenuEntry::Command("folders"),
    MenuEntry::Command("details"),
    MenuEntry::Command("up"),
];
