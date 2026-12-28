//! The editor for materials, as a panel of Studio.
//!
//! What a material does is drawn as nodes with wires between them. A ball, a cube, a plane or a
//! model of the project wears it while it is made, so every change shows at once. A material can
//! also be an instance of another one, which only has other values. All changes are steps that can
//! be undone, and nothing is written before someone saves.

use std::collections::BTreeSet;
use std::path::Path;

use materials::{
    Fault, InstanceDef, MaterialDef, MaterialFile, Note, Parameter, ParameterKind, READY_MADE,
    ReadyMade, Value, Wire, inputs_of, outputs_of,
};
use studio_ui::controls::button::Button;
use studio_ui::controls::drag;
use studio_ui::controls::property::AssetDrag;
use studio_ui::controls::sides::{Side, Sides};
use studio_ui::document::{Contents, Format as _};
use studio_ui::{
    CentralPanel, Command, CommandSet, Frame, Icon, Key, Margin, Palette, Pos2, Response, RichText,
    Shortcut, TextureId, Ui, vec2,
};

mod canvas;
mod document;
mod finder;
mod inspector;
mod outline;
mod trial;
mod words;

pub use document::placed;
pub use trial::{Materials, On, Setting, Trial, read as read_material};

use canvas::Canvas;
use document::{Document, MaterialFormat, nodes};
use finder::{Found, Link, Pick};
use trial::{Libraries, Now};

/// The ending of material files.
pub const ENDING: &str = "bsmat";
/// What texture files are called when they are dragged.
const TEXTURE: &str = "texture";

/// What the properties show.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Chosen {
    #[default]
    Material,
    /// The number of the output is 0.
    Nodes(BTreeSet<u32>),
    Note(usize),
    Parameter(String),
}

impl Chosen {
    fn of(ids: BTreeSet<u32>) -> Self {
        if ids.is_empty() {
            Self::Material
        } else {
            Self::Nodes(ids)
        }
    }

    fn has(&self, id: u32) -> bool {
        matches!(self, Self::Nodes(ids) if ids.contains(&id))
    }

    /// Choose a node, or with `toggles` add it to the others or take it away.
    fn click(&mut self, id: u32, toggles: bool) {
        let mut ids = match self {
            Self::Nodes(ids) if toggles => std::mem::take(ids),
            _ => BTreeSet::new(),
        };
        if !ids.remove(&id) {
            ids.insert(id);
        }
        *self = Self::of(ids);
    }

    fn one(&self) -> Option<u32> {
        match self {
            Self::Nodes(ids) if ids.len() == 1 => ids.first().copied(),
            _ => None,
        }
    }
}

fn write_new(root: &Path, path: &str, material: &MaterialFile) -> Result<(), String> {
    let file = root.join(path);
    if file.symlink_metadata().is_ok() {
        return Err(format!("`{path}` is already there"));
    }
    studio_ui::document::write(&file, &MaterialFormat::write(material)?)
}

/// Writes a new material that is only a colour. An existing file is not replaced.
pub fn create(root: &Path, path: &str) -> Result<(), String> {
    write_new(root, path, &MaterialFile::Nodes(Box::default()))
}

/// Writes one of the ready-made materials, and its pictures and sounds beside it.
pub fn create_ready(root: &Path, path: &str, ready: &str) -> Result<(), String> {
    let found = ReadyMade::named(ready).ok_or_else(|| {
        let known = READY_MADE
            .iter()
            .map(|it| format!("{}: {}", it.name, it.about));
        let known: Vec<String> = known.collect();
        format!(
            "there is no ready-made material `{ready}`. These are:\n{}",
            known.join("\n")
        )
    })?;
    // Before anything is written for it.
    if root.join(path).symlink_metadata().is_ok() {
        return Err(format!("`{path}` is already there"));
    }
    write_new(
        root,
        path,
        &found.bring(&root.join(document::folder_of(path)))?,
    )
}

/// Writes a new instance of the material `of`, which starts at the project folder as well.
pub fn create_instance(root: &Path, path: &str, of: &str) -> Result<(), String> {
    let instance = InstanceDef {
        of: asset_db::catalog::relative_uri(document::folder_of(path), of),
        ..InstanceDef::default()
    };
    write_new(root, path, &MaterialFile::Instance(instance))
}

/// A name for a parameter that none has yet.
fn free_name(def: &MaterialDef, like: &str) -> String {
    let like: String = like.chars().filter(|c| !":.\n".contains(*c)).collect();
    let like = match like.trim() {
        "" => "value",
        like => like,
    };
    let free = |name: &String| def.parameter(name).is_none();
    let mut all = (2..).map(|number| format!("{like} {number}"));
    let first = like.to_owned();
    if free(&first) {
        first
    } else {
        all.find(free).unwrap_or(first)
    }
}

/// A material that is open.
pub struct MaterialScreen {
    document: Document,
    libraries: Libraries,
    trial: Trial,
    chosen: Chosen,
    canvas: Canvas,
    commands: CommandSet,
    /// The list of ready-made materials is open.
    starts: bool,
    /// The nodes that were copied here last.
    copied: Option<String>,
    /// Another file that someone wants to see.
    wanted: Option<String>,
    /// The keyboard is on the picture.
    on_picture: bool,
}

impl MaterialScreen {
    /// `path` starts at the project folder `root`.
    pub fn open(root: &Path, path: &str) -> Result<Self, String> {
        let new = |id, title: &str| Command::new(id, "Material", title);
        let document = Document::open(root, path)?;
        // One that is still empty can begin as another one.
        let empty = matches!(document.now(), MaterialFile::Nodes(def) if def.nodes.is_empty());
        Ok(Self {
            document,
            libraries: Libraries::new(root),
            trial: Trial::default(),
            chosen: Chosen::Material,
            canvas: Canvas::default(),
            commands: CommandSet::new([
                new("add_node", "Add Node…")
                    .icon(Icon::Plus)
                    .shortcut(Shortcut::plain(Key::A)),
                new("new_parameter", "New Parameter").icon(Icon::Settings),
                new("make_parameter", "Make It a Parameter").shortcut(Shortcut::plain(Key::P)),
                new("note", "Add Note").shortcut(Shortcut::plain(Key::C)),
                new("look", "Look at Its Result")
                    .icon(Icon::Visible)
                    .shortcut(Shortcut::plain(Key::L)),
                new("disconnect", "Take Its Wires Off"),
                new("arrange", "Arrange Nodes").icon(Icon::Grid),
                new("frame", "Show Everything").shortcut(Shortcut::plain(Key::F)),
                new("select_all", "Select All").shortcut(Shortcut::ctrl(Key::A)),
                new("copy", "Copy").shortcut(Shortcut::ctrl(Key::C)),
                new("cut", "Cut").shortcut(Shortcut::ctrl(Key::X)),
                new("paste", "Paste").shortcut(Shortcut::ctrl(Key::V)),
                new("duplicate", "Duplicate")
                    .icon(Icon::Copy)
                    .shortcut(Shortcut::ctrl(Key::D)),
                new("delete", "Delete")
                    .icon(Icon::Trash)
                    .shortcut(Shortcut::plain(Key::Delete)),
            ]),
            starts: empty,
            copied: None,
            wanted: None,
            on_picture: false,
        })
    }

    pub fn path(&self) -> &str {
        self.document.path()
    }

    pub fn material(&self) -> &MaterialFile {
        self.document.now()
    }

    /// Its nodes, unless it is an instance.
    pub fn nodes(&self) -> Option<&MaterialDef> {
        match self.document.now() {
            MaterialFile::Nodes(def) => Some(def),
            MaterialFile::Instance(_) => None,
        }
    }

    /// Changes with every change of [`Self::material`].
    pub fn revision(&self) -> u64 {
        self.document.revision()
    }

    /// The material on something.
    pub fn trial(&self) -> &Trial {
        &self.trial
    }

    pub fn chosen(&self) -> &Chosen {
        &self.chosen
    }

    pub fn choose(&mut self, chosen: Chosen) {
        self.chosen = chosen;
        self.check();
    }

    /// What the material is tried on.
    pub fn try_on(&mut self, setting: Setting) {
        self.trial.set(setting);
    }

    /// Why the last change was refused.
    pub fn problem(&self) -> Option<&str> {
        self.document.problem.as_deref()
    }

    /// What is wrong with the nodes.
    pub fn fault(&self) -> Option<&Fault> {
        self.trial.fault.as_ref()
    }

    /// The path of another material that somebody wants to open, once.
    pub fn take_wanted(&mut self) -> Option<String> {
        self.wanted.take()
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

    /// Writes the material, in place of what is in the file now.
    pub fn save(&mut self) -> Result<(), String> {
        self.document.save()
    }

    /// Files may have changed while another program had the keyboard.
    pub fn refresh(&mut self) {
        self.libraries.refresh();
        self.document.look_again();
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
        self.commands.get(command).is_some() || matches!(command, "undo" | "redo" | "save")
    }

    /// Does what a command says. Those of other screens are ignored.
    pub fn command(&mut self, id: &str) {
        match id {
            "undo" => self.document.undo(),
            "redo" => self.document.redo(),
            "add_node" => self.canvas.find(None, None),
            "new_parameter" => self.add(Pick::NewParameter, self.canvas.place, None),
            "make_parameter" => self.make_parameter(),
            "note" => self.add_note(),
            "look" => self.look(),
            "frame" => match self.document.now() {
                MaterialFile::Nodes(_) if !self.on_picture => self.canvas.show_all(),
                _ => self.trial.look_at_all(),
            },
            "arrange" => {
                self.document.edit(
                    "Arrange",
                    nodes(|def| {
                        canvas::arrange(def);
                        Ok(())
                    }),
                );
                self.canvas.show_all();
            }
            "select_all" => {
                let all = self.nodes().into_iter().flat_map(MaterialDef::all);
                self.chosen = Chosen::of(all.map(|node| node.id).collect());
            }
            "disconnect" => {
                let ids = self.ids();
                self.document.edit(
                    "Take Wires Off",
                    nodes(|def| {
                        for id in ids {
                            if let Some(node) = def.node_mut(id) {
                                node.wires.clear();
                            }
                        }
                        Ok(())
                    }),
                );
            }
            "duplicate" => {
                if let Some(def) = self.nodes() {
                    let part = def.part(&self.ids());
                    self.paste(part, "Duplicate", vec2(32.0, 32.0));
                }
            }
            "paste" => self.pasted(),
            "delete" => self.delete(),
            _ => {}
        }
        self.check();
    }

    fn ids(&self) -> BTreeSet<u32> {
        match &self.chosen {
            Chosen::Nodes(ids) => ids.clone(),
            _ => BTreeSet::new(),
        }
    }

    /// Adds what somebody picked from the list, and connects it.
    fn add(&mut self, pick: Pick, at: Pos2, link: Option<Link>) {
        let at = canvas::snapped(at);
        let mut new = None;
        let label = match &pick {
            Pick::Kind(kind) => format!("Add {}", kind.title),
            Pick::Parameter(name) => format!("Add {name}"),
            Pick::NewParameter => "New Parameter".to_owned(),
        };
        let mut named = None;
        self.document.edit(
            &label,
            nodes(|def| {
                // What it goes to stays right of it, and what it comes from left.
                let at = match link {
                    Some(Link::To(..)) => at - vec2(200.0, 40.0),
                    Some(Link::From(_)) => at - vec2(0.0, 40.0),
                    None => at,
                };
                let at = canvas::snapped(at).into();
                let id = match &pick {
                    Pick::Kind(kind) => def.add(kind.word, at),
                    Pick::Parameter(name) => add_reader(def, name, at),
                    Pick::NewParameter => {
                        let parameter = parameter_for(def, link.as_ref());
                        let name = parameter.name.clone();
                        def.parameters.push(parameter);
                        named = Some(name.clone());
                        add_reader(def, &name, at)
                    }
                };
                new = Some(id);
                match &link {
                    Some(Link::From(wire)) => {
                        let input = def.node(id).and_then(canvas::first_free);
                        let input = input.ok_or("it takes nothing")?;
                        def.connect(wire.clone(), id, &input)
                    }
                    Some(Link::To(node, input)) => {
                        let output = def.node(id).map_or(&[][..], outputs_of).first();
                        let output = output.map_or("", |port| port.name).to_owned();
                        def.connect(Wire { node: id, output }, *node, input)
                    }
                    None => Ok(()),
                }
            }),
        );
        self.chosen = match (named, new) {
            (Some(name), _) => Chosen::Parameter(name),
            (_, Some(id)) => Chosen::Nodes([id].into()),
            _ => return,
        };
    }

    fn new_parameter(&mut self) {
        let mut name = String::new();
        self.document.edit(
            "New Parameter",
            nodes(|def| {
                let parameter = parameter_for(def, None);
                name.clone_from(&parameter.name);
                def.parameters.push(parameter);
                Ok(())
            }),
        );
        self.choose(Chosen::Parameter(name));
    }

    /// Turns constants into parameters, which keep what they were.
    fn make_parameter(&mut self) {
        let ids = self.ids();
        let mut last = None;
        let mut any = false;
        self.document.edit(
            "Make It a Parameter",
            nodes(|def| {
                for id in ids {
                    let Some(node) = def.node(id) else { continue };
                    let named = if node.name.is_empty() {
                        node.kind.clone()
                    } else {
                        node.name.clone()
                    };
                    let inputs = inputs_of(node);
                    let value = inputs.first().and_then(|(name, input)| {
                        Some(words::numbers(node, name, input)?.to_vec())
                    });
                    let kind = match (node.kind.as_str(), value.as_deref()) {
                        ("number", Some([value, ..])) => ParameterKind::Number {
                            value: *value,
                            range: None,
                        },
                        ("color", Some([r, g, b, ..])) => ParameterKind::Color {
                            value: [*r, *g, *b, 1.0],
                        },
                        ("vector", Some([x, y, z, ..])) => ParameterKind::Vector {
                            value: [*x, *y, *z],
                        },
                        _ => continue,
                    };
                    let name = free_name(def, &named);
                    def.parameters.push(Parameter {
                        name: name.clone(),
                        about: String::new(),
                        kind,
                    });
                    if let Some(node) = def.node_mut(id) {
                        node.kind = "parameter".to_owned();
                        node.name.clear();
                        node.wires.clear();
                        node.set = [("name".to_owned(), Value::Text(name.clone()))].into();
                    }
                    any = true;
                    last = Some(name);
                }
                Ok(())
            }),
        );
        if !any {
            let why = "only a number, a color or a direction becomes a parameter";
            self.document.problem = Some(why.to_owned());
        }
        if let Some(name) = last {
            self.chosen = Chosen::Parameter(name);
        }
    }

    /// A note around what is chosen, or an empty one.
    fn add_note(&mut self) {
        let (ids, place) = (self.ids(), canvas::snapped(self.canvas.place));
        let mut index = 0;
        let done = self.document.edit(
            "Add Note",
            nodes(|def| {
                let rect = if ids.is_empty() {
                    studio_ui::Rect::from_min_size(place, vec2(240.0, 160.0))
                } else {
                    canvas::around(def, &ids)
                };
                index = def.notes.len();
                def.notes.push(Note {
                    text: "Note".to_owned(),
                    at: rect.min.into(),
                    size: rect.size().into(),
                    color: [0.25, 0.4, 0.7],
                });
                Ok(())
            }),
        );
        if done {
            self.chosen = Chosen::Note(index);
        }
    }

    /// Shows what the first output of the chosen node has, then the next one, and in the end the
    /// material again.
    fn look(&mut self) {
        let node = self.chosen.one().and_then(|id| self.nodes()?.node(id));
        let mut setting = self.trial.setting().clone();
        setting.looks_at = node.and_then(|node| {
            let ports = outputs_of(node);
            let next = match &setting.looks_at {
                Some(wire) if wire.node == node.id => {
                    ports.iter().position(|port| port.name == wire.output)? + 1
                }
                _ => 0,
            };
            ports.get(next).map(|port| Wire {
                node: node.id,
                output: port.name.to_owned(),
            })
        });
        self.trial.set(setting);
    }

    fn paste(&mut self, part: MaterialDef, label: &str, by: studio_ui::Vec2) {
        if part.nodes.is_empty() {
            return;
        }
        let mut new = Vec::new();
        let done = self.document.edit(
            label,
            nodes(|def| {
                new = def.paste(&part, by.into());
                Ok(())
            }),
        );
        if done {
            self.chosen = Chosen::of(new.into_iter().collect());
        }
    }

    fn pasted(&mut self) {
        // A menu does not know what other programs copied.
        let text = self.canvas.pasted.take().or_else(|| self.copied.clone());
        let text = text.unwrap_or_default();
        match MaterialFile::from_json(&text) {
            Ok(MaterialFile::Nodes(part)) => {
                let all = part.nodes.iter().map(|node| Pos2::from(node.at));
                let corner = all.reduce(Pos2::min).unwrap_or_default();
                let by = canvas::snapped(self.canvas.place) - corner;
                self.paste(*part, "Paste", by);
            }
            _ => self.document.problem = Some("no nodes were copied".to_owned()),
        }
    }

    fn copy(&mut self, ctx: &studio_ui::Context) {
        let part = self.nodes().map(|def| def.part(&self.ids()));
        let part = part.filter(|part| !part.nodes.is_empty());
        if let Some(part) = part
            && let Ok(text) = MaterialFile::Nodes(Box::new(part)).to_json()
        {
            self.copied = Some(text.clone());
            ctx.copy_text(text);
        }
    }

    fn delete(&mut self) {
        let chosen = self.chosen.clone();
        let done = match chosen {
            Chosen::Material => return,
            Chosen::Nodes(ids) => self.document.edit(
                "Delete",
                nodes(|def| {
                    def.remove(&ids);
                    Ok(())
                }),
            ),
            Chosen::Note(index) => self.document.edit(
                "Delete Note",
                nodes(|def| {
                    if index < def.notes.len() {
                        def.notes.remove(index);
                    }
                    Ok(())
                }),
            ),
            Chosen::Parameter(name) => self.document.edit(
                "Delete Parameter",
                nodes(|def| {
                    // Its nodes would have nothing to say.
                    let reads = |node: &&materials::Node| node.reads(&name);
                    let ids = def.nodes.iter().filter(reads).map(|node| node.id);
                    let ids: BTreeSet<u32> = ids.collect();
                    def.remove(&ids);
                    def.parameters.retain(|parameter| parameter.name != name);
                    Ok(())
                }),
            ),
        };
        if done {
            self.chosen = Chosen::Material;
        }
    }

    /// What was chosen may be gone after a step was undone.
    fn check(&mut self) {
        let Some(def) = self.nodes() else {
            self.chosen = Chosen::Material;
            return;
        };
        let there = match &self.chosen {
            Chosen::Material => true,
            Chosen::Nodes(ids) => ids.iter().all(|id| def.node(*id).is_some()),
            Chosen::Note(index) => *index < def.notes.len(),
            Chosen::Parameter(name) => def.parameter(name).is_some(),
        };
        if !there {
            self.chosen = Chosen::Material;
        }
    }

    /// Show the editor in all the space of `ui`. The files are paths of the project, and `picture`
    /// is of [`Trial::scene`].
    pub fn show(&mut self, ui: &mut Ui, files: &Files<'_>, picture: Option<TextureId>) {
        self.check();
        let ctx = ui.ctx().clone();
        if self.canvas.listens || self.on_picture {
            for id in self.commands.take_shortcuts(&ctx) {
                self.command(id);
            }
        }
        self.document.watch(&ctx);
        let passed = ctx.input(|input| f64::from(input.stable_dt));
        let now = Now {
            path: self.document.path(),
            material: self.document.now(),
            revision: self.document.revision(),
        };
        self.trial.update(&ctx, &mut self.libraries, now, passed);

        let is_instance = self.nodes().is_none();
        Sides::new("material")
            .parts(270.0, 200.0..=600.0)
            .properties(310.0, 240.0..=600.0)
            .show(ui, |ui, side| match side {
                Side::Parts => {
                    if !is_instance {
                        let width = ui.available_width();
                        let height = (ui.available_height() * 0.45).clamp(90.0, 420.0);
                        self.picture(ui, vec2(width, width.min(height)), picture);
                    }
                    outline::show(ui, self, files);
                }
                Side::Properties => inspector::show(
                    ui,
                    &mut inspector::Work {
                        document: &mut self.document,
                        chosen: &mut self.chosen,
                        whole: self.trial.whole(),
                        files,
                    },
                ),
            });
        self.check();
        let fill = Palette::of(ui).field;
        CentralPanel::default()
            .frame(Frame::new().fill(fill))
            .show(ui, |ui| {
                self.banner(ui);
                if is_instance {
                    let size = ui.available_size().max(vec2(1.0, 1.0));
                    self.picture(ui, size, picture);
                    return;
                }
                let shown = canvas::Shown {
                    document: &mut self.document,
                    chosen: &mut self.chosen,
                    commands: &mut self.commands,
                    fault: self.trial.fault.as_ref(),
                    looks_at: self.trial.setting().looks_at.as_ref(),
                };
                let Some((picked, back)) = self.canvas.show(ui, shown) else {
                    return;
                };
                self.dropped(ui, &back);
                self.list(ui);
                match picked {
                    Some("copy") => self.copy(&ctx),
                    Some("cut") => {
                        self.copy(&ctx);
                        self.delete();
                    }
                    Some(id) => self.command(id),
                    None => {}
                }
            });
    }

    /// The list from which nodes are added, while it is open.
    fn list(&mut self, ui: &Ui) {
        let Some(mut finder) = self.canvas.finder.take() else {
            return;
        };
        let found = match self.nodes() {
            Some(def) => finder.show(ui, def),
            None => Found::Closed,
        };
        match found {
            Found::Open => self.canvas.finder = Some(finder),
            Found::Closed => {
                // Unless somebody clicked on something else that wants the keyboard.
                if ui
                    .memory(|memory| memory.focused())
                    .is_none_or(|id| finder.has(id))
                {
                    self.canvas.listen(ui);
                }
            }
            Found::Picked(pick) => {
                self.add(pick, finder.place, finder.link);
                self.canvas.listen(ui);
            }
        }
    }

    /// Pictures and parameters that are dragged here become nodes.
    fn dropped(&mut self, ui: &Ui, back: &Response) {
        let pictures = |carried: &drag::Carried| {
            let files = carried.items::<AssetDrag>().unwrap_or_default().iter();
            let pictures = files.filter(|asset| asset.kind == TEXTURE);
            pictures.map(|asset| asset.path.clone()).collect::<Vec<_>>()
        };
        let parameter = |carried: &drag::Carried| {
            let all = carried.items::<outline::Dragged>();
            all.and_then(<[_]>::first).cloned()
        };
        let takes =
            |carried: &drag::Carried| !pictures(carried).is_empty() || parameter(carried).is_some();
        let Some(over) = drag::over(ui, back, takes).filter(|over| over.dropped) else {
            return;
        };
        let (pictures, parameter) = (pictures(&over.carried), parameter(&over.carried));
        let place = canvas::snapped(self.canvas.to_canvas(over.pos));
        let folder = document::folder_of(self.document.path()).to_owned();
        let mut new = BTreeSet::new();
        self.document.edit(
            "Add Node",
            nodes(|def| {
                for (row, path) in pictures.iter().enumerate() {
                    let at = place + vec2(0.0, 184.0 * row as f32);
                    let id = def.add("picture", at.into());
                    let file = asset_db::catalog::relative_uri(&folder, path);
                    if let Some(node) = def.node_mut(id) {
                        node.set.insert("picture".to_owned(), Value::Text(file));
                    }
                    new.insert(id);
                }
                if let Some(outline::Dragged(name)) = &parameter {
                    new.insert(add_reader(def, name, place.into()));
                }
                Ok(())
            }),
        );
        self.chosen = Chosen::of(new);
    }

    fn picture(&mut self, ui: &mut Ui, size: studio_ui::Vec2, picture: Option<TextureId>) {
        let response = self.trial.view.show(ui, "Preview", size, picture);
        if response.double_clicked() {
            self.trial.look_at_all();
        }
        if response.clicked() || response.drag_started() {
            response.request_focus();
        }
        self.on_picture = response.has_focus();
    }

    /// What is wrong, over the canvas.
    fn banner(&mut self, ui: &mut Ui) {
        self.document.banner(ui);
        let p = Palette::of(ui);
        let bar = Frame::new()
            .fill(p.bar)
            .inner_margin(Margin::symmetric(8, 4));
        let (problem, trial) = (&self.document.problem, &self.trial);
        let fault = trial.fault.as_ref().map(|fault| {
            let node = self.nodes().and_then(|def| def.node(fault.node?));
            match node {
                Some(node) => format!("{}: {}", words::full_title(node), fault.text),
                None => fault.text.clone(),
            }
        });
        let text = match (problem.clone().or(fault), &trial.problem) {
            (Some(text), _) => Some((text, p.error)),
            (None, Some(problem)) => Some((problem.clone(), p.error)),
            _ if trial.waiting() => Some(("Reading files…".to_owned(), p.text_weak)),
            _ => None,
        };
        if let Some((text, color)) = text {
            bar.show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new(text).color(color));
            });
        }
        let seen = trial.setting().looks_at.as_ref();
        let seen = seen.and_then(|wire| Some(words::wire(self.nodes()?, wire)));
        if let Some(seen) = seen {
            let mut back = false;
            bar.show(ui, |ui| {
                ui.horizontal(|ui| {
                    let text = format!("The preview shows only: {seen}");
                    ui.label(RichText::new(text).color(p.success));
                    back = ui.add(Button::new("Show the Material")).clicked();
                });
            });
            if back {
                let mut setting = self.trial.setting().clone();
                setting.looks_at = None;
                self.trial.set(setting);
            }
        }
    }
}

/// Files of the project that can be chosen.
#[derive(Clone, Copy, Debug, Default)]
pub struct Files<'a> {
    pub pictures: &'a [String],
    pub models: &'a [String],
    pub materials: &'a [String],
    pub sounds: &'a [String],
    pub effects: &'a [String],
}

/// A node that reads a parameter. A picture needs one that knows where to look at it.
fn add_reader(def: &mut MaterialDef, name: &str, at: [f32; 2]) -> u32 {
    let picture = match def.parameter(name).map(|parameter| &parameter.kind) {
        Some(ParameterKind::Picture(picture)) => Some(picture.shows),
        _ => None,
    };
    let (kind, option) = match picture {
        Some(materials::As::Relief) => ("relief", "picture"),
        Some(_) => ("picture", "picture"),
        None => ("parameter", "name"),
    };
    let id = def.add(kind, at);
    if let Some(node) = def.node_mut(id) {
        let name = Value::Text(name.to_owned());
        node.set.insert(option.to_owned(), name);
    }
    id
}

/// A parameter that fits the input that it is made for, with what that is now.
fn parameter_for(def: &MaterialDef, link: Option<&Link>) -> Parameter {
    let to = match link {
        Some(Link::To(node, input)) => def.node(*node).and_then(|node| {
            let inputs = inputs_of(node);
            let (_, found) = inputs.iter().find(|(name, _)| name == input)?;
            let numbers = words::numbers(node, input, found).map(<[f32]>::to_vec);
            Some((
                words::input_title(input, found).to_lowercase(),
                *found,
                numbers,
            ))
        }),
        _ => None,
    };
    let (like, kind) = match to {
        Some((title, input, numbers)) => {
            let numbers = numbers.unwrap_or_default();
            let at = |i: usize| numbers.get(i).or(numbers.first()).copied().unwrap_or(0.0);
            let kind = match input.width {
                _ if input.color => ParameterKind::Color {
                    value: [at(0), at(1), at(2), 1.0],
                },
                materials::Width::Three => ParameterKind::Vector {
                    value: [at(0), at(1), at(2)],
                },
                _ => ParameterKind::Number {
                    value: at(0),
                    range: input.range,
                },
            };
            (title, kind)
        }
        None => (
            "value".to_owned(),
            ParameterKind::Number {
                value: 0.5,
                range: Some([0.0, 1.0]),
            },
        ),
    };
    Parameter {
        name: free_name(def, &like),
        about: String::new(),
        kind,
    }
}
