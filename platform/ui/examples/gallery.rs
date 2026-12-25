//! Shows every control in both themes at 100%, 150% and 200%, and writes the
//! pictures without opening a window.
//!
//! ```text
//! cargo run -p studio-ui --example gallery -- <folder> [page]
//! ```

use std::borrow::Cow;
use std::path::PathBuf;

use studio_ui::controls::button::{Button, ButtonKind, checkbox};
use studio_ui::controls::choice::choice;
use studio_ui::controls::color::{ColorSpec, color_field, from_hex};
use studio_ui::controls::curve::{Curve, CurveEditor, CurveKey, CurveShape, CurveState};
use studio_ui::controls::dialog::Dialog;
use studio_ui::controls::dock::{Dock, DockContent, Layout};
use studio_ui::controls::drag;
use studio_ui::controls::grid::{Grid, GridSource, GridState, Picture};
use studio_ui::controls::menu::{Menu, MenuEntry, menu_bar};
use studio_ui::controls::number::{NumberField, NumberSpec};
use studio_ui::controls::palette::CommandPalette;
use studio_ui::controls::progress::progress;
use studio_ui::controls::property::{AssetSpec, PropertyGrid};
use studio_ui::controls::ruler::{Ruler, TimeView};
use studio_ui::controls::search::{Entry, SearchList};
use studio_ui::controls::slider::slider;
use studio_ui::controls::table::{Column, Sort, Table, TableSource, TableState};
use studio_ui::controls::text::TextField;
use studio_ui::controls::toast::{ToastKind, Toasts};
use studio_ui::controls::toolbar::{ToolbarItem, toolbar};
use studio_ui::controls::tree::{Tree, TreeSource, TreeState};
use studio_ui::egui::{ColorImage, TextureOptions};
use studio_ui::harness::Harness;
use studio_ui::theme::{self, Palette, Theme, space, strong};
use studio_ui::{
    Command, CommandSet, Icon, Key, Panel, RichText, Shortcut, TextureHandle, Ui, vec2,
};

fn commands() -> CommandSet {
    CommandSet::new([
        Command::new("new", "File", "New Project")
            .icon(Icon::File)
            .shortcut(Shortcut::ctrl(Key::N)),
        Command::new("open", "File", "Open…")
            .icon(Icon::Folder)
            .shortcut(Shortcut::ctrl(Key::O)),
        Command::new("save", "File", "Save")
            .icon(Icon::Save)
            .shortcut(Shortcut::ctrl(Key::S)),
        Command::new("save_as", "File", "Save As…").shortcut(Shortcut::ctrl_shift(Key::S)),
        Command::new("export_image", "File", "Export Image").icon(Icon::Image),
        Command::new("undo", "Edit", "Undo")
            .icon(Icon::Undo)
            .shortcut(Shortcut::ctrl(Key::Z)),
        Command::new("redo", "Edit", "Redo")
            .icon(Icon::Redo)
            .shortcut(Shortcut::ctrl_shift(Key::Z))
            .enabled(false),
        Command::new("delete", "Edit", "Delete")
            .icon(Icon::Trash)
            .shortcut(Shortcut::plain(Key::Delete)),
        Command::new("select", "Tools", "Select")
            .icon(Icon::Select)
            .shortcut(Shortcut::plain(Key::Q))
            .checked(false),
        Command::new("move", "Tools", "Move")
            .icon(Icon::Move)
            .shortcut(Shortcut::plain(Key::W))
            .checked(true),
        Command::new("rotate", "Tools", "Rotate")
            .icon(Icon::Rotate)
            .shortcut(Shortcut::plain(Key::E))
            .checked(false),
        Command::new("scale", "Tools", "Scale")
            .icon(Icon::Scale)
            .shortcut(Shortcut::plain(Key::R))
            .checked(false),
        Command::new("play", "Playback", "Play")
            .icon(Icon::Play)
            .shortcut(Shortcut::plain(Key::Space)),
        Command::new("grid", "View", "Show Grid")
            .icon(Icon::Grid)
            .checked(true),
        Command::new("add_light", "Create", "Point Light").icon(Icon::Light),
        Command::new("add_camera", "Create", "Camera").icon(Icon::Camera),
    ])
}

fn menus() -> Vec<Menu> {
    use MenuEntry::{Command, Separator, Submenu};
    vec![
        Menu::new(
            "File",
            [
                Command("new"),
                Command("open"),
                Separator,
                Command("save"),
                Command("save_as"),
                Separator,
                Submenu(Menu::new("Export", [Command("export_image")])),
            ],
        ),
        Menu::new(
            "Edit",
            [
                Command("undo"),
                Command("redo"),
                Separator,
                Command("delete"),
            ],
        ),
        Menu::new("View", [Command("grid")]),
        Menu::new("Create", [Command("add_light"), Command("add_camera")]),
    ]
}

struct State {
    commands: CommandSet,
    menus: Vec<Menu>,
    palette: CommandPalette,
    toasts: Toasts,
    dialog: bool,
    name: String,
    empty: String,
    query: String,
    filter: String,
    checks: [bool; 4],
    number: f64,
    length: f64,
    angle: f64,
    percent: f64,
    positions: [[f64; 3]; 2],
    scale: [[f64; 3]; 1],
    colors: [[f32; 4]; 1],
    light: [[f32; 4]; 1],
    glass: [[f32; 4]; 1],
    mode: usize,
    names: [String; 1],
    texture: [Option<String>; 1],
    workspace: Workspace,
    grid: GridState,
    pictures: Option<Pictures>,
    margin: [i8; 2],
}

impl State {
    fn new() -> Self {
        let hex = |text| from_hex(text).expect("a colour");
        Self {
            commands: commands(),
            menus: menus(),
            palette: CommandPalette::default(),
            toasts: Toasts::default(),
            dialog: false,
            name: "Hero Car".into(),
            empty: String::new(),
            query: "li".into(),
            filter: String::new(),
            checks: [true, false, true, false],
            number: 42.0,
            length: 1.25,
            angle: std::f64::consts::FRAC_PI_4,
            percent: 0.65,
            positions: [[1.5, 0.0, -3.25], [1.5, 2.0, -3.25]],
            scale: [[1.0, 1.0, 1.0]],
            colors: [hex("#E07A3F")],
            light: [[6.0, 4.4, 2.6, 1.0]],
            glass: [hex("#5FA8D380")],
            mode: 1,
            names: ["Body".into()],
            texture: [Some("materials/car/paint_basecolor.png".into())],
            workspace: Workspace::new(),
            grid: GridState::with_size(72.0),
            pictures: None,
            margin: [12, 10],
        }
    }
}

const ASSETS: [&str; 6] = [
    "materials/car/paint_basecolor.png",
    "materials/car/paint_normal.png",
    "materials/car/tyre_roughness.png",
    "materials/ground/asphalt_basecolor.png",
    "materials/ground/asphalt_normal.png",
    "sky/overcast_noon.exr",
];

fn frame(ui: &mut Ui, state: &mut State, add: impl FnOnce(&mut Ui, &mut State)) {
    let p = Palette::of(ui);
    Panel::top("menu")
        .frame(egui_frame(p.bar, 4, 2))
        .show(ui, |ui| {
            menu_bar(ui, &mut state.commands, &state.menus);
        });
    Panel::top("tools")
        .frame(egui_frame(p.bar, 4, 1))
        .show(ui, |ui| {
            use ToolbarItem::{Icon, Separator, Text};
            toolbar(
                ui,
                "Main tools",
                &mut state.commands,
                &[
                    Icon("open"),
                    Icon("save"),
                    Separator,
                    Icon("undo"),
                    Icon("redo"),
                    Separator,
                    Icon("select"),
                    Icon("move"),
                    Icon("rotate"),
                    Icon("scale"),
                    Separator,
                    Text("play"),
                    Text("add_light"),
                ],
            );
        });
    studio_ui::CentralPanel::default()
        .frame(egui_frame(p.panel, state.margin[0], state.margin[1]))
        .show(ui, |ui| add(ui, state));
    let ctx = ui.ctx().clone();
    state.palette.show(&ctx, &mut state.commands);
    state.toasts.show(&ctx);
    if state.dialog {
        Dialog::new("Delete 3 objects?", &["Cancel", "Delete"]).show(&ctx, |ui| {
            ui.label("Hero Car, Wheel FL and Wheel FR are used by the shot “Opening”.");
        });
    }
}

fn egui_frame(fill: studio_ui::Color32, x: i8, y: i8) -> studio_ui::Frame {
    studio_ui::Frame::new()
        .fill(fill)
        .inner_margin(studio_ui::Margin::symmetric(x, y))
}

fn title(ui: &mut Ui, text: &str) {
    ui.add_space(6.0);
    ui.label(strong(text));
}

fn two_columns(ui: &mut Ui, add: impl FnOnce(&mut [Ui])) {
    let between = ui.spacing().item_spacing.x;
    ui.spacing_mut().item_spacing.x = 24.0;
    ui.columns(2, |columns| {
        for column in &mut *columns {
            column.spacing_mut().item_spacing.x = between;
        }
        add(columns);
    });
}

fn basics(ui: &mut Ui, s: &mut State) {
    two_columns(ui, |columns| {
        let ui = &mut columns[0];
        title(ui, "Buttons");
        ui.horizontal(|ui| {
            ui.add(Button::new("Render").kind(ButtonKind::Primary));
            ui.add(Button::new("Import").icon(Icon::Folder));
            ui.add(Button::new("Cancel"));
            ui.add(Button::new("Flat").kind(ButtonKind::Flat));
        });
        ui.horizontal(|ui| {
            ui.add_enabled(false, Button::new("Render").kind(ButtonKind::Primary));
            ui.add_enabled(false, Button::new("Import").icon(Icon::Folder));
            ui.add(Button::new("On").selected(true));
            ui.add(Button::new("Off").selected(false));
            ui.add(Button::icon_only(Icon::Visible, "Visible"));
            ui.add(Button::icon_only(Icon::Locked, "Locked").selected(true));
        });
        title(ui, "Check boxes");
        let _ = checkbox(ui, "Cast shadows", &mut s.checks[0..1]).edit;
        let _ = checkbox(ui, "Double sided", &mut s.checks[1..2]).edit;
        let _ = checkbox(ui, "Visible in reflections (mixed)", &mut s.checks[2..4]).edit;
        ui.add_enabled_ui(false, |ui| {
            let _ = checkbox(ui, "Not available", &mut [true]).edit;
        });
        title(ui, "Text");
        let _ = TextField::new("Name").show(ui, &mut s.name).edit;
        let _ = TextField::new("Notes")
            .hint("Notes for the next person")
            .show(ui, &mut s.empty)
            .edit;
        let _ = TextField::new("Frame rate")
            .invalid(Some("“fast” is not a number."))
            .show(ui, &mut "fast".to_owned())
            .edit;
        let _ = TextField::new("Path")
            .code()
            .show(ui, &mut "~/shots/010/render_####.exr".to_owned())
            .edit;
        title(ui, "Numbers");
        ui.horizontal(|ui| {
            let width = 104.0;
            for (name, value, spec) in [
                ("Count", &mut s.number, NumberSpec::whole()),
                ("Length", &mut s.length, NumberSpec::length()),
                ("Angle", &mut s.angle, NumberSpec::angle()),
            ] {
                let _ = NumberField::new(name, spec)
                    .width(width)
                    .show(ui, std::slice::from_mut(value))
                    .edit;
            }
        });
        let _ = slider(ui, "Opacity", &mut s.percent, &NumberSpec::percent(), 220.0).edit;

        let ui = &mut columns[1];
        title(ui, "Choice and colour");
        let _ = choice(
            ui,
            "Blend mode",
            &["Opaque", "Masked", "Transparent"],
            std::slice::from_mut(&mut s.mode),
            180.0,
        )
        .edit;
        let _ = color_field(ui, "Paint", &mut s.colors, ColorSpec::default(), 180.0).edit;
        let _ = color_field(
            ui,
            "Glass",
            &mut s.glass,
            ColorSpec {
                alpha: true,
                hdr: false,
            },
            180.0,
        )
        .edit;
        title(ui, "Progress");
        progress(ui, "Rendering", "Frame 128 of 200", Some(0.64), true);
        progress(ui, "Baking light", "", None, true);
        title(ui, "Icons");
        let p = Palette::of(ui);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
            for icon in Icon::ALL {
                icon.show(ui, p.text);
            }
        });
        title(ui, "Text styles");
        ui.label(RichText::new("Heading 15 semi-bold").font(theme::heading()));
        ui.label(strong("Medium 13, for group titles"));
        ui.label("Body 13: The quick brown fox, Größe, Ångström, Ελλάδα, Привет");
        ui.label(
            RichText::new("Small 11, for details and units")
                .font(theme::small())
                .color(p.text_weak),
        );
        ui.label(RichText::new("mono 12.5 → fn main() { x != 0 }").font(theme::mono()));
        ui.horizontal(|ui| {
            ui.colored_label(p.error, "Error");
            ui.colored_label(p.warning, "Warning");
            ui.colored_label(p.success, "Success");
            ui.colored_label(p.accent, "Accent");
            ui.colored_label(p.text_disabled, "Disabled");
        });
    });
}

fn properties(ui: &mut Ui, s: &mut State) {
    two_columns(ui, |columns| {
        let ui = &mut columns[0];
        let _ = TextField::new("Filter properties")
            .hint("Filter")
            .icon(Icon::Search)
            .show(ui, &mut s.filter)
            .edit;
        let filter = s.filter.clone();
        PropertyGrid::new("Object properties")
            .filter(&filter)
            .show(ui, |rows| {
                rows.section("Object", |rows| {
                    let _ = rows.text("Name", &mut s.names, None);
                    let _ = rows.toggle("Visible", &mut s.checks[0..1], Some(false));
                });
                rows.section("Transform", |rows| {
                    let _ = rows.vector(
                        "Position",
                        &mut s.positions,
                        NumberSpec::length(),
                        Some([0.0; 3]),
                    );
                    let _ = rows.vector(
                        "Rotation",
                        &mut [[0.0, s.angle, 0.0]],
                        NumberSpec::angle(),
                        Some([0.0; 3]),
                    );
                    let _ =
                        rows.vector("Scale", &mut s.scale, NumberSpec::default(), Some([1.0; 3]));
                });
                rows.section("Material", |rows| {
                    let _ = rows.choice(
                        "Blend mode",
                        std::slice::from_mut(&mut s.mode),
                        &["Opaque", "Masked", "Transparent"],
                        Some(0),
                    );
                    let _ = rows.color(
                        "Base colour",
                        &mut s.colors,
                        ColorSpec::default(),
                        Some([0.5, 0.5, 0.5, 1.0]),
                    );
                    let _ = rows.color(
                        "Glow",
                        &mut s.light,
                        ColorSpec {
                            alpha: false,
                            hdr: true,
                        },
                        None,
                    );
                    let _ = rows.slider(
                        "Roughness",
                        std::slice::from_mut(&mut s.percent),
                        NumberSpec::percent(),
                        Some(0.5),
                    );
                    let _ = rows.asset(
                        "Base texture",
                        &mut s.texture,
                        AssetSpec {
                            kind: "texture",
                            icon: Icon::Image,
                            available: &ASSETS,
                        },
                    );
                });
            });

        let ui = &mut columns[1];
        title(ui, "Search with results");
        let entries: Vec<Entry<'_>> = s
            .commands
            .iter()
            .map(|command| Entry {
                text: &command.title,
                detail: &command.category,
                right: command.shortcut.map(|k| k.text()).unwrap_or_default(),
                icon: command.icon,
                enabled: command.enabled,
            })
            .collect();
        let id = ui.scope_id().with("search");
        SearchList {
            name: "Search",
            hint: "Search",
            rows: 8,
        }
        .show(ui, id, &mut s.query, &entries, |_| 0);
    });
}

/// Name, parent and icon of every object.
const SCENE: &[(&str, Option<usize>, Icon)] = &[
    ("Set", None, Icon::Folder),
    ("Ground", Some(0), Icon::Mesh),
    ("Barrier left", Some(0), Icon::Mesh),
    ("Barrier right", Some(0), Icon::Mesh),
    ("Hero Car", None, Icon::Object),
    ("Body", Some(4), Icon::Mesh),
    ("Doors", Some(4), Icon::Folder),
    ("Door front left", Some(6), Icon::Mesh),
    ("Door front right", Some(6), Icon::Mesh),
    ("Wheels", Some(4), Icon::Folder),
    ("Engine sound", Some(4), Icon::Sound),
    ("Key light", None, Icon::Light),
    ("Fill light", None, Icon::Light),
    ("Shot camera", None, Icon::Camera),
    ("Wheel spin", Some(9), Icon::Script),
];

struct Scene;

impl TreeSource for Scene {
    type Key = usize;

    fn revision(&self) -> u64 {
        0
    }
    fn children(&self, parent: Option<usize>, out: &mut Vec<usize>) {
        out.extend((0..SCENE.len()).filter(|&key| SCENE[key].1 == parent));
    }
    fn has_children(&self, key: usize) -> bool {
        SCENE.iter().any(|(_, parent, _)| *parent == Some(key))
    }
    fn parent(&self, key: usize) -> Option<usize> {
        SCENE[key].1
    }
    fn contains(&self, key: usize) -> bool {
        key < SCENE.len()
    }
    fn label(&self, key: usize) -> Cow<'_, str> {
        SCENE[key].0.into()
    }
    fn icon(&self, key: usize) -> Option<Icon> {
        Some(SCENE[key].2)
    }
}

struct Assets;

const FILES: [(&str, &str, u32); 9] = [
    ("hero_car.glb", "Mesh", 48_230),
    ("paint_basecolor.png", "Texture", 12_400),
    ("paint_normal.png", "Texture", 18_020),
    ("tyre_roughness.png", "Texture", 4_096),
    ("asphalt_basecolor.png", "Texture", 21_777),
    ("engine_idle.wav", "Sound", 2_304),
    ("engine_9000rpm.wav", "Sound", 3_120),
    ("overcast_noon.exr", "Sky", 96_500),
    ("wheel_spin.rhai", "Script", 3),
];

impl TableSource for Assets {
    fn revision(&self) -> u64 {
        0
    }
    fn row_count(&self) -> usize {
        FILES.len()
    }
    fn cell(&self, row: usize, column: usize) -> Cow<'_, str> {
        let (name, kind, size) = FILES[row];
        match column {
            0 => name.into(),
            1 => kind.into(),
            _ => format!("{:.1} MB", f64::from(size) / 1000.0).into(),
        }
    }
    fn compare(&self, a: usize, b: usize, column: usize) -> std::cmp::Ordering {
        match column {
            0 => FILES[a].0.cmp(FILES[b].0),
            1 => FILES[a].1.cmp(FILES[b].1),
            _ => FILES[a].2.cmp(&FILES[b].2),
        }
    }
    fn icon(&self, row: usize) -> Option<Icon> {
        Some(match FILES[row].1 {
            "Mesh" => Icon::Mesh,
            "Sound" => Icon::Sound,
            "Script" => Icon::Script,
            _ => Icon::Image,
        })
    }
}

/// A small picture of every asset, made here instead of read from files.
struct Pictures(Vec<TextureHandle>);

impl Pictures {
    fn new(ctx: &studio_ui::Context) -> Self {
        let picture = |item: usize| {
            let size = [[128, 128], [128, 72], [80, 128]][item % 3];
            let hue = item as f32 * 0.17 % 1.0;
            let pixels = (0..size[1]).flat_map(|y| {
                (0..size[0]).map(move |x| {
                    // A ball in front of a wall.
                    let at = vec2(
                        x as f32 - size[0] as f32 / 2.0,
                        y as f32 - size[1] as f32 / 2.0,
                    ) / 32.0;
                    let light = if at.length() < 1.0 {
                        let z = (1.0 - at.length_sq()).sqrt();
                        ((-at.x - at.y + z) / 1.7).clamp(0.08, 1.0)
                    } else {
                        0.2 + 0.15 * (y as f32 / size[1] as f32)
                    };
                    let strong = if at.length() < 1.0 { 0.75 } else { 0.25 };
                    studio_ui::egui::ecolor::Hsva::new(hue, strong, light, 1.0).into()
                })
            });
            let image = ColorImage::new(size, pixels.collect());
            ctx.load_texture(format!("asset {item}"), image, TextureOptions::LINEAR)
        };
        Self((0..FILES.len() * 3).map(picture).collect())
    }
}

impl GridSource for Pictures {
    fn count(&self) -> usize {
        60
    }
    fn label(&self, item: usize) -> Cow<'_, str> {
        let (name, _, _) = FILES[item % FILES.len()];
        if item < FILES.len() {
            name.into()
        } else {
            format!("v{}_{name}", item / FILES.len() + 1).into()
        }
    }
    fn picture(&self, item: usize) -> Picture {
        match self.0.get(item) {
            _ if item % FILES.len() == 5 => Picture::None,
            _ if item % 11 == 4 => Picture::Loading,
            Some(texture) => Picture::Ready(texture.id(), texture.resolution_vec2()),
            None => Picture::Loading,
        }
    }
    fn icon(&self, item: usize) -> Icon {
        Assets.icon(item % FILES.len()).unwrap_or(Icon::File)
    }
}

/// The lists assets are found in: pictures, a table and the scene to put them.
fn lists(ui: &mut Ui, s: &mut State) {
    let pictures = s.pictures.take();
    let pictures = pictures.unwrap_or_else(|| Pictures::new(ui.ctx()));
    ui.horizontal(|ui| {
        title(ui, "Pictures");
        let _ = s.grid.size_slider(ui, "Picture size", 140.0);
    });
    let out = Grid::new("Pictures")
        .height(250.0)
        .drag_items()
        .show(ui, &mut s.grid, &pictures);
    if let Some(items) = out.drag_started {
        let label = format!("{} assets", items.len());
        drag::carry(ui, &out.response, items, label, Some(Icon::Image));
    }
    s.pictures = Some(pictures);
    ui.add_space(space::M);
    two_columns(ui, |columns| {
        let list = [
            Column::new("Name", 170.0),
            Column::new("Kind", 80.0),
            Column::number("Size", 90.0),
        ];
        let _ = Table::new("Files", &list).editable().drag_rows().show(
            &mut columns[0],
            &mut s.workspace.table,
            &Assets,
        );
        let _ = Tree::new("Objects")
            .accept(&|carried, _| carried.items::<usize>().is_some())
            .show(&mut columns[1], &mut s.workspace.tree, &Scene);
    });
}

struct Workspace {
    dock: Dock,
    tree: TreeState<usize>,
    table: TableState,
    time: TimeView,
    playhead: i64,
    curves: CurveState,
    curve: Curve,
}

impl Workspace {
    fn new() -> Self {
        let layout = Layout::row([
            (
                1.0,
                Layout::column([
                    (1.2, Layout::tabs(["outliner", "layers"])),
                    (1.0, Layout::tabs(["assets"])),
                ]),
            ),
            (
                1.7,
                Layout::column([
                    (1.2, Layout::tabs(["viewport", "script"])),
                    (1.0, Layout::tabs(["curves", "mixer"])),
                ]),
            ),
        ]);
        let mut tree = TreeState::default();
        for open in [4, 6] {
            tree.set_expanded(open, true);
        }
        let mut free = CurveKey::new(52.0, 0.9).shape(CurveShape::Free);
        free.before = [-12.0, -0.5];
        free.after = [16.0, 0.4];
        let mut table = TableState::default();
        table.widths = vec![150.0, 60.0, 70.0];
        table.sort = Some(Sort {
            column: 2,
            descending: true,
        });
        Self {
            dock: Dock::new("workspace", layout),
            tree,
            table,
            time: TimeView {
                start: -8.0,
                zoom: 4.2,
            },
            playhead: 37,
            curves: CurveState {
                selected: [2].into(),
                ..CurveState::default()
            },
            curve: Curve::new([
                CurveKey::new(0.0, 0.0),
                CurveKey::new(24.0, 0.35).shape(CurveShape::Linear),
                free,
                CurveKey::new(84.0, 0.55).shape(CurveShape::Step),
                CurveKey::new(100.0, 0.2),
            ]),
        }
    }
}

/// What the dock's panels show and change.
struct Panels<'a> {
    workspace: &'a mut Workspace,
    checks: &'a mut [bool; 4],
}

impl DockContent for Panels<'_> {
    fn title(&self, panel: &str) -> String {
        let mut title = panel.to_owned();
        title[..1].make_ascii_uppercase();
        title
    }
    fn icon(&self, panel: &str) -> Option<Icon> {
        Some(match panel {
            "viewport" => Icon::Camera,
            "curves" => Icon::Curve,
            "assets" => Icon::Folder,
            "script" => Icon::Script,
            "mixer" => Icon::Sound,
            _ => Icon::Object,
        })
    }
    fn can_close(&self, panel: &str) -> bool {
        panel != "viewport"
    }
    fn is_modified(&self, panel: &str) -> bool {
        panel == "script"
    }
    fn show(&mut self, ui: &mut Ui, panel: &str) {
        let p = Palette::of(ui);
        let (w, checks) = (&mut *self.workspace, &mut *self.checks);
        match panel {
            "outliner" => {
                let mut eye = |ui: &mut Ui, key: usize| {
                    let icon = if key == 3 {
                        Icon::Hidden
                    } else {
                        Icon::Visible
                    };
                    let name = format!("Show {}", SCENE[key].0);
                    if ui.add(Button::icon_only(icon, &name)).clicked() {
                        checks[0] = !checks[0];
                    }
                };
                let _ = Tree::new("Objects")
                    .tail(26.0, &mut eye)
                    .show(ui, &mut w.tree, &Scene);
            }
            "assets" => {
                let columns = [
                    Column::new("Name", 150.0),
                    Column::new("Kind", 60.0),
                    Column::number("Size", 70.0),
                ];
                let _ = Table::new("Files", &columns).show(ui, &mut w.table, &Assets);
            }
            "curves" => {
                ui.spacing_mut().item_spacing.y = 0.0;
                let _ = Ruler::new("Time", 24, (0, 100)).show(ui, &mut w.time, &mut w.playhead);
                let _ = CurveEditor::new("Suspension height")
                    .playhead(w.playhead)
                    .show(ui, &mut w.time, &mut w.curves, &mut w.curve);
            }
            _ => {
                let rect = ui.max_rect();
                ui.painter().rect_filled(rect, 0.0, p.window);
                ui.painter().text(
                    rect.center(),
                    studio_ui::Align2::CENTER_CENTER,
                    "A 3D view goes here",
                    theme::body(),
                    p.text_weak,
                );
            }
        }
    }
}

fn workspace(ui: &mut Ui, s: &mut State) {
    // The dock is shown by, and shows, the same workspace.
    let mut dock = std::mem::replace(&mut s.workspace.dock, Dock::new("empty", Layout::tabs([])));
    let mut panels = Panels {
        workspace: &mut s.workspace,
        checks: &mut s.checks,
    };
    let _ = dock.show(ui, &mut panels);
    s.workspace.dock = dock;
}

type Page = (
    &'static str,
    fn(&mut Harness<State>),
    fn(&mut Ui, &mut State),
);

/// Every page: its name, what to do before the picture, and its content.
const PAGES: &[Page] = &[
    ("basics", |_| {}, basics),
    ("properties", |_| {}, properties),
    (
        "workspace",
        |h| {
            use studio_ui::Modifiers;
            use studio_ui::accesskit::Role;
            h.click(Role::TreeItem, "Body");
            h.hold(Modifiers::SHIFT);
            h.click(Role::TreeItem, "Door front left");
            h.hold(Modifiers::NONE);
        },
        workspace,
    ),
    (
        "own_window",
        |h| {
            h.state.workspace.dock.float("curves");
            h.settle();
        },
        workspace,
    ),
    (
        "lists",
        |h| {
            use studio_ui::Modifiers;
            use studio_ui::accesskit::Role;
            let kind = h.find(Role::ColumnHeader, "Kind").rect.center();
            let size = h.find(Role::ColumnHeader, "Size").rect.center();
            h.drag(kind, size + vec2(40.0, 0.0));
            let name = h
                .find(Role::GridCell, "asphalt_basecolor.png")
                .rect
                .center();
            h.double_click_at(name);
            h.type_text("asphalt_wet.png");
            h.hold(Modifiers::NONE);
        },
        lists,
    ),
    (
        "drag",
        |h| {
            use studio_ui::Modifiers;
            use studio_ui::accesskit::Role;
            let picture = |h: &Harness<State>, name: &str| {
                h.find(Role::ListBoxOption, name).rect.center_top() + vec2(0.0, 50.0)
            };
            let first = picture(h, "hero_car.glb");
            h.click_at(first);
            h.hold(Modifiers::COMMAND);
            for name in ["paint_basecolor.png", "tyre_roughness.png"] {
                let at = picture(h, name);
                h.click_at(at);
            }
            h.hold(Modifiers::NONE);
            let to = h.find(Role::TreeItem, "Doors").rect.center();
            h.drag_hold(first, to);
        },
        lists,
    ),
    (
        "rectangle",
        |h| {
            use studio_ui::accesskit::Role;
            let first = h.find(Role::ListBoxOption, "hero_car.glb").rect;
            let to = h.find(Role::ListBoxOption, "engine_idle.wav").rect;
            h.drag_hold(first.left_top() + vec2(1.0, 1.0), to.left_center());
        },
        lists,
    ),
    (
        "keyboard",
        |h| {
            for _ in 0..16 {
                h.key(Key::Tab);
            }
        },
        basics,
    ),
    (
        "colour",
        |h| h.click(studio_ui::accesskit::Role::ColorWell, "Glass"),
        basics,
    ),
    (
        "menu",
        |h| h.click(studio_ui::accesskit::Role::MenuItem, "File"),
        basics,
    ),
    (
        "palette",
        |h| {
            h.state.palette.open();
            h.settle();
            h.type_text("s");
        },
        properties,
    ),
    (
        "messages",
        |h| {
            h.state.dialog = true;
            h.state
                .toasts
                .push(ToastKind::Success, "Saved hero_car.studio");
            h.state.toasts.push_with_action(
                ToastKind::Warning,
                "Two textures are larger than 8K. They will be scaled down when the shot is rendered.",
                "Show textures",
                "open",
            );
            h.state.toasts.push(
                ToastKind::Error,
                "Could not read paint_normal.png: the file is damaged.",
            );
            h.settle();
        },
        properties,
    ),
];

fn main() {
    let mut arguments = std::env::args().skip(1);
    let folder = PathBuf::from(arguments.next().unwrap_or_else(|| "gallery".into()));
    let only = arguments.next();
    std::fs::create_dir_all(&folder).expect("the folder can be made");
    for &(name, prepare, page) in PAGES {
        if only.as_ref().is_some_and(|only| only != name) {
            continue;
        }
        for theme in Theme::ALL {
            for scale in [1.0, 1.5, 2.0] {
                let mut state = State::new();
                if name == "workspace" {
                    state.margin = [0, 0];
                }
                let mut harness =
                    Harness::with([860.0, 580.0], scale, theme, state, move |ui, state| {
                        frame(ui, state, page);
                    });
                prepare(&mut harness);
                let file = format!(
                    "{name}_{}_{:.0}.png",
                    theme.name().to_lowercase(),
                    scale * 100.0
                );
                let png = harness.image().encode_png().expect("a picture");
                std::fs::write(folder.join(&file), png).expect("the picture can be written");
                let unnamed = harness.unnamed_controls();
                assert!(unnamed.is_empty(), "controls without a name: {unnamed:?}");
                println!("{file}");
            }
        }
    }
}
