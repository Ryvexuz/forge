//! Everything the level editor can be asked to do, once, for the menus, the
//! toolbar, the palette and the keyboard.

use reflect::command::Loose;
use studio_ui::controls::menu::{Menu, MenuEntry};
use studio_ui::controls::toolbar::ToolbarItem;
use studio_ui::{Command, CommandSet, Icon, Key, Modifiers, Shortcut};

const NONE: Loose = Loose::None;

/// A box of two metres that is something for physics.
fn block(body: &str) -> Loose {
    [("body", body.into()), ("size", [2.0; 3].into())].into()
}

fn sun() -> Loose {
    let kind = ("kind", "directional".into());
    [kind, ("intensity", 3.0.into()), ("shadows", true.into())].into()
}

fn sea() -> Loose {
    let waves = [("height", 0.8.into()), ("length", 24.0.into())];
    [
        ("kind", "sea".into()),
        ("waves", waves.into()),
        ("clear", 10.0.into()),
    ]
    .into()
}

/// The command and its inputs behind what somebody picked.
pub fn call_of(all: &CommandSet, id: &str) -> Option<(String, Loose)> {
    if id == FILES_UNDO {
        return Some(("file.undo".to_owned(), NONE));
    }
    all.get(id)?.call.clone()
}

/// A button on a message about files.
pub const FILES_UNDO: &str = "files_undo";

pub fn all() -> CommandSet {
    let new = Command::new;
    let (plain, ctrl) = (Shortcut::plain, Shortcut::ctrl);
    let ctrl_shift = Shortcut::ctrl_shift;
    let shift = |key| Shortcut::new(Modifiers::SHIFT, key);
    CommandSet::new([
        new("save", "File", "Save")
            .calls("ask.save", NONE)
            .icon(Icon::Save)
            .shortcut(ctrl(Key::S)),
        new("save_as", "File", "Save As…")
            .calls("ask.save_as", NONE)
            .shortcut(ctrl_shift(Key::S)),
        new("reload", "File", "Reload From Disk").calls("ask.reload", NONE),
        new("open", "File", "Open…")
            .calls("ask.open", NONE)
            .shortcut(ctrl(Key::O)),
        new("export", "File", "Export Game…").calls("ask.export", NONE),
        new("close", "File", "Close Level")
            .calls("ask.close", NONE)
            .shortcut(ctrl(Key::W)),
        new("quit", "File", "Quit")
            .calls("ask.quit", NONE)
            .shortcut(ctrl(Key::Q)),
        new("undo", "Edit", "Undo")
            .calls("level.undo", NONE)
            .icon(Icon::Undo)
            .shortcut(ctrl(Key::Z)),
        new("redo", "Edit", "Redo")
            .calls("level.redo", NONE)
            .icon(Icon::Redo)
            .shortcut(ctrl_shift(Key::Z)),
        new("duplicate", "Edit", "Duplicate")
            .calls("object.duplicate", NONE)
            .icon(Icon::Copy)
            .shortcut(ctrl(Key::D)),
        new("delete", "Edit", "Delete")
            .calls("tool.delete", NONE)
            .icon(Icon::Trash)
            .shortcut(plain(Key::Delete)),
        new("select_all", "Edit", "Select All")
            .calls("object.choose_all", NONE)
            .shortcut(ctrl(Key::A)),
        new("select_none", "Edit", "Select Nothing")
            .calls("object.choose", [("ids", Loose::List(Vec::new()))])
            .shortcut(ctrl_shift(Key::A)),
        new("find_scripts", "Edit", "Find in Scripts…")
            .calls("script.find", NONE)
            .icon(Icon::Search)
            .shortcut(ctrl_shift(Key::F)),
        new("group", "Edit", "Group")
            .calls("object.group", NONE)
            .shortcut(ctrl(Key::G)),
        new("to_top", "Edit", "Move Out of Group")
            .calls("object.set_parent", NONE)
            .shortcut(ctrl_shift(Key::G)),
        new("run_tool", "Tools", "Run Tool Script…")
            .calls("ask.script", NONE)
            .icon(Icon::Script)
            .shortcut(ctrl_shift(Key::R)),
        new("new_tool", "Tools", "New Tool Script…")
            .calls("ask.new_file", [("kind", "tool".into())]),
        new("record", "Tools", "Record Script")
            .calls("script.record", NONE)
            .checked(false),
        new("share", "Tools", "Let Agents Work Here")
            .calls("ask.share", NONE)
            .checked(true),
        new("prefab_make", "Prefab", "Make Prefab…").calls("ask.prefab", NONE),
        new("prefab_reset", "Prefab", "Undo Changes of This Copy").calls("prefab.reset", NONE),
        new("prefab_unpack", "Prefab", "Unpack Copy").calls("prefab.unpack", NONE),
        new("add_empty", "Create", "Empty Object")
            .calls("object.create", [("name", "Object".into())])
            .icon(Icon::Object),
        new("add_start", "Create", "Player Start")
            .calls(
                "object.create",
                [("name", "Player Start".into()), ("spawn", "player".into())],
            )
            .icon(Icon::Flag),
        new("add_wall", "Create", "Blocking Box")
            .calls(
                "object.create",
                [
                    ("name", "Blocking Box".into()),
                    ("collider", block("static")),
                ],
            )
            .icon(Icon::Object),
        new("add_zone", "Create", "Trigger Zone")
            .calls(
                "object.create",
                [
                    ("name", "Trigger Zone".into()),
                    ("collider", block("sensor")),
                ],
            )
            .icon(Icon::Zone),
        new("add_lamp", "Create", "Point Light")
            .calls(
                "object.create",
                [("name", "Point Light".into()), ("light", true.into())],
            )
            .icon(Icon::Light),
        new("add_spot", "Create", "Spot Light")
            .calls(
                "object.create",
                [
                    ("name", "Spot Light".into()),
                    (
                        "light",
                        [("kind", "spot".into()), ("range", 15.0.into())].into(),
                    ),
                ],
            )
            .icon(Icon::Light),
        new("add_sun", "Create", "Directional Light")
            .calls(
                "object.create",
                [("name", "Directional Light".into()), ("light", sun())],
            )
            .icon(Icon::Light),
        new("add_camera", "Create", "Camera")
            .calls(
                "object.create",
                [("name", "Camera".into()), ("camera", true.into())],
            )
            .icon(Icon::Camera),
        new("add_ground", "Create", "Ground")
            .calls("ground.create", NONE)
            .icon(Icon::Grid),
        new("add_nav_link", "Create", "Nav Link")
            .calls(
                "object.create",
                [("name", "Nav Link".into()), ("nav_link", true.into())],
            )
            .icon(Icon::Link),
        new("add_nav_volume", "Create", "Nav Volume")
            .calls(
                "object.create",
                [("name", "Nav Volume".into()), ("nav_volume", true.into())],
            )
            .icon(Icon::Zone),
        new("add_path", "Create", "Path")
            .calls("tool.draw", [("kind", "plain".into())])
            .icon(Icon::Curve),
        new("add_road", "Create", "Road")
            .calls("tool.draw", [("kind", "road".into())])
            .icon(Icon::Curve),
        new("add_river", "Create", "River")
            .calls("tool.draw", [("kind", "river".into())])
            .icon(Icon::Curve),
        new("add_lake", "Create", "Lake")
            .calls(
                "object.create",
                [
                    ("name", "Lake".into()),
                    ("water", [("kind", "lake".into())].into()),
                ],
            )
            .icon(Icon::Grid),
        new("add_sea", "Create", "Sea")
            .calls("object.create", [("name", "Sea".into()), ("water", sea())])
            .icon(Icon::Grid),
        new("new_graph", "Create", "Animation Graph for Object…")
            .calls("ask.new_graph", NONE)
            .icon(Icon::Curve),
        new("edit_graph", "Edit", "Edit Animation Graph")
            .calls("file.edit", [("kind", "graph".into())])
            .icon(Icon::Curve),
        new("new_bank", "Create", "Sound Bank…")
            .calls("ask.new_file", [("kind", "sound_bank".into())])
            .icon(Icon::Sound),
        new("edit_bank", "Edit", "Edit Sound Bank")
            .calls("file.edit", [("kind", "sound_bank".into())])
            .icon(Icon::Sound),
        new("new_effect", "Create", "Particle Effect…")
            .calls("ask.new_file", [("kind", "effect".into())])
            .icon(Icon::Sparks),
        new("new_script", "Create", "Script…")
            .calls("ask.new_file", [("kind", "script".into())])
            .icon(Icon::Script),
        new("edit_script", "Edit", "Edit Script")
            .calls("file.edit", [("kind", "script".into())])
            .icon(Icon::Script),
        new("new_decal", "Create", "Decal…")
            .calls("ask.new_file", [("kind", "decal".into())])
            .icon(Icon::Image),
        new("new_material", "Create", "Material…")
            .calls("ask.new_file", [("kind", "material".into())])
            .icon(Icon::Material),
        new("new_mind", "Create", "Mind…")
            .calls("ask.new_file", [("kind", "mind".into())])
            .icon(Icon::Tree),
        new("new_menu", "Create", "Menu or Display…")
            .calls("ask.new_file", [("kind", "menu".into())])
            .icon(Icon::Select),
        new("edit_effect", "Edit", "Edit Particle Effect")
            .calls("file.edit", [("kind", "effect".into())])
            .icon(Icon::Sparks),
        new("edit_decal", "Edit", "Edit Decal")
            .calls("file.edit", [("kind", "decal".into())])
            .icon(Icon::Image),
        new("edit_material", "Edit", "Edit Material")
            .calls("file.edit", [("kind", "material".into())])
            .icon(Icon::Material),
        new("edit_mind", "Edit", "Edit Mind")
            .calls("file.edit", [("kind", "mind".into())])
            .icon(Icon::Tree),
        new("new_sequence", "Create", "Cutscene…")
            .calls("ask.new_file", [("kind", "cutscene".into())])
            .icon(Icon::Camera),
        new("edit_sequence", "Edit", "Edit Cutscene")
            .calls("file.edit", [("kind", "cutscene".into())])
            .icon(Icon::Camera),
        new("move", "Tools", "Move")
            .calls("tool.choose", [("tool", "move".into())])
            .icon(Icon::Move)
            .shortcut(plain(Key::W))
            .checked(true),
        new("rotate", "Tools", "Rotate")
            .calls("tool.choose", [("tool", "rotate".into())])
            .icon(Icon::Rotate)
            .shortcut(plain(Key::E))
            .checked(false),
        new("scale", "Tools", "Scale")
            .calls("tool.choose", [("tool", "scale".into())])
            .icon(Icon::Scale)
            .shortcut(plain(Key::R))
            .checked(false),
        new("ground", "Tools", "Shape Ground")
            .calls("tool.brush", NONE)
            .icon(Icon::Curve)
            .shortcut(plain(Key::B))
            .checked(false),
        new("draw_path", "Tools", "Draw Path")
            .calls("tool.draw", NONE)
            .icon(Icon::Link)
            .shortcut(plain(Key::L))
            .checked(false),
        new("local", "Tools", "Use Own Axes")
            .calls("tool.own_axes", NONE)
            .icon(Icon::Object)
            .shortcut(plain(Key::X))
            .checked(false),
        new("snap", "Tools", "Snap to Steps")
            .calls("tool.snap", NONE)
            .icon(Icon::Link)
            .shortcut(plain(Key::N))
            .checked(false),
        new("frame", "View", "Show Selection")
            .calls("view.frame", NONE)
            .shortcut(plain(Key::F)),
        new("flat", "View", "Without Perspective")
            .calls("view.show", [("what", "flat".into())])
            .shortcut(plain(Key::Num5))
            .checked(false),
        new("front", "View", "From the Front")
            .calls("view.stand", [("from", "front".into())])
            .shortcut(plain(Key::Num1)),
        new("back", "View", "From the Back")
            .calls("view.stand", [("from", "back".into())])
            .shortcut(shift(Key::Num1)),
        new("right", "View", "From the Right")
            .calls("view.stand", [("from", "right".into())])
            .shortcut(plain(Key::Num3)),
        new("left", "View", "From the Left")
            .calls("view.stand", [("from", "left".into())])
            .shortcut(shift(Key::Num3)),
        new("top", "View", "From Above")
            .calls("view.stand", [("from", "top".into())])
            .shortcut(plain(Key::Num7)),
        new("bottom", "View", "From Below")
            .calls("view.stand", [("from", "bottom".into())])
            .shortcut(shift(Key::Num7)),
        new("grid", "View", "Grid")
            .calls("view.show", [("what", "grid".into())])
            .icon(Icon::Grid)
            .shortcut(plain(Key::G))
            .checked(true),
        new("marks", "View", "Icons and Outlines")
            .calls("view.show", [("what", "marks".into())])
            .checked(true),
        new("colliders", "View", "All Physics Shapes")
            .calls("view.show", [("what", "colliders".into())])
            .icon(Icon::Zone)
            .shortcut(plain(Key::C))
            .checked(false),
        new("effects", "View", "Moving Effects")
            .calls("view.show", [("what", "effects".into())])
            .icon(Icon::Sparks)
            .shortcut(plain(Key::V))
            .checked(true),
        new("navigation", "View", "Navigation")
            .calls("view.show", [("what", "navigation".into())])
            .shortcut(plain(Key::P))
            .checked(false),
        new("cuts", "View", "Break Lines")
            .calls("view.show", [("what", "break_lines".into())])
            .checked(true),
        new("panels", "View", "Reset Panels").calls("panel.reset", NONE),
        new("panel_objects", "View", "Objects").calls("panel.open", [("panel", "objects".into())]),
        new("panel_files", "View", "Project Files")
            .calls("panel.open", [("panel", "files".into())]),
        new("panel_properties", "View", "Properties")
            .calls("panel.open", [("panel", "properties".into())]),
        new("panel_ground", "View", "Ground").calls("panel.open", [("panel", "ground".into())]),
        new("panel_messages", "View", "Messages")
            .calls("panel.open", [("panel", "messages".into())]),
        new("texts", "View", "Texts and Languages")
            .calls("panel.open", [("panel", "texts".into())])
            .icon(Icon::Letter),
        new("controls", "View", "Controls of the Game")
            .calls("panel.open", [("panel", "controls".into())])
            .icon(Icon::Settings),
        new("network", "View", "Network of the Game")
            .calls("panel.open", [("panel", "network".into())])
            .icon(Icon::Settings),
        new("panel_debugger", "View", "Debugger")
            .calls("panel.open", [("panel", "debugger".into())]),
        new("rescan", "View", "Look for New Files").calls("file.look_for_new", NONE),
        new("palette", "View", "Find Command…")
            .calls("ask.command", NONE)
            .icon(Icon::Search)
            .shortcut(ctrl_shift(Key::P)),
        new("play", "Play", "Play")
            .calls("play.run", NONE)
            .icon(Icon::Play)
            .shortcut(plain(Key::F5)),
        new("pause", "Play", "Pause")
            .calls("play.pause", NONE)
            .icon(Icon::Pause)
            .shortcut(plain(Key::F6))
            .checked(false),
        new("step", "Play", "One Step")
            .calls("play.step", NONE)
            .icon(Icon::StepForward)
            .shortcut(plain(Key::F7)),
        new("pause_script", "Play", "Pause in Script")
            .calls("script.pause", NONE)
            .icon(Icon::Pause)
            .shortcut(shift(Key::F6)),
        // It has the key of Play while a script stands still.
        new("go_on", "Play", "Continue")
            .calls("script.go", [("how", "on".into())])
            .icon(Icon::Play),
        new("step_over", "Play", "Step Over")
            .calls("script.go", [("how", "over".into())])
            .shortcut(plain(Key::F10)),
        new("step_into", "Play", "Step Into")
            .calls("script.go", [("how", "into".into())])
            .shortcut(plain(Key::F11)),
        new("step_out", "Play", "Step Out")
            .calls("script.go", [("how", "out".into())])
            .shortcut(shift(Key::F11)),
        new("stop_at_errors", "Play", "Stop at Errors")
            .calls("script.stop_at_errors", NONE)
            .checked(false),
        new("clear_stops", "Play", "Remove All Breakpoints").calls("script.clear_stops", NONE),
        new("part_collider", "Add Part", "Physics Shape")
            .calls("object.add_part", [("part", "collider".into())])
            .icon(Icon::Zone),
        new("part_falling", "Add Part", "Falling")
            .calls("object.add_part", [("part", "falling".into())])
            .icon(Icon::Zone),
        new("part_breakable", "Add Part", "Breaking")
            .calls("object.add_part", [("part", "breakable".into())])
            .icon(Icon::Grid),
        new("part_joint", "Add Part", "Joint")
            .calls("object.add_part", [("part", "joint".into())])
            .icon(Icon::Link),
        new("part_vehicle", "Add Part", "Vehicle")
            .calls("object.add_part", [("part", "vehicle".into())])
            .icon(Icon::Wheel),
        new("part_wheel", "Add Part", "Wheel")
            .calls("object.add_part", [("part", "wheel".into())])
            .icon(Icon::Wheel),
        new("part_ragdoll", "Add Part", "Ragdoll")
            .calls("object.add_part", [("part", "ragdoll".into())])
            .icon(Icon::Object),
        new("part_light", "Add Part", "Light")
            .calls("object.add_part", [("part", "light".into())])
            .icon(Icon::Light),
        new("part_reverb", "Add Part", "Reverb Zone")
            .calls("object.add_part", [("part", "reverb".into())])
            .icon(Icon::Sound),
        new("part_camera", "Add Part", "Camera")
            .calls("object.add_part", [("part", "camera".into())])
            .icon(Icon::Camera),
        new("part_finish", "Add Part", "Finish of Pictures")
            .calls("object.add_part", [("part", "finish".into())])
            .icon(Icon::Image),
        new("part_start", "Add Part", "Start Place")
            .calls("object.add_part", [("part", "spawn".into())])
            .icon(Icon::Flag),
        new("part_walker", "Add Part", "Walker")
            .calls("object.add_part", [("part", "walker".into())])
            .icon(Icon::StepForward),
        new("part_senses", "Add Part", "Senses")
            .calls("object.add_part", [("part", "senses".into())])
            .icon(Icon::Visible),
        new("part_nav_link", "Add Part", "Nav Link")
            .calls("object.add_part", [("part", "nav_link".into())])
            .icon(Icon::Link),
        new("part_nav_volume", "Add Part", "Nav Volume")
            .calls("object.add_part", [("part", "nav_volume".into())])
            .icon(Icon::Zone),
        new("part_path", "Add Part", "Path")
            .calls("object.add_part", [("part", "path".into())])
            .icon(Icon::Curve),
        new("part_ride", "Add Part", "Ride Along a Path")
            .calls("object.add_part", [("part", "rides".into())])
            .icon(Icon::StepForward),
        new("part_water", "Add Part", "Water")
            .calls("object.add_part", [("part", "water".into())])
            .icon(Icon::Grid),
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
                Command("export"),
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
                Separator,
                Command("run_tool"),
                Command("new_tool"),
                Command("record"),
                Separator,
                Command("share"),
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
                Command("marks"),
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
                Command("controls"),
                Command("network"),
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

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use reflect::command::{Effect, read};

    use super::*;
    use crate::doing::table;

    fn picked(entries: &[MenuEntry], into: &mut Vec<&'static str>) {
        for entry in entries {
            match entry {
                MenuEntry::Command(id) => into.push(id),
                MenuEntry::Submenu(menu) => picked(&menu.entries, into),
                MenuEntry::Separator => {}
            }
        }
    }

    /// The command behind a button, with inputs that it takes.
    fn check(all: &CommandSet, id: &str) {
        let Some((name, inputs)) = call_of(all, id) else {
            panic!("nothing happens for `{id}`");
        };
        let command = table()
            .get(&name)
            .unwrap_or_else(|why| panic!("`{id}`: {why}"));
        let inputs = read(&command.desc().inputs, &inputs);
        inputs.unwrap_or_else(|why| panic!("`{id}`: {name}: {why}"));
    }

    #[test]
    fn every_menu_entry_button_and_key_has_a_command() {
        let all = all();
        let mut ids: Vec<&str> = all.iter().map(|command| command.id).collect();
        for menu in menus() {
            picked(&menu.entries, &mut ids);
        }
        picked(&on_objects(), &mut ids);
        for item in TOOLBAR {
            match item {
                ToolbarItem::Icon(id) | ToolbarItem::Text(id) => ids.push(id),
                _ => {}
            }
        }
        ids.extend(PLAY);
        ids.extend(CREATE);
        ids.push(FILES_UNDO);
        ids.sort_unstable();
        ids.dedup();
        assert!(ids.len() > 100, "{ids:?}");
        for id in ids {
            check(&all, id);
        }
    }

    #[test]
    fn what_changes_the_level_from_a_menu_is_not_for_the_screen_alone() {
        // Whoever has no screen can do it with the same command.
        for command in all().iter().filter(|command| command.category == "Create") {
            let (name, _) = call_of(&all(), command.id).unwrap();
            let effect = table().get(&name).unwrap().desc().effect;
            let asks = name == "ask.new_file" || name == "ask.new_graph" || name == "tool.draw";
            assert!(asks || effect == Effect::Changes, "{name}");
        }
    }

    fn sources(folder: &Path, into: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                sources(&path, into);
            } else if path.extension().is_some_and(|ending| ending == "rs") {
                into.push(path);
            }
        }
    }

    /// Buttons in panels are no entries of a list, so this looks at what the code of the screen
    /// calls. A panel that changes a level itself has a button without a command.
    #[test]
    fn no_panel_changes_the_level_past_the_commands() {
        let mutators = [
            ".edit(",
            ".edit_live(",
            ".change_components(",
            ".change_places(",
            ".rename(",
            ".delete_selected(",
            ".duplicate_selected(",
            ".group_selected(",
            ".reparent_selected(",
            ".hang(",
            ".make_prefab(",
            ".place_prefab(",
            ".unpack_prefab(",
            ".reset_to_prefab(",
            ".add_path(",
            ".lengthen_path(",
            ".insert_path_point(",
            ".remove_path_points(",
            ".bend_path(",
            ".close_path(",
            ".turn_path_around(",
            ".drop_path_points(",
            ".add_ground_layer(",
            ".set_ground_layer(",
            ".remove_ground_layer(",
            ".add_plant(",
            ".remove_plant(",
            ".paint_by_shape(",
            ".resample_mix(",
            ".resample_terrain(",
            ".ramp(",
            ".join_selected(",
            ".make_vehicles(",
            ".make_wheels(",
            ".remove_vehicles(",
            ".add_navigation_part(",
            ".add_link(",
            ".add_volume(",
            ".use_file(",
            ".remove_file(",
            ".rename_file(",
            ".create_land(",
            ".take_heights(",
            "session.place(",
            "editor.add(",
            "editor.undo(",
            "editor.redo(",
            "session.save(",
            "session.save_as(",
            "session.reload(",
            "tx.world(",
        ];
        let allowed = [
            // What a command of the screen itself does.
            ("doing.rs", ".delete_selected("),
            // The file of the controls, which is no level.
            ("settings.rs", ".edit("),
            // Heights are read beside the screen, from anywhere on the disk, and the level takes
            // them later. `ground.from_picture` does it at once, for pictures of the project.
            ("heights.rs", ".take_heights("),
        ];
        let mut files = Vec::new();
        sources(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
            &mut files,
        );
        let mut wrong = Vec::new();
        for file in files {
            let text = std::fs::read_to_string(&file).unwrap();
            let name = file.file_name().unwrap().to_str().unwrap();
            let code = text.split("#[cfg(test)]").next().unwrap();
            // A call can go on in the next line.
            let code: String = code.split_whitespace().collect();
            for call in mutators {
                let there = code.contains(call);
                // `changes::` is the way to the commands.
                if there && !allowed.contains(&(name, call)) {
                    wrong.push(format!("{name}: {call}"));
                }
            }
        }
        assert_eq!(wrong, Vec::<String>::new());
    }
}
