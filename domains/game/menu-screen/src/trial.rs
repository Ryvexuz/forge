//! The screen as it looks in a game, with everything that the editor needs to
//! know about where its parts are.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

use asset_db::catalog::resolve_uri;
use game_ui::{
    Affine, Change, FileUse, Fill, Input, Kind, Node, Options, Paint, Quad, ScreenDef, Seen,
    Source, State, Ui, When,
};
use preview_stage::Sheet;
use studio_ui::Context;
use studio_ui::loading::Library;
use words::{Book, Language, Reader};

const NAME: &str = "screen";
/// Room around the picture when all of it shows, in pixels.
const MARGIN: f32 = 24.0;
/// Words of the last things that were tried.
const HEARD: usize = 4;

pub struct Files {
    pub pictures: Library<gpu::scene::Picture>,
    pub fonts: Library<Vec<u8>>,
}

impl Files {
    pub fn new(root: &Path) -> Self {
        let picture = |root: &Path, path: &str| {
            let bytes = std::fs::read(root.join(path)).map_err(|e| e.to_string())?;
            gpu::scene::Picture::from_file(&bytes)
        };
        let font =
            |root: &Path, path: &str| std::fs::read(root.join(path)).map_err(|e| e.to_string());
        Self {
            pictures: Library::new(root, picture),
            fonts: Library::new(root, font),
        }
    }

    pub fn refresh(&mut self) {
        self.pictures.refresh();
        self.fonts.refresh();
    }
}

/// The size of a display that a screen can be looked at on.
pub struct Device {
    pub name: &'static str,
    pub size: [f32; 2],
}

macro_rules! devices {
    ($($name:literal $width:literal $height:literal),+ $(,)?) => {
        pub const DEVICES: &[Device] = &[$(Device { name: $name, size: [$width, $height] }),+];
    };
}

devices!(
    "Full HD, 16:9" 1920.0 1080.0,
    "Wide, 21:9" 2560.0 1080.0,
    "Handheld, 16:10" 1280.0 800.0,
    "Old, 4:3" 1440.0 1080.0,
    "Phone on Its Side" 2340.0 1080.0,
    "Phone" 1080.0 2340.0,
);

/// What is behind the screen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Backdrop {
    #[default]
    Scenery,
    Dark,
    Light,
}

impl Backdrop {
    pub const ALL: [(&'static str, Self); 3] = [
        ("Scenery", Self::Scenery),
        ("Dark", Self::Dark),
        ("Light", Self::Light),
    ];

    /// Shares of the height from top to bottom, with the colours at both ends.
    fn bands(self) -> &'static [(f32, f32, [f32; 3], [f32; 3])] {
        match self {
            Self::Scenery => &[
                (0.0, 0.58, [0.30, 0.48, 0.70], [0.76, 0.82, 0.86]),
                (0.58, 1.0, [0.42, 0.47, 0.36], [0.20, 0.23, 0.17]),
            ],
            Self::Dark => &[(0.0, 1.0, [0.06, 0.06, 0.08], [0.06, 0.06, 0.08])],
            Self::Light => &[(0.0, 1.0, [0.92, 0.92, 0.90], [0.92, 0.92, 0.90])],
        }
    }
}

/// What the picture was made from.
#[derive(Clone, PartialEq)]
struct Looked {
    revision: u64,
    files: [u64; 2],
    playing: bool,
    /// Parts that show how they look in a state.
    state: Option<(String, Vec<u32>)>,
    words: Arc<Book>,
    language: Option<Language>,
}

pub struct Trial {
    ui: Ui,
    paint: Paint,
    seen: Vec<(u32, Seen)>,
    pictures: BTreeMap<String, Arc<gpu::scene::Picture>>,
    fonts: BTreeMap<String, Arc<Vec<u8>>>,
    looked: Option<Looked>,
    /// The mouse and the keys go to the screen, as in a game.
    pub playing: bool,
    /// What a game would have heard, the newest last.
    pub heard: Vec<String>,
    /// Names of the parts by id.
    names: BTreeMap<u32, String>,
    pub device: usize,
    pub backdrop: Backdrop,
    /// What the player reads. None is the source of the texts.
    pub language: Option<Language>,
    /// Pixels of the panel for one of the device. `None` shows all of it.
    zoom: Option<f32>,
    /// From the middle of the panel to the middle of the picture.
    shift: [f32; 2],
    panel: [f32; 2],
    changes: u64,
    pub problem: Option<String>,
    waiting: bool,
}

impl Default for Trial {
    fn default() -> Self {
        Self {
            ui: Ui::default(),
            paint: Paint::default(),
            seen: Vec::new(),
            pictures: BTreeMap::new(),
            fonts: BTreeMap::new(),
            looked: None,
            playing: false,
            heard: Vec::new(),
            names: BTreeMap::new(),
            device: 0,
            backdrop: Backdrop::default(),
            language: None,
            zoom: None,
            shift: [0.0; 2],
            panel: [1.0; 2],
            changes: 0,
            problem: None,
            waiting: false,
        }
    }
}

/// The document that shows.
#[derive(Clone, Copy)]
pub struct Now<'a> {
    pub path: &'a str,
    pub revision: u64,
    pub screen: &'a ScreenDef,
    pub state: Option<(&'a str, &'a [u32])>,
    pub words: &'a Arc<Book>,
}

pub fn folder(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(folder, _)| folder)
}

impl Trial {
    pub fn waiting(&self) -> bool {
        self.waiting
    }

    /// Everything for a [`preview_stage::SheetStage`] to draw.
    pub fn sheet(&self) -> Option<Sheet<'_>> {
        let size = self.panel.map(|side| side as u32);
        (!self.seen.is_empty()).then(|| Sheet {
            paint: &self.paint,
            atlas: self.ui.atlas(),
            pictures: &self.pictures,
            size,
            changes: self.changes,
        })
    }

    /// Pixels of the panel for one unit of the screen.
    pub fn scale(&self) -> f32 {
        self.ui.scale()
    }

    pub fn zoom(&self) -> f32 {
        let [width, height] = self.device().size;
        let [across, down] = self.panel.map(|side| (side - 2.0 * MARGIN).max(16.0));
        self.zoom.unwrap_or((across / width).min(down / height))
    }

    fn device(&self) -> &'static Device {
        DEVICES.get(self.device).unwrap_or(&DEVICES[0])
    }

    /// Shows all of the picture in the middle.
    pub fn fit(&mut self) {
        self.zoom = None;
        self.shift = [0.0; 2];
    }

    pub fn fits(&self) -> bool {
        self.zoom.is_none()
    }

    pub fn pan(&mut self, by: [f32; 2]) {
        // Staying where it is, but no longer following the size of the panel.
        self.zoom = Some(self.zoom());
        for (shift, by) in self.shift.iter_mut().zip(by) {
            *shift += by;
        }
    }

    /// Makes it larger or smaller around a point of the panel.
    pub fn zoom_at(&mut self, steps: f32, at: [f32; 2]) {
        let before = self.zoom();
        let after = (before * 1.2_f32.powf(steps)).clamp(0.05, 8.0);
        for (axis, at) in at.into_iter().enumerate() {
            let from_middle = at - self.panel[axis] / 2.0 - self.shift[axis];
            self.shift[axis] += from_middle * (1.0 - after / before);
        }
        self.zoom = Some(after);
    }

    /// The picture inside the panel: left, top, width and height in pixels.
    pub fn frame(&self) -> [f32; 4] {
        let [width, height] = self.device().size.map(|side| (side * self.zoom()).round());
        let left = (self.panel[0] - width) / 2.0 + self.shift[0];
        let top = (self.panel[1] - height) / 2.0 + self.shift[1];
        [left.round(), top.round(), width, height]
    }

    /// Where the parts are in the panel, from the back to the front.
    pub fn seen(&self) -> &[(u32, Seen)] {
        &self.seen
    }

    pub fn place(&self, id: u32) -> Option<&Seen> {
        self.seen
            .iter()
            .find(|(known, _)| *known == id)
            .map(|(_, seen)| seen)
    }

    /// The front part under a point of the panel.
    pub fn hit(&self, at: [f32; 2]) -> Option<u32> {
        let hit = self.seen.iter().rfind(|(_, seen)| seen.holds(at));
        hit.map(|(id, _)| *id)
    }

    /// Follows the document and lets time pass. `panel` is in pixels.
    pub fn update(
        &mut self,
        ctx: &Context,
        files: &mut Files,
        now: Now<'_>,
        panel: [f32; 2],
        seconds: f32,
    ) {
        self.panel = panel.map(|side| side.round().max(1.0));
        // It may have been taken out of the game.
        self.language = self.language.take().filter(|l| now.words.has(l));
        files.pictures.update();
        files.fonts.update();
        let looked = Looked {
            revision: now.revision,
            files: [files.pictures.version(), files.fonts.version()],
            playing: self.playing,
            state: (now.state).map(|(state, ids)| (state.to_owned(), ids.to_vec())),
            words: now.words.clone(),
            language: self.language.clone(),
        };
        if self.looked.as_ref() != Some(&looked) {
            if self.looked.as_ref().is_some_and(|old| old.playing) != self.playing {
                // What was typed and pulled belongs to the trial.
                self.ui.close_all();
                self.heard.clear();
            }
            self.looked = Some(looked);
            self.build(ctx, files, now);
        }
        let [left, top, width, height] = self.frame();
        self.ui.frame(seconds, [width, height]);
        for event in self.ui.take_events() {
            let (id, when) = (event.handler as u32, event.when);
            let name = self.names.get(&id).cloned().unwrap_or_default();
            self.heard.push(match (when, event.change) {
                (When::Submit, Some(Change::Text(text))) => format!("{name}: entered “{text}”"),
                (_, Some(Change::On(on))) => format!("{name}: {}", if on { "on" } else { "off" }),
                (_, Some(Change::Value(value))) => format!("{name}: {value:.2}"),
                (_, Some(Change::Text(text))) => format!("{name}: “{text}”"),
                (When::Back, None) => "Back".to_owned(),
                _ => format!("{name}: pressed"),
            });
            let old = self.heard.len().saturating_sub(HEARD);
            self.heard.drain(..old);
        }
        let shift = Affine([1.0, 0.0, 0.0, 1.0, left, top]);
        let seen = self.ui.seen(NAME).into_iter().filter_map(|mut seen| {
            seen.place = shift.after(seen.place);
            Some((seen.key.as_ref()?.parse().ok()?, seen))
        });
        self.seen = seen.collect();
        let mut paint = self.ui.paint();
        for quad in &mut paint.quads {
            quad.place = shift.after(quad.place);
        }
        let back = Affine([1.0, 0.0, 0.0, 1.0, -left, -top]);
        for clip in &mut paint.clips {
            clip.back = clip.back.after(back);
        }
        let behind = self.behind([left, top, width, height]);
        paint.quads.splice(0..0, behind);
        if paint != self.paint {
            self.paint = paint;
            self.changes += 1;
            // Something may go on.
            ctx.request_repaint();
        }
    }

    /// What is behind the screen: the panel and the backdrop.
    fn behind(&self, [left, top, width, height]: [f32; 4]) -> Vec<Quad> {
        let plain = |rect: [f32; 4], fill: Fill| Quad {
            place: Affine::NONE,
            rect,
            source: Source::Plain,
            part: [0.0, 0.0, 1.0, 1.0],
            radius: [0.0; 4],
            colors: [fill.from, fill.to],
            along: [0.0, 1.0],
            border: 0.0,
            border_color: [0.0; 4],
            blur: 0.0,
            clip: None,
        };
        let [across, down] = self.panel;
        let solid = |[r, g, b]: [f32; 3]| [r, g, b, 1.0];
        let grey = Fill::plain(solid([0.11, 0.11, 0.12]));
        let mut out = vec![plain([0.0, 0.0, across, down], grey)];
        for &(from, to, above, below) in self.backdrop.bands() {
            let (from, to) = ((from * height).round(), (to * height).round());
            let fill = Fill {
                from: solid(above),
                to: solid(below),
                angle: 90.0,
            };
            out.push(plain([left, top + from, width, to - from], fill));
        }
        out
    }

    /// Makes the screen anew. Parts that are still there go on as they were.
    fn build(&mut self, ctx: &Context, files: &mut Files, now: Now<'_>) {
        self.problem = None;
        self.waiting = false;
        let mut screen = now.screen.clone();
        let base = folder(now.path);
        let mut wanted = BTreeSet::new();
        // Every file is known here by its path in the project.
        let _ = screen.files_mut(&mut |what, file| {
            match resolve_uri(base, file) {
                Some(path) => {
                    file.clone_from(&path);
                    wanted.insert((what, path));
                }
                None => {
                    self.problem = Some(format!("`{file}` points outside the project"));
                    file.clear();
                }
            }
            Ok(())
        });
        let reader = Reader::new(now.words.clone(), self.language.clone());
        for font in now.words.fonts(reader.language()) {
            wanted.insert((FileUse::Font, font.to_owned()));
        }
        self.pictures.clear();
        let mut without = BTreeSet::new();
        for (what, path) in wanted {
            let loaded: Option<Result<(), String>> = match what {
                FileUse::Picture => files.pictures.get(ctx, &path).map(|loaded| {
                    let picture = loaded?;
                    self.ui.add_image(&path, [picture.width, picture.height]);
                    self.pictures.insert(path.clone(), picture);
                    Ok(())
                }),
                FileUse::Font => files.fonts.get(ctx, &path).map(|loaded| {
                    let font = loaded?;
                    let known = self.fonts.get(&path);
                    if known.is_none_or(|known| !Arc::ptr_eq(known, &font)) {
                        self.ui.add_font(&path, font.to_vec())?;
                        self.fonts.insert(path.clone(), font);
                    }
                    Ok(())
                }),
            };
            match loaded {
                Some(Ok(())) => {}
                other => {
                    self.waiting |= other.is_none();
                    if let Some(Err(error)) = other {
                        self.problem = Some(format!("`{path}`: {error}"));
                    }
                    if what == FileUse::Font {
                        without.insert(path);
                    }
                }
            }
        }
        self.ui.set_words(reader);
        // The built-in font is there until the other one is.
        let _ = screen.files_mut(&mut |what, file| {
            if what == FileUse::Font && without.contains(file) {
                file.clear();
            }
            Ok(())
        });
        self.names.clear();
        screen.root.walk_mut(&mut |part| {
            let name = crate::parts::title(part);
            self.names.insert(part.id, name);
            part.name = part.id.to_string();
        });
        let mut node = match screen.node() {
            Ok(node) => node,
            Err(problem) => {
                self.problem = Some(problem);
                return;
            }
        };
        if self.playing {
            listen(&mut node);
        }
        if let Some((state, ids)) = now.state {
            force(&mut node, state, ids);
        }
        let options = match self.playing {
            true => screen.options(),
            false => Options::default(),
        };
        self.ui.show(NAME, node, options);
    }

    /// Something that somebody does while the screen is tried. `at` is a point
    /// of the panel.
    pub fn input(&mut self, input: Input) {
        let [left, top, ..] = self.frame();
        let input = match input {
            Input::Pointer([x, y]) => Input::Pointer([x - left, y - top]),
            other => other,
        };
        self.ui.input(&input);
    }

    /// Whether a text field of the screen has the keyboard.
    pub fn is_typing(&self) -> bool {
        self.ui.is_typing()
    }
}

/// Has every control tell what is done with it.
fn listen(node: &mut Node) {
    let id: Option<u64> = node.key.as_ref().and_then(|key| key.parse().ok());
    let whens: &[When] = match node.kind {
        Kind::Toggle { .. } | Kind::Slider { .. } => &[When::Change],
        Kind::Field { .. } => &[When::Submit],
        // A button is a row that shows when it is pressed.
        Kind::Row if node.states.iter().any(|(s, _)| *s == State::Pressed) => &[When::Press],
        _ => &[],
    };
    if let Some(id) = id {
        node.handlers.extend(whens.iter().map(|when| (*when, id)));
    }
    node.children.iter_mut().for_each(listen);
}

/// Has parts look as they do in a state.
fn force(node: &mut Node, state: &str, ids: &[u32]) {
    let id = node.key.as_ref().and_then(|key| key.parse().ok());
    if id.is_some_and(|id| ids.contains(&id)) {
        let props = match state {
            "enter" => node.enter.clone(),
            "leave" => node.leave.clone(),
            _ => {
                let state = State::ALL.iter().find(|(known, _)| *known == state);
                let props = node
                    .states
                    .iter()
                    .filter(|(s, _)| Some(*s) == state.map(|s| s.1));
                props.flat_map(|(_, props)| props.clone()).collect()
            }
        };
        node.props.extend(props);
    }
    for child in &mut node.children {
        force(child, state, ids);
    }
}
