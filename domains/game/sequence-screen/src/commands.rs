//! Everything that the editor can be asked to do.

use studio_ui::controls::menu::{Menu, MenuEntry};
use studio_ui::controls::toolbar::ToolbarItem;
use studio_ui::{Command, CommandSet, Icon, Key, Modifiers, Shortcut};

pub fn all() -> CommandSet {
    let new = |id, title: &str| Command::new(id, "Cutscene", title);
    let (plain, ctrl) = (Shortcut::plain, Shortcut::ctrl);
    let (ctrl_shift, alt) = (Shortcut::ctrl_shift, Shortcut::alt);
    let shift = |key| Shortcut::new(Modifiers::SHIFT, key);
    let alt_shift = |key| Shortcut::new(Modifiers::ALT.plus(Modifiers::SHIFT), key);
    CommandSet::new([
        // Time.
        new("to_start", "To the Start")
            .icon(Icon::SkipBack)
            .shortcut(plain(Key::Home)),
        new("step_back", "One Frame Back")
            .icon(Icon::StepBack)
            .shortcut(plain(Key::ArrowLeft)),
        new("run", "Play")
            .icon(Icon::Play)
            .shortcut(plain(Key::Space)),
        new("halt", "Stop and Put Everything Back").icon(Icon::Stop),
        new("step_on", "One Frame On")
            .icon(Icon::StepForward)
            .shortcut(plain(Key::ArrowRight)),
        new("to_end", "To the End")
            .icon(Icon::SkipForward)
            .shortcut(plain(Key::End)),
        new("leap_back", "Ten Frames Back").shortcut(shift(Key::ArrowLeft)),
        new("leap_on", "Ten Frames On").shortcut(shift(Key::ArrowRight)),
        new("slower", "Play Backwards, or Faster So").shortcut(plain(Key::J)),
        new("still", "Stand Still").shortcut(plain(Key::K)),
        new("faster", "Play, or Play Faster").shortcut(plain(Key::L)),
        new("before", "To the Key or Edge Before")
            .icon(Icon::ChevronLeft)
            .shortcut(plain(Key::Comma)),
        new("after", "To the Next Key or Edge")
            .icon(Icon::ChevronRight)
            .shortcut(plain(Key::Period)),
        new("mark_before", "To the Mark or Note Before").shortcut(shift(Key::Comma)),
        new("mark_after", "To the Next Mark or Note").shortcut(shift(Key::Period)),
        new("shot_before", "Loop the Shot Before").shortcut(plain(Key::PageUp)),
        new("shot_after", "Loop the Next Shot").shortcut(plain(Key::PageDown)),
        new("go_to", "Go to Time…").shortcut(ctrl(Key::T)),
        new("again", "Loop")
            .icon(Icon::Reset)
            .shortcut(ctrl(Key::L))
            .checked(false),
        new("range_start", "Loop From Here").shortcut(plain(Key::I)),
        new("range_end", "Loop to Here").shortcut(plain(Key::O)),
        new("range_chosen", "Loop What Is Chosen").shortcut(plain(Key::Slash)),
        new("range_none", "Loop Everything").shortcut(shift(Key::Slash)),
        new("end_here", "End the Sequence Here"),
        new("time_shown", "Another Way to Show Time").shortcut(ctrl_shift(Key::T)),
        // Preview.
        new("preview", "Show in the Level")
            .icon(Icon::Visible)
            .checked(true),
        new("camera", "Look Through the Camera")
            .icon(Icon::Camera)
            .shortcut(ctrl_shift(Key::C))
            .checked(false),
        new("record", "Key What Is Moved")
            .icon(Icon::Record)
            .shortcut(plain(Key::R))
            .checked(false),
        new("sounds", "Hear Its Sounds")
            .icon(Icon::Sound)
            .checked(true),
        // Keys.
        new("key", "Key Everything Here")
            .icon(Icon::Keyframe)
            .shortcut(plain(Key::S)),
        new("key_position", "Key the Position").shortcut(shift(Key::W)),
        new("key_turn", "Key the Turn").shortcut(shift(Key::E)),
        new("key_size", "Key the Size").shortcut(shift(Key::R)),
        new("smooth", "Smooth").shortcut(plain(Key::Num1)),
        new("linear", "Linear").shortcut(plain(Key::Num2)),
        new("hold", "Hold").shortcut(plain(Key::Num3)),
        new("by_hand", "By Hand").shortcut(plain(Key::Num4)),
        new("level", "Level the Handles").shortcut(plain(Key::Num5)),
        new("straighten", "Join the Handles").shortcut(plain(Key::Num6)),
        new("thin_out", "Take Out Needless Keys"),
        new("bake", "Key Every Frame"),
        new("soften", "Soften Unrest"),
        new("unwind", "Turn the Short Way"),
        new("keep_curves", "Keep a Copy to Compare"),
        new("swap_curves", "Swap With the Copy"),
        new("forget_curves", "Forget the Copy"),
        // Items.
        new("select_all", "Select All").shortcut(ctrl(Key::A)),
        new("select_none", "Select Nothing").shortcut(ctrl_shift(Key::A)),
        new("select_before", "Select Everything Before").shortcut(ctrl(Key::OpenBracket)),
        new("select_after", "Select Everything After").shortcut(ctrl(Key::CloseBracket)),
        new("previous", "Select the One Before").shortcut(plain(Key::OpenBracket)),
        new("next", "Select the Next One").shortcut(plain(Key::CloseBracket)),
        new("nudge_back", "Move One Frame Back").shortcut(alt(Key::ArrowLeft)),
        new("nudge_on", "Move One Frame On").shortcut(alt(Key::ArrowRight)),
        new("push_back", "Move Ten Frames Back").shortcut(alt_shift(Key::ArrowLeft)),
        new("push_on", "Move Ten Frames On").shortcut(alt_shift(Key::ArrowRight)),
        new("move_by", "Move By…").shortcut(ctrl(Key::M)),
        new("split", "Split Here").shortcut(ctrl(Key::Slash)),
        new("trim_start", "Begin Here").shortcut(ctrl(Key::Comma)),
        new("trim_end", "End Here").shortcut(ctrl(Key::Period)),
        new("copy", "Copy").icon(Icon::Copy).shortcut(ctrl(Key::C)),
        new("cut", "Cut").shortcut(ctrl(Key::X)),
        new("paste", "Paste Here").shortcut(ctrl(Key::V)),
        new("duplicate", "Duplicate").shortcut(ctrl(Key::D)),
        new("delete", "Delete")
            .icon(Icon::Trash)
            .shortcut(plain(Key::Delete)),
        new("close_gap", "Delete and Close the Gap").shortcut(ctrl(Key::Delete)),
        new("snap", "Snap")
            .icon(Icon::Link)
            .shortcut(plain(Key::N))
            .checked(true),
        new("snap_frames", "To Frames").checked(true),
        new("snap_things", "To Keys and Edges").checked(true),
        new("snap_playhead", "To the Playhead").checked(true),
        new("others_stay", "Overlap and Blend")
            .shortcut(ctrl(Key::Num1))
            .checked(true),
        new("others_pushed", "Push What Follows Along")
            .shortcut(ctrl(Key::Num2))
            .checked(false),
        new("others_replaced", "Replace What Is Covered")
            .shortcut(ctrl(Key::Num3))
            .checked(false),
        // New things.
        new("add_role", "Role…")
            .icon(Icon::Object)
            .shortcut(ctrl_shift(Key::R)),
        new("add_selected", "Roles for What Is Selected"),
        new("add_eye", "Camera From This View").icon(Icon::Camera),
        new("add_cut", "Camera Cut").icon(Icon::Camera),
        new("add_clip", "Clip").icon(Icon::Play),
        new("add_hold", "Hold On To").icon(Icon::Link),
        new("add_sound", "Sound").icon(Icon::Sound),
        new("add_line", "Line").icon(Icon::Letter),
        new("add_mark", "Mark")
            .icon(Icon::Flag)
            .shortcut(plain(Key::M)),
        new("add_note", "Note").shortcut(shift(Key::M)),
        new("add_shot", "Shot").icon(Icon::Play),
        // Tracks.
        new("turn_off", "Turn Off").shortcut(shift(Key::H)),
        new("lock", "Lock").shortcut(shift(Key::L)),
        new("only", "Hear and Show Only This")
            .shortcut(shift(Key::S))
            .checked(false),
        new("group", "Put in a Folder")
            .icon(Icon::Folder)
            .shortcut(ctrl(Key::G)),
        new("rename", "Rename"),
        new("select_track", "Select Everything on It").shortcut(plain(Key::Enter)),
        new("select_object", "Select in the Level"),
        new("open_all", "Open All Tracks"),
        new("close_all", "Close All Tracks"),
        new("used", "Only Tracks With Something On Them").checked(false),
        // View.
        new("frame", "Show What Is Selected").shortcut(plain(Key::F)),
        new("everything", "Show Everything").shortcut(plain(Key::A)),
        new("closer", "Closer").shortcut(plain(Key::Equals)),
        new("farther", "Farther").shortcut(plain(Key::Minus)),
        new("follow", "Follow the Playhead").checked(true),
        new("curves", "Curves")
            .icon(Icon::Curve)
            .shortcut(plain(Key::C))
            .checked(false),
        new("own_size", "Each Curve in Its Own Size").checked(false),
        new("details", "Properties")
            .icon(Icon::Settings)
            .checked(true),
        new("open_shot", "Open the Shot"),
        new("undo", "Undo").shortcut(ctrl(Key::Z)),
        new("redo", "Redo").shortcut(ctrl_shift(Key::Z)),
    ])
}

pub const TOOLBAR: [ToolbarItem; 19] = {
    use ToolbarItem::{Icon, Separator};
    [
        Icon("to_start"),
        Icon("before"),
        Icon("step_back"),
        Icon("run"),
        Icon("halt"),
        Icon("step_on"),
        Icon("after"),
        Icon("to_end"),
        Icon("again"),
        Separator,
        Icon("key"),
        Icon("record"),
        Separator,
        Icon("preview"),
        Icon("camera"),
        Separator,
        Icon("snap"),
        Icon("curves"),
        Icon("details"),
    ]
};

fn list(ids: &[&'static str]) -> Vec<MenuEntry> {
    let entry = |id: &&'static str| match *id {
        "" => MenuEntry::Separator,
        id => MenuEntry::Command(id),
    };
    ids.iter().map(entry).collect()
}

pub fn add() -> Vec<MenuEntry> {
    list(&[
        "add_role",
        "add_selected",
        "add_eye",
        "",
        "add_clip",
        "add_hold",
        "",
        "add_cut",
        "add_shot",
        "add_sound",
        "add_line",
        "add_mark",
        "add_note",
    ])
}

fn keys() -> MenuEntry {
    MenuEntry::Submenu(Menu::new(
        "Keys",
        list(&[
            "smooth",
            "linear",
            "hold",
            "by_hand",
            "",
            "level",
            "straighten",
            "",
            "thin_out",
            "bake",
            "soften",
            "unwind",
            "",
            "keep_curves",
            "swap_curves",
            "forget_curves",
        ]),
    ))
}

/// Everything else, for the button at the end of the toolbar.
pub fn more() -> Vec<MenuEntry> {
    let sub =
        |name: &'static str, ids: &[&'static str]| MenuEntry::Submenu(Menu::new(name, list(ids)));
    vec![
        sub(
            "Go",
            &[
                "go_to",
                "",
                "leap_back",
                "leap_on",
                "mark_before",
                "mark_after",
                "",
                "slower",
                "still",
                "faster",
                "",
                "time_shown",
            ],
        ),
        sub(
            "Loop",
            &[
                "range_start",
                "range_end",
                "range_chosen",
                "range_none",
                "",
                "shot_before",
                "shot_after",
                "",
                "end_here",
            ],
        ),
        sub(
            "Select",
            &[
                "select_all",
                "select_none",
                "select_before",
                "select_after",
                "",
                "previous",
                "next",
            ],
        ),
        sub(
            "Edit",
            &[
                "copy",
                "cut",
                "paste",
                "duplicate",
                "delete",
                "close_gap",
                "",
                "split",
                "trim_start",
                "trim_end",
                "",
                "nudge_back",
                "nudge_on",
                "push_back",
                "push_on",
                "move_by",
            ],
        ),
        sub("Key", &["key", "key_position", "key_turn", "key_size"]),
        keys(),
        sub(
            "When Things Meet",
            &["others_stay", "others_pushed", "others_replaced"],
        ),
        sub(
            "Snap",
            &["snap", "", "snap_frames", "snap_things", "snap_playhead"],
        ),
        sub(
            "Tracks",
            &[
                "turn_off",
                "lock",
                "only",
                "",
                "group",
                "rename",
                "select_track",
                "select_object",
                "",
                "open_all",
                "close_all",
                "used",
            ],
        ),
        sub(
            "View",
            &[
                "frame",
                "everything",
                "closer",
                "farther",
                "follow",
                "",
                "own_size",
                "",
                "sounds",
            ],
        ),
    ]
}

/// The menu on the timeline and on curves.
pub fn on_items() -> Vec<MenuEntry> {
    let mut entries = list(&[
        "copy",
        "cut",
        "paste",
        "duplicate",
        "delete",
        "close_gap",
        "",
        "split",
        "trim_start",
        "trim_end",
        "move_by",
        "open_shot",
        "",
        "range_chosen",
        "",
    ]);
    entries.push(keys());
    entries
}

/// The menu on tracks.
pub fn on_tracks() -> Vec<MenuEntry> {
    let mut entries = list(&[
        "key",
        "select_track",
        "select_object",
        "",
        "turn_off",
        "lock",
        "only",
        "",
        "group",
        "rename",
        "duplicate",
        "delete",
        "",
    ]);
    entries.push(MenuEntry::Submenu(Menu::new("Add", add())));
    entries
}
