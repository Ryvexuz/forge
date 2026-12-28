//! Everything the level editor can be asked to do, once, for the menus, the
//! toolbar, the palette and the keyboard.

use studio_ui::controls::menu::{Menu, MenuEntry};
use studio_ui::controls::toolbar::ToolbarItem;
use studio_ui::{Command, CommandSet, Icon, Key, Modifiers, Shortcut};

pub fn all() -> CommandSet {
    let new = Command::new;
    let (plain, ctrl) = (Shortcut::plain, Shortcut::ctrl);
    let ctrl_shift = Shortcut::ctrl_shift;
    let shift = |key| Shortcut::new(Modifiers::SHIFT, key);
    CommandSet::new([
        new("save", "File", "Save")
            .icon(Icon::Save)
            .shortcut(ctrl(Key::S)),
        new("save_as", "File", "Save As…").shortcut(ctrl_shift(Key::S)),
        new("reload", "File", "Reload From Disk"),
        new("open", "File", "Open…").shortcut(ctrl(Key::O)),
        new("close", "File", "Close Level").shortcut(ctrl(Key::W)),
        new("quit", "File", "Quit").shortcut(ctrl(Key::Q)),
        new("undo", "Edit", "Undo")
            .icon(Icon::Undo)
            .shortcut(ctrl(Key::Z)),
        new("redo", "Edit", "Redo")
            .icon(Icon::Redo)
            .shortcut(ctrl_shift(Key::Z)),
        new("duplicate", "Edit", "Duplicate")
            .icon(Icon::Copy)
            .shortcut(ctrl(Key::D)),
        new("delete", "Edit", "Delete")
            .icon(Icon::Trash)
            .shortcut(plain(Key::Delete)),
        new("select_all", "Edit", "Select All").shortcut(ctrl(Key::A)),
        new("select_none", "Edit", "Select Nothing").shortcut(ctrl_shift(Key::A)),
        new("find_scripts", "Edit", "Find in Scripts…")
            .icon(Icon::Search)
            .shortcut(ctrl_shift(Key::F)),
        new("group", "Edit", "Group").shortcut(ctrl(Key::G)),
        new("to_top", "Edit", "Move Out of Group").shortcut(ctrl_shift(Key::G)),
        new("prefab_make", "Prefab", "Make Prefab…"),
        new("prefab_reset", "Prefab", "Undo Changes of This Copy"),
        new("prefab_unpack", "Prefab", "Unpack Copy"),
        new("add_empty", "Create", "Empty Object").icon(Icon::Object),
        new("add_start", "Create", "Player Start").icon(Icon::Flag),
        new("add_wall", "Create", "Blocking Box").icon(Icon::Object),
        new("add_zone", "Create", "Trigger Zone").icon(Icon::Zone),
        new("add_lamp", "Create", "Point Light").icon(Icon::Light),
        new("add_spot", "Create", "Spot Light").icon(Icon::Light),
        new("add_sun", "Create", "Directional Light").icon(Icon::Light),
        new("add_camera", "Create", "Camera").icon(Icon::Camera),
        new("add_ground", "Create", "Ground").icon(Icon::Grid),
        new("add_nav_link", "Create", "Nav Link").icon(Icon::Link),
        new("add_nav_volume", "Create", "Nav Volume").icon(Icon::Zone),
        new("add_path", "Create", "Path").icon(Icon::Curve),
        new("add_road", "Create", "Road").icon(Icon::Curve),
        new("add_river", "Create", "River").icon(Icon::Curve),
        new("add_lake", "Create", "Lake").icon(Icon::Grid),
        new("add_sea", "Create", "Sea").icon(Icon::Grid),
        new("new_graph", "Create", "Animation Graph for Object…").icon(Icon::Curve),
        new("edit_graph", "Edit", "Edit Animation Graph").icon(Icon::Curve),
        new("new_bank", "Create", "Sound Bank…").icon(Icon::Sound),
        new("edit_bank", "Edit", "Edit Sound Bank").icon(Icon::Sound),
        new("new_effect", "Create", "Particle Effect…").icon(Icon::Sparks),
        new("new_script", "Create", "Script…").icon(Icon::Script),
        new("edit_script", "Edit", "Edit Script").icon(Icon::Script),
        new("new_decal", "Create", "Decal…").icon(Icon::Image),
        new("new_material", "Create", "Material…").icon(Icon::Material),
        new("new_mind", "Create", "Mind…").icon(Icon::Tree),
        new("new_menu", "Create", "Menu or Display…").icon(Icon::Select),
        new("edit_effect", "Edit", "Edit Particle Effect").icon(Icon::Sparks),
        new("edit_decal", "Edit", "Edit Decal").icon(Icon::Image),
        new("edit_material", "Edit", "Edit Material").icon(Icon::Material),
        new("edit_mind", "Edit", "Edit Mind").icon(Icon::Tree),
        new("new_sequence", "Create", "Cutscene…").icon(Icon::Camera),
        new("edit_sequence", "Edit", "Edit Cutscene").icon(Icon::Camera),
        new("move", "Tools", "Move")
            .icon(Icon::Move)
            .shortcut(plain(Key::W))
            .checked(true),
        new("rotate", "Tools", "Rotate")
            .icon(Icon::Rotate)
            .shortcut(plain(Key::E))
            .checked(false),
        new("scale", "Tools", "Scale")
            .icon(Icon::Scale)
            .shortcut(plain(Key::R))
            .checked(false),
        new("ground", "Tools", "Shape Ground")
            .icon(Icon::Curve)
            .shortcut(plain(Key::B))
            .checked(false),
        new("draw_path", "Tools", "Draw Path")
            .icon(Icon::Link)
            .shortcut(plain(Key::L))
            .checked(false),
        new("local", "Tools", "Use Own Axes")
            .icon(Icon::Object)
            .shortcut(plain(Key::X))
            .checked(false),
        new("snap", "Tools", "Snap to Steps")
            .icon(Icon::Link)
            .shortcut(plain(Key::N))
            .checked(false),
        new("frame", "View", "Show Selection").shortcut(plain(Key::F)),
        new("flat", "View", "Without Perspective")
            .shortcut(plain(Key::Num5))
            .checked(false),
        new("front", "View", "From the Front").shortcut(plain(Key::Num1)),
        new("back", "View", "From the Back").shortcut(shift(Key::Num1)),
        new("right", "View", "From the Right").shortcut(plain(Key::Num3)),
        new("left", "View", "From the Left").shortcut(shift(Key::Num3)),
        new("top", "View", "From Above").shortcut(plain(Key::Num7)),
        new("bottom", "View", "From Below").shortcut(shift(Key::Num7)),
        new("grid", "View", "Grid")
            .icon(Icon::Grid)
            .shortcut(plain(Key::G))
            .checked(true),
        new("colliders", "View", "All Physics Shapes")
            .icon(Icon::Zone)
            .shortcut(plain(Key::C))
            .checked(false),
        new("effects", "View", "Moving Effects")
            .icon(Icon::Sparks)
            .shortcut(plain(Key::V))
            .checked(true),
        new("navigation", "View", "Navigation")
            .shortcut(plain(Key::P))
            .checked(false),
        new("cuts", "View", "Break Lines").checked(true),
        new("panels", "View", "Reset Panels"),
        new("panel_objects", "View", "Objects"),
        new("panel_files", "View", "Project Files"),
        new("panel_properties", "View", "Properties"),
        new("panel_ground", "View", "Ground"),
        new("panel_messages", "View", "Messages"),
        new("texts", "View", "Texts and Languages").icon(Icon::Letter),
        new("panel_debugger", "View", "Debugger"),
        new("rescan", "View", "Look for New Files"),
        new("palette", "View", "Find Command…")
            .icon(Icon::Search)
            .shortcut(ctrl_shift(Key::P)),
        new("play", "Play", "Play")
            .icon(Icon::Play)
            .shortcut(plain(Key::F5)),
        new("pause", "Play", "Pause")
            .icon(Icon::Pause)
            .shortcut(plain(Key::F6))
            .checked(false),
        new("step", "Play", "One Step")
            .icon(Icon::StepForward)
            .shortcut(plain(Key::F7)),
        new("pause_script", "Play", "Pause in Script")
            .icon(Icon::Pause)
            .shortcut(shift(Key::F6)),
        // It has the key of Play while a script stands still.
        new("go_on", "Play", "Continue").icon(Icon::Play),
        new("step_over", "Play", "Step Over").shortcut(plain(Key::F10)),
        new("step_into", "Play", "Step Into").shortcut(plain(Key::F11)),
        new("step_out", "Play", "Step Out").shortcut(shift(Key::F11)),
        new("stop_at_errors", "Play", "Stop at Errors").checked(false),
        new("clear_stops", "Play", "Remove All Breakpoints"),
        new("part_collider", "Add Part", "Physics Shape").icon(Icon::Zone),
        new("part_falling", "Add Part", "Falling").icon(Icon::Zone),
        new("part_breakable", "Add Part", "Breaking").icon(Icon::Grid),
        new("part_joint", "Add Part", "Joint").icon(Icon::Link),
        new("part_vehicle", "Add Part", "Vehicle").icon(Icon::Wheel),
        new("part_wheel", "Add Part", "Wheel").icon(Icon::Wheel),
        new("part_ragdoll", "Add Part", "Ragdoll").icon(Icon::Object),
        new("part_light", "Add Part", "Light").icon(Icon::Light),
        new("part_reverb", "Add Part", "Reverb Zone").icon(Icon::Sound),
        new("part_camera", "Add Part", "Camera").icon(Icon::Camera),
        new("part_finish", "Add Part", "Finish of Pictures").icon(Icon::Image),
        new("part_start", "Add Part", "Start Place").icon(Icon::Flag),
        new("part_walker", "Add Part", "Walker").icon(Icon::StepForward),
        new("part_senses", "Add Part", "Senses").icon(Icon::Visible),
        new("part_nav_link", "Add Part", "Nav Link").icon(Icon::Link),
        new("part_nav_volume", "Add Part", "Nav Volume").icon(Icon::Zone),
        new("part_path", "Add Part", "Path").icon(Icon::Curve),
        new("part_ride", "Add Part", "Ride Along a Path").icon(Icon::StepForward),
        new("part_water", "Add Part", "Water").icon(Icon::Grid),
    ])
}

/// What can be made from nothing but the menu.
pub const CREATE: [&str; 25] = [
    "add_empty",
    "add_start",
    "add_wall",
    "add_zone",
    "add_lamp",
    "add_spot",
    "add_sun",
    "add_camera",
    "add_ground",
    "add_nav_link",
    "add_nav_volume",
    "add_path",
    "add_road",
    "add_river",
    "add_lake",
    "add_sea",
    "new_script",
    "new_graph",
    "new_bank",
    "new_effect",
    "new_decal",
    "new_material",
    "new_mind",
    "new_menu",
    "new_sequence",
];

pub fn menus() -> Vec<Menu> {
    use MenuEntry::{Command, Separator, Submenu};
    let list = |ids: &[&'static str]| ids.iter().map(|id| Command(id)).collect::<Vec<_>>();
    vec![
        Menu::new(
            "File",
            [
                Command("open"),
                Separator,
                Command("save"),
                Command("save_as"),
                Command("reload"),
                Separator,
                Command("close"),
                Command("quit"),
            ],
        ),
        Menu::new(
            "Edit",
            [
                Command("undo"),
                Command("redo"),
                Separator,
                Command("duplicate"),
                Command("delete"),
                Separator,
                Command("select_all"),
                Command("select_none"),
                Command("find_scripts"),
                Separator,
                Command("group"),
                Command("to_top"),
                Command("edit_script"),
                Command("edit_graph"),
                Command("edit_bank"),
                Command("edit_effect"),
                Command("edit_decal"),
                Command("edit_material"),
                Command("edit_mind"),
                Command("edit_sequence"),
                Submenu(Menu::new(
                    "Prefab",
                    list(&["prefab_make", "prefab_reset", "prefab_unpack"]),
                )),
            ],
        ),
        Menu::new("Create", list(&CREATE)),
        Menu::new(
            "Tools",
            [
                Command("move"),
                Command("rotate"),
                Command("scale"),
                Command("ground"),
                Command("draw_path"),
                Separator,
                Command("local"),
                Command("snap"),
            ],
        ),
        Menu::new(
            "View",
            [
                Command("frame"),
                Command("flat"),
                Submenu(Menu::new(
                    "Look",
                    list(&["front", "back", "left", "right", "top", "bottom"]),
                )),
                Separator,
                Command("grid"),
                Command("colliders"),
                Command("effects"),
                Command("navigation"),
                Command("cuts"),
                Separator,
                Submenu(Menu::new(
                    "Panels",
                    list(&[
                        "panel_objects",
                        "panel_files",
                        "panel_properties",
                        "panel_ground",
                        "panel_messages",
                        "panel_debugger",
                        "panels",
                    ]),
                )),
                Command("texts"),
                Command("rescan"),
                Command("palette"),
            ],
        ),
        Menu::new(
            "Play",
            [
                Command("play"),
                Command("pause"),
                Command("step"),
                Separator,
                Command("pause_script"),
                Command("go_on"),
                Command("step_over"),
                Command("step_into"),
                Command("step_out"),
                Separator,
                Command("stop_at_errors"),
                Command("clear_stops"),
            ],
        ),
    ]
}

/// What also works while the keyboard belongs to the game.
pub const PLAY: [&str; 8] = [
    "play",
    "pause",
    "step",
    "pause_script",
    "go_on",
    "step_over",
    "step_into",
    "step_out",
];

pub const TOOLBAR: [ToolbarItem; 22] = {
    use ToolbarItem::{Icon, Separator, Text};
    [
        Icon("save"),
        Separator,
        Icon("undo"),
        Icon("redo"),
        Separator,
        Icon("move"),
        Icon("rotate"),
        Icon("scale"),
        Icon("ground"),
        Icon("draw_path"),
        Separator,
        Icon("local"),
        Icon("snap"),
        Separator,
        Icon("grid"),
        Icon("colliders"),
        Separator,
        Icon("palette"),
        Separator,
        Text("play"),
        Icon("pause"),
        Icon("step"),
    ]
};

/// The menu on objects, in the list and in the view.
pub fn on_objects() -> [MenuEntry; 9] {
    use MenuEntry::{Command, Separator};
    [
        Command("frame"),
        Separator,
        Command("duplicate"),
        Command("group"),
        Command("to_top"),
        Command("prefab_make"),
        Command("prefab_unpack"),
        Separator,
        Command("delete"),
    ]
}
