//! Commands for a project as a whole: what files it has, bringing some in, making models out of
//! simple shapes, and exporting the game.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use std::time::Duration;

use foundation::vec::Vec3;
use game_editor::commands::{in_project, turned};
use game_runtime::world::{Player, Project, export};
use model_import::build::{self, Block};
use project_screen::at_once::{self, Found};
use reflect::command::{Command, Commands, Effect};
use reflect::reflect;
use script_screen::Severity;
use studio_ui::Context;
use studio_ui::controls::toast::ToastKind;

use crate::doing::make_folder;
use crate::heights::{beside, done};
use crate::{LevelScreen, file_name};

impl LevelScreen {
    /// Files were put into the project just now.
    pub(crate) fn files_changed(&mut self) {
        let ctx = self.ctx.clone();
        self.files.rescan(&ctx, self.session.root());
        self.session.files_changed();
    }

    /// Writes the game into a new folder in this one, while the person goes on. This is the answer
    /// to [`crate::Request::ExportTo`].
    pub fn export_to(&mut self, folder: PathBuf) {
        if self.exporting.is_some() {
            return;
        }
        if let Err(why) = self.all_saved() {
            return self.toasts.push(ToastKind::Error, why);
        }
        let level = self.session.path().to_owned();
        let title = "Exporting the game. This can take a few minutes the first time.";
        self.toasts.push(ToastKind::Success, title);
        self.exporting = Some(beside(move || write_game(&level, &folder, None)));
    }

    pub(crate) fn follow_export(&mut self, ctx: &Context) {
        let Some(from) = &self.exporting else {
            return;
        };
        match done(from) {
            None => return ctx.request_repaint_after(Duration::from_millis(200)),
            Some(Ok(made)) => {
                let folder = file_name(Path::new(&made.folder));
                let mut text = format!("The game is in the folder {folder}");
                for note in &made.notes {
                    text += &format!(". {note}");
                }
                self.toasts.push(ToastKind::Success, text);
            }
            Some(Err(why)) => self.toasts.push(ToastKind::Error, why),
        }
        self.exporting = None;
    }

    fn all_saved(&mut self) -> Result<(), String> {
        self.session.finish_saving();
        if self.session.editor.is_dirty() {
            return Err("the level is not saved yet, and only what is saved is exported".into());
        }
        let unsaved = self.unsaved();
        match unsaved.is_empty() {
            true => Ok(()),
            false => Err(format!(
                "not saved yet, so not exported: {}",
                unsaved.join(", ")
            )),
        }
    }
}

/// A game that is being written.
pub(crate) type Exporting = Receiver<Result<Exported, String>>;

/// What is outside of the project, and may be read or written by commands. Whoever starts the
/// program says it, so no script can reach further.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Outside {
    /// Folders to bring files in from.
    pub from: Vec<PathBuf>,
    /// The folder that exported games go to.
    pub to: Option<PathBuf>,
}

/// Files that one answer lists.
const MOST: u64 = 200;
/// Files of a folder outside that are looked at.
const MOST_OUTSIDE: usize = 100_000;
const DEEP: usize = 32;
/// Corners of a round thing.
const SIDES: u64 = 24;
const MOST_SIDES: f64 = build::MOST_POINTS as f64;

reflect! {
    #[reflect(version = 1)]
    pub struct Find {
        #[reflect(help = "Words of the name or the folder, and what the search of the Files panel \
                          knows, such as `kind:model`, `ext:wav` or `triangles<5000`. Without it, \
                          all files.")]
        words: Option<String>,
        #[reflect(default = false, help = "Looks into the folders that files can be brought in \
                                           from instead. There only words count.")]
        outside: bool,
        #[reflect(default = MOST, min = 1.0, max = 5000.0)]
        most: u64
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct FileNow {
        path: String,
        kind: String,
        bytes: u64,
        #[reflect(help = "What is in it, such as how many triangles.")]
        about: String
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct FilesFound {
        files: Vec<FileNow>,
        #[reflect(help = "How many there are, listed or not.")]
        all: u64
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct BringIn {
        #[reflect(help = "Files and folders as `file.find` with `outside` names them. What they \
                          need comes along.")]
        files: Vec<String>,
        #[reflect(help = "A folder of the project, which is made if it is not there. Without it, \
                          the project folder.")]
        into: Option<String>
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct BroughtIn {
        #[reflect(help = "The new files in the project.")]
        files: Vec<String>,
        #[reflect(help = "What is different from the files that came.")]
        notes: Vec<String>
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Delete {
        #[reflect(help = "Files and whole folders of the project.")]
        paths: Vec<String>
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Deleted {
        #[reflect(help = "How many files that were.")]
        files: u64
    }
}

reflect! {
    pub enum Form { Box, Cylinder, Outline, Body }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Opening {
        #[reflect(unit = "m", help = "The middle of its lower edge. In a box it is counted from \
                                      the middle of the lower edge, so a door is at 0, 0.")]
        at: [f64; 2],
        #[reflect(unit = "m", help = "Width and height.")]
        size: [f64; 2],
        #[reflect(default = false, help = "Its upper edge is half a circle.")]
        arch: bool
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Section {
        #[reflect(unit = "m", help = "Where it is along Z.")]
        at: f64,
        #[reflect(unit = "m", help = "Places around it, X to the right and Y up, as many as in the \
                                      others and in the same order. At an end all can be on a line \
                                      or a point.")]
        outline: Vec<[f64; 2]>
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Part {
        #[reflect(default = Form::Box, help = "A cylinder stands along Y. An outline is seen from \
                                               the front, against Z, and is as thick as it says. A body \
                                               goes through its `sections`, such as the hull of a boat.")]
        form: Form,
        #[reflect(unit = "m", usual = [1.0, 1.0, 1.0], help = "Along X, Y and Z. An outline takes \
                                                               only the last.")]
        size: Option<[f64; 3]>,
        #[reflect(unit = "m", help = "Of an outline: places around it, X to the right and Y up.")]
        outline: Option<Vec<[f64; 2]>>,
        #[reflect(help = "Of a body: how it is cut at two places or more, from low to high Z. It is \
                          smooth where it bends little.")]
        sections: Option<Vec<Section>>,
        #[reflect(unit = "m", help = "Where its middle is in the model.")]
        at: Option<[f64; 3]>,
        #[reflect(unit = "degrees", help = "Degrees around x, then y, then z.")]
        turn: Option<[f64; 3]>,
        #[reflect(default = 1.0, min = 0.0, max = 16.0, help = "How large its top is, as a part \
                              of its foot: 0 is a point. For an outline, the front and the back.")]
        narrow: f64,
        #[reflect(unit = "m", default = 0.0, min = 0.0, max = 10.0, help = "Takes the sharp edges \
                              off. Ready-made materials are worn there.")]
        bevel: f64,
        #[reflect(default = SIDES, min = 3.0, max = MOST_SIDES, help = "Of a cylinder. It looks \
                                                                      smooth with 9 or more.")]
        sides: u64,
        #[reflect(help = "Doors, windows and other holes from the front to the back of a box or \
                          an outline.")]
        openings: Option<Vec<Opening>>,
        #[reflect(default = "main".to_owned(), help = "What its surface is called. A level puts \
                              materials `on` that name.")]
        look: String
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Surface {
        #[reflect(help = "As `look` of the parts says it.")]
        name: String,
        #[reflect(default = [0.6, 0.6, 0.6], min = 0.0, max = 1.0, help = "As linear red, green, blue.")]
        color: [f64; 3],
        #[reflect(default = 0.8, min = 0.0, max = 1.0)]
        roughness: f64,
        #[reflect(default = 0.0, min = 0.0, max = 1.0)]
        metal: f64,
        #[reflect(default = [0.0, 0.0, 0.0], min = 0.0, max = 10000.0, help = "Light that comes \
                              out of it, as linear red, green, blue.")]
        glow: [f64; 3],
        #[reflect(default = 0.0, min = 0.0, max = 1.0, help = "How much one sees through it: 0.8 \
                              for a window.")]
        clear: f64
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Make {
        #[reflect(help = "In the project, such as `models/house.glb`.")]
        path: String,
        parts: Vec<Part>,
        #[reflect(help = "How surfaces look by themselves. Those that wear a ready-made material \
                          in the level are not named here: their edges are painted for it.")]
        looks: Option<Vec<Surface>>,
        #[reflect(default = false, help = "Takes the place of a model that is there. All that \
                              have it change.")]
        replace: bool
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct MadeModel {
        path: String,
        #[reflect(unit = "m", help = "The lowest place of it along each axis.")]
        low: [f64; 3],
        #[reflect(unit = "m", help = "The highest.")]
        high: [f64; 3],
        triangles: u64
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Export {
        #[reflect(help = "What the game and its folder are called: letters, digits, `_` and `-`. Without it, \
                          as the project.")]
        name: Option<String>
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Exported {
        folder: String,
        files: u64,
        bytes: u64,
        #[reflect(help = "What players should know, or why something is missing.")]
        notes: Vec<String>
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct CheckScripts {
        #[reflect(help = "Only this script. What others get from it is checked with it.")]
        path: Option<String>
    }
}

reflect! {
    pub enum ScriptWeight { Error, Warning }
}

reflect! {
    #[reflect(version = 1)]
    pub struct ScriptProblem {
        path: String,
        line: u64,
        column: u64,
        #[reflect(help = "A script with an error does not do what its writer meant.")]
        weight: ScriptWeight,
        text: String
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct ScriptsChecked {
        #[reflect(help = "How many scripts were checked.")]
        scripts: u64,
        problems: Vec<ScriptProblem>
    }
}

pub(crate) fn add(all: &mut Commands<LevelScreen>) {
    use Effect::{Files, Looks};
    let help = "Checks all scripts of the project without running them for names that do \
                not exist and types that do not fit: those of the game and those in `tools/`.";
    all.add(Command::new(
        "script.check",
        "Check Scripts",
        help,
        Looks,
        check_scripts,
    ));
    let help = "Lists files of the project, whether the level has them or not, or those outside \
                that can be brought in.";
    all.add(Command::new("file.find", "Find Files", help, Looks, find));
    let help = "Brings files and folders into the project from the folders that this program was \
                started for with `--from`. Models of other programs become GLB files.";
    let title = "Bring In Files";
    all.add(Command::new("file.bring_in", title, help, Files, bring_in));
    let help = "Deletes files of the project that no other file and no open level needs. The Files \
                panel can bring them back under Deleted Files.";
    all.add(Command::new(
        "file.delete",
        "Delete Files",
        help,
        Files,
        delete,
    ));
    let help = "Makes a model out of simple shapes: a wall with a door, a roof, a post, stairs. \
                Undoing a script leaves it there.";
    all.add(Command::new("model.make", "Make Model", help, Files, make));
    let help = "Writes the game with all of its levels, as they are saved, into a new folder that \
                needs nothing else to be played. It goes where `--to` said when this program was \
                started.";
    let title = "Export Game";
    all.add(Command::new("game.export", title, help, Files, export_game));
}

fn find(screen: &mut LevelScreen, what: Find) -> Result<FilesFound, String> {
    let words = what.words.unwrap_or_default();
    let found = match what.outside {
        false => at_once::find(screen.session.root(), &words)?,
        true => {
            let from = &screen.outside.from;
            if from.is_empty() {
                return Err(NOT_OUTSIDE.to_owned());
            }
            let words: Vec<String> = words.split_whitespace().map(str::to_lowercase).collect();
            let mut found = Vec::new();
            for folder in from {
                look_into(folder, &name_of(folder), &words, 0, &mut found)?;
            }
            found.sort_by(|a, b| a.path.cmp(&b.path));
            found
        }
    };
    let all = found.len() as u64;
    let files = found
        .into_iter()
        .take(what.most as usize)
        .map(|file| FileNow {
            path: file.path,
            kind: file.kind.to_lowercase().replace(' ', "_"),
            bytes: file.bytes,
            about: file.about,
        });
    Ok(FilesFound {
        files: files.collect(),
        all,
    })
}

fn check_scripts(screen: &mut LevelScreen, what: CheckScripts) -> Result<ScriptsChecked, String> {
    let root = screen.session.root().to_owned();
    let paths: Vec<String> = at_once::find(&root, "ext:luau")?
        .into_iter()
        .map(|file| file.path)
        .collect();
    let open = screen.beside.scripts().into_iter();
    let open: BTreeMap<String, String> = open
        .map(|(path, script)| (path, script.text().to_owned()))
        .collect();
    if let Some(only) = &what.path
        && !paths.contains(only)
        && !open.contains_key(only)
    {
        return Err(format!("there is no script {only}"));
    }
    let tools = || game_editor::commands::definitions(crate::doing::table());
    let all = script_screen::check_all(&root, &paths, &open, tools)?;
    let mut answer = ScriptsChecked {
        scripts: 0,
        problems: Vec::new(),
    };
    for (path, problems) in all {
        if what.path.as_ref().is_some_and(|only| *only != path) {
            continue;
        }
        answer.scripts += 1;
        for problem in problems {
            let at = problem.range.start;
            answer.problems.push(ScriptProblem {
                path: path.clone(),
                line: at.line as u64 + 1,
                column: at.column as u64 + 1,
                weight: match problem.severity {
                    _ if script_screen::is_error(&problem) => ScriptWeight::Error,
                    Severity::Unused => continue,
                    _ => ScriptWeight::Warning,
                },
                text: problem.text,
            });
        }
    }
    Ok(answer)
}

const NOT_OUTSIDE: &str = "nothing outside of the project can be reached. Whoever starts this \
                           program can name folders for that with `--from FOLDER`";

/// What the first part of a path outside is called.
fn name_of(folder: &Path) -> String {
    let name = folder.file_name().unwrap_or(folder.as_os_str());
    name.to_string_lossy().into_owned()
}

fn look_into(
    folder: &Path,
    shown: &str,
    words: &[String],
    deep: usize,
    found: &mut Vec<Found>,
) -> Result<(), String> {
    if deep > DEEP {
        return Ok(());
    }
    let problem = |error: std::io::Error| format!("{shown}: {error}");
    for item in folder.read_dir().map_err(problem)? {
        let item = item.map_err(problem)?;
        let name = item.file_name().to_string_lossy().into_owned();
        // A link could lead anywhere.
        let kind = item.file_type().map_err(problem)?;
        if name.starts_with('.') || kind.is_symlink() {
            continue;
        }
        let path = format!("{shown}/{name}");
        if kind.is_dir() {
            look_into(&item.path(), &path, words, deep + 1, found)?;
        } else {
            let small = path.to_lowercase();
            if words.iter().all(|word| small.contains(word.as_str())) {
                if found.len() >= MOST_OUTSIDE {
                    return Err(format!("there are more than {MOST_OUTSIDE} files"));
                }
                let bytes = item.metadata().map_err(problem)?.len();
                found.push(Found::new(path, bytes));
            }
        }
    }
    Ok(())
}

/// Where a file outside is, by the name of its folder and the way from there.
fn outside(from: &[PathBuf], path: &str) -> Result<PathBuf, String> {
    let (first, rest) = path.split_once('/').unwrap_or((path, ""));
    let folder = from.iter().find(|folder| name_of(folder) == first);
    let folder = folder.ok_or_else(|| {
        let names: Vec<String> = from.iter().map(|folder| name_of(folder)).collect();
        match names.is_empty() {
            true => NOT_OUTSIDE.to_owned(),
            false => format!("`{path}` should begin with one of {}", names.join(", ")),
        }
    })?;
    let problem = |error: std::io::Error| format!("{path}: {error}");
    // With links followed it has to be in there still.
    let whole = folder.join(rest).canonicalize().map_err(problem)?;
    if !whole.starts_with(folder.canonicalize().map_err(problem)?) {
        return Err(format!("`{path}` leads out of the folder"));
    }
    Ok(whole)
}

fn bring_in(screen: &mut LevelScreen, what: BringIn) -> Result<BroughtIn, String> {
    if what.files.is_empty() {
        return Err("`files` names nothing".to_owned());
    }
    let from = &screen.outside.from;
    let paths = what.files.iter().map(|path| outside(from, path));
    let paths: Vec<PathBuf> = paths.collect::<Result<_, _>>()?;
    let into = what.into.unwrap_or_default();
    if !into.is_empty() {
        in_project(&screen.session, &into)?;
    }
    let done = at_once::bring_in(screen.session.root(), &paths, &into)?;
    for path in &done.files {
        (screen.beside).writes(path, screen.session.root().join(path), None);
    }
    screen.files_changed();
    Ok(BroughtIn {
        files: done.files,
        notes: done.notes,
    })
}

fn delete(screen: &mut LevelScreen, what: Delete) -> Result<Deleted, String> {
    for path in &what.paths {
        in_project(&screen.session, path)?;
    }
    let open = screen.open_files();
    let files = at_once::delete(screen.session.root(), &what.paths, &open)?;
    screen.files_changed();
    Ok(Deleted { files })
}

/// `values` as they are written, but as the numbers that shapes have.
fn small<const N: usize>(values: [f64; N]) -> [f32; N] {
    values.map(|value| value as f32)
}

/// Places around an opening. It begins and ends at its lower edge, from the left to the right over
/// its top.
fn over(opening: &Opening) -> Result<Vec<[f32; 2]>, String> {
    let ([x, y], [wide, high]) = (small(opening.at), small(opening.size));
    if !(wide > 0.0 && high > 0.0) {
        return Err("an opening needs a width and a height".to_owned());
    }
    let half = wide * 0.5;
    if !opening.arch {
        return Ok(vec![
            [x - half, y],
            [x - half, y + high],
            [x + half, y + high],
            [x + half, y],
        ]);
    }
    if high < half {
        return Err("an arch is at least half as high as it is wide".to_owned());
    }
    let mut points = vec![[x - half, y]];
    let foot = y + high - half;
    let round = 12;
    points.extend((0..=round).map(|step| {
        let turn = std::f32::consts::PI * (1.0 - step as f32 / round as f32);
        [x + turn.cos() * half, foot + turn.sin() * half]
    }));
    points.push([x + half, y]);
    Ok(points)
}

/// Opens the outline of a wall where a door stands on its lower edge. What is somewhere else is a hole,
/// which comes back.
fn cut(
    outline: &mut Vec<[f32; 2]>,
    mut door: Vec<[f32; 2]>,
) -> Result<Option<Vec<[f32; 2]>>, String> {
    let ([left, foot], [right, _]) = (door[0], door[door.len() - 1]);
    let level = |point: [f32; 2]| (point[1] - foot).abs() < 1e-4;
    let edges = |at: usize| [outline[at], outline[(at + 1) % outline.len()]];
    let below: Vec<usize> = (0..outline.len())
        .filter(|&at| edges(at).into_iter().all(level))
        .collect();
    if below.is_empty() {
        return Ok(Some(door));
    }
    let around = |at: &usize| {
        let [a, b] = edges(*at).map(|point| point[0]);
        a.min(b) < left && right < a.max(b)
    };
    let at = below.into_iter().find(around);
    let at = at.ok_or("a door reaches over the edge or into another one")?;
    if !door[1..door.len() - 1]
        .iter()
        .all(|point| is_inside(outline, *point))
    {
        return Err("a door is as high as the wall".to_owned());
    }
    if edges(at)[0][0] > left {
        door.reverse();
    }
    outline.splice(at + 1..at + 1, door);
    Ok(None)
}

fn is_inside(outline: &[[f32; 2]], [x, y]: [f32; 2]) -> bool {
    let next = outline.iter().cycle().skip(1);
    let crossed = outline.iter().zip(next).filter(|([ax, ay], [bx, by])| {
        (*ay > y) != (*by > y) && x < ax + (y - ay) / (by - ay) * (bx - ax)
    });
    crossed.count() % 2 == 1
}

fn block(part: &Part, look: usize) -> Result<Block, String> {
    let size = small(part.size.unwrap_or([1.0; 3]));
    if size.iter().any(|side| !(*side > 0.0 && *side < 1e4)) {
        return Err("`size` should be above 0 and below 10 km".to_owned());
    }
    let [wide, high, deep] = size;
    let openings = part.openings.as_deref().unwrap_or_default();
    let narrow = part.narrow as f32;
    let turn = turned(part.turn.unwrap_or_default());
    // Those that get smaller towards their top grow along Y instead of Z.
    let (up, back) = (Vec3::new(0.0, 0.0, -1.0), Vec3::new(0.0, 1.0, 0.0));
    let upright = [Vec3::new(1.0, 0.0, 0.0), up, back];
    let straight = [Vec3::X, Vec3::Y, Vec3::Z];
    let (mut outline, mut holes) = (Vec::new(), Vec::new());
    let mut sections = Vec::new();
    if part.sections.is_some() && !matches!(part.form, Form::Body) {
        return Err("only the form `body` has `sections`".to_owned());
    }
    let (axes, deep) = match part.form {
        Form::Outline => {
            let points = part.outline.as_ref().ok_or("`outline` is missing")?;
            outline.extend(points.iter().map(|point| small(*point)));
            for opening in openings {
                holes.extend(cut(&mut outline, over(opening)?)?);
            }
            (straight, deep)
        }
        Form::Body => {
            if part.outline.is_some() || !openings.is_empty() || narrow != 1.0 || part.bevel > 0.0 {
                return Err("a body has nothing but its `sections`".to_owned());
            }
            let all = part.sections.as_ref().ok_or("`sections` is missing")?;
            if all.len() < 2 {
                return Err("a body needs two sections or more".to_owned());
            }
            sections.extend(all.iter().map(|section| {
                let points = section.outline.iter().map(|point| small(*point));
                (section.at as f32, points.collect())
            }));
            (straight, deep)
        }
        _ if part.outline.is_some() => {
            return Err("only the form `outline` has an `outline`".to_owned());
        }
        Form::Box if narrow == 1.0 => {
            let (right, foot) = (wide * 0.5, -high * 0.5);
            outline.extend([
                [-right, foot],
                [right, foot],
                [right, -foot],
                [-right, -foot],
            ]);
            for opening in openings {
                let around = over(opening)?;
                let lifted = around.iter().map(|[x, y]| [*x, y + foot]).collect();
                holes.extend(cut(&mut outline, lifted)?);
            }
            (straight, deep)
        }
        Form::Box | Form::Cylinder if !openings.is_empty() => {
            return Err(
                "only a box whose top is as large as its foot, and an outline, have \
                        `openings`"
                    .to_owned(),
            );
        }
        Form::Box => {
            let (x, z) = (wide * 0.5, deep * 0.5);
            outline.extend([[-x, -z], [x, -z], [x, z], [-x, z]]);
            (upright, high)
        }
        Form::Cylinder => {
            let step = std::f32::consts::TAU / part.sides as f32;
            // Those with few sides are as wide as it says from side to side, not from edge to edge.
            // With four of them the sides look along the axes.
            let far = 0.5
                / if part.sides < 9 {
                    (step * 0.5).cos()
                } else {
                    1.0
                };
            outline.extend((0..part.sides).map(|side| {
                let turn = (side as f32 + 0.5) * step;
                [turn.cos() * wide * far, turn.sin() * deep * far]
            }));
            (upright, high)
        }
    };
    let [x, y, z] = axes.map(|axis| turn.rotate_vec(axis).to_array());
    Ok(Block {
        outline,
        holes,
        sections,
        deep,
        narrow,
        bevel: part.bevel as f32,
        round: matches!(part.form, Form::Cylinder) && part.sides >= 9,
        look,
        place: [x, y, z, small(part.at.unwrap_or_default())],
    })
}

fn make(screen: &mut LevelScreen, what: Make) -> Result<MadeModel, String> {
    let mut path = what.path.trim().to_owned();
    if !path.to_lowercase().ends_with(".glb") {
        path += ".glb";
    }
    let file = in_project(&screen.session, &path)?;
    if !what.replace && file.symlink_metadata().is_ok() {
        return Err(format!("`{path}` is there already"));
    }
    let own = what.looks.unwrap_or_default();
    let mut looks: Vec<build::Look> = Vec::new();
    for look in own {
        if looks.iter().any(|known| known.name == look.name) {
            return Err(format!("`looks` has `{}` twice", look.name));
        }
        looks.push(build::Look {
            name: look.name,
            color: Some(small(look.color)),
            roughness: look.roughness as f32,
            metal: look.metal as f32,
            glow: small(look.glow),
            clear: look.clear as f32,
        });
    }
    let mut blocks = Vec::with_capacity(what.parts.len());
    for (number, part) in what.parts.iter().enumerate() {
        let known = looks.iter().position(|look| look.name == part.look);
        let look = known.unwrap_or_else(|| {
            looks.push(build::Look {
                name: part.look.clone(),
                color: None,
                roughness: 0.9,
                metal: 0.0,
                glow: [0.0; 3],
                clear: 0.0,
            });
            looks.len() - 1
        });
        let made = block(part, look).map_err(|why| format!("part {}: {why}", number + 1))?;
        blocks.push(made);
    }
    let name = path.rsplit('/').next().unwrap_or(&path);
    let made = build::build(name.trim_end_matches(".glb"), &looks, &blocks)?;
    make_folder(&screen.session, &path)?;
    // A model that is read just now is the old one or the new one, never a part of it.
    let before = std::fs::read(&file).ok();
    screen.beside.writes(&path, file.clone(), before);
    studio_ui::document::write(&file, &made.glb)?;
    screen.files_changed();
    Ok(MadeModel {
        path,
        low: made.low.map(rounded),
        high: made.high.map(rounded),
        triangles: made.triangles as u64,
    })
}

/// To a tenth of a millimetre.
fn rounded(value: f32) -> f64 {
    (f64::from(value) * 1e4).round() / 1e4
}

fn export_game(screen: &mut LevelScreen, what: Export) -> Result<Exported, String> {
    let to = screen.outside.to.clone().ok_or(
        "there is no place for it. Whoever starts this program can name a folder with \
         `--to FOLDER`",
    )?;
    screen.all_saved()?;
    write_game(screen.session.path(), &to, what.name.as_deref())
}

/// Writes the game that a level belongs to into a new folder in `to`.
pub(crate) fn write_game(level: &Path, to: &Path, name: Option<&str>) -> Result<Exported, String> {
    let project = Project::open(level)?;
    let name = name.map_or_else(|| project.name(), str::to_owned);
    let mut player = Player::current()?;
    // Games are played by a program of their own, which lies beside this one.
    let program = format!("broadsword-game{}", std::env::consts::EXE_SUFFIX);
    player.program.set_file_name(program);
    if !player.program.is_file() {
        let program = player.program.display();
        return Err(format!(
            "the program that plays games is missing: {program}"
        ));
    }
    let folder = to.join(&name);
    let package = export(&project, &folder, &name, &player)?;
    let (mut files, mut bytes) = (0, 0);
    for path in package.paths() {
        files += 1;
        bytes += folder.join(path).metadata().map_or(0, |about| about.len());
    }
    let notes = package.lacks_pictures.map(|why| {
        format!("It has no compressed pictures, so it takes longer to start at first: {why}")
    });
    Ok(Exported {
        folder: folder.display().to_string(),
        files,
        bytes,
        notes: notes.into_iter().collect(),
    })
}
