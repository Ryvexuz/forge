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
        new("copy", "Copy").icon(Icon::Copy).shortcut(ctrl(Key::C)),
        new("paste", "Move Here").shortcut(ctrl(Key::V)),
        new("duplicate", "Duplicate").shortcut(ctrl(Key::D)),
        new("bring_in", "Bring In Files…").icon(Icon::Folder),
        new("again", "Bring In Again").icon(Icon::Reset),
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
        new("save_search", "Save This Search…").icon(Icon::Search),
        new("collect", "New Collection from These…").icon(Icon::Plus),
        new("kept_rename", "Rename…").icon(Icon::Letter),
        new("kept_update", "Use the Filters That Are Set Now"),
        new("kept_delete", "Delete").icon(Icon::Trash),
        new("look", "Look for Changes Now"),
        new("folders", "Show Folders").checked(true),
        new("details", "Show Details").checked(true),
    ])
}

/// On a collection and on a saved search.
pub const ON_COLLECTION: [MenuEntry; 1] = [MenuEntry::Command("kept_delete")];
pub const ON_SEARCH: [MenuEntry; 3] = [
    MenuEntry::Command("kept_rename"),
    MenuEntry::Command("kept_update"),
    MenuEntry::Command("kept_delete"),
];

/// On files and folders.
pub const ON_FILES: [MenuEntry; 16] = [
    MenuEntry::Command("open"),
    MenuEntry::Separator,
    MenuEntry::Command("cut"),
    MenuEntry::Command("copy"),
    MenuEntry::Command("paste"),
    MenuEntry::Command("duplicate"),
    MenuEntry::Separator,
    MenuEntry::Command("rename"),
    MenuEntry::Command("delete"),
    MenuEntry::Command("new_folder"),
    MenuEntry::Separator,
    MenuEntry::Command("again"),
    MenuEntry::Command("users"),
    MenuEntry::Command("collect"),
    MenuEntry::Command("copy_path"),
    MenuEntry::Command("undo"),
];

/// Behind the button at the top.
pub const MORE: [MenuEntry; 12] = [
    MenuEntry::Command("bring_in"),
    MenuEntry::Command("new_folder"),
    MenuEntry::Command("undo"),
    MenuEntry::Command("redo"),
    MenuEntry::Separator,
    MenuEntry::Command("save_search"),
    MenuEntry::Command("deleted"),
    MenuEntry::Command("look"),
    MenuEntry::Separator,
    MenuEntry::Command("folders"),
    MenuEntry::Command("details"),
    MenuEntry::Command("up"),
];
