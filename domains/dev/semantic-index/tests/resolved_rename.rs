//! rust-analyzer backed workspace rename on a trusted, dependency-free,
//! two-crate Cargo workspace full of same-named traps. Needs a working
//! `rust-analyzer` for the selected toolchain; without one these tests fail.

use std::{
    cell::{Cell, RefCell},
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, Instant},
};

use semantic_index::{PlanError, PlanObserver, RenameVerification, RustWorkspaceIndex};

const LIB: &str = "crates/geometry/src/lib.rs";
const SHAPES: &str = "crates/geometry/src/shapes.rs";
const TEXT: &str = "crates/geometry/src/text.rs";
const MAIN: &str = "crates/app/src/main.rs";
const IT: &str = "crates/app/tests/it.rs";

/// `(marker, spelling before, spelling after)`. A `@{marker}` in a template is
/// an occurrence the rename of that marker must change. Every other byte must
/// stay as written.
const RENAMES: [(&str, &str, &str); 4] = [
    ("draw", "draw", "render"),
    ("area", "area", "surface"),
    ("grow", "grow", "enlarge"),
    ("match", "r#match", "pick"),
];

const ROOT_MANIFEST: &str = "[workspace]\nmembers = [\"crates/*\"]\nresolver = \"2\"\n";
const GEOMETRY_MANIFEST: &str = "[package]\nname = \"geometry\"\nversion = \"0.1.0\"\n\
edition = \"2021\"\n\n[features]\nextra = []\n";
const APP_MANIFEST: &str = "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
[dependencies]\ngeometry = { path = \"../geometry\" }\n";

const TEMPLATES: [(&str, &str); 5] = [
    (
        LIB,
        r#"//! Shapes. draw, area, grow and match in comments stay.
pub mod shapes;
pub mod text;

pub use shapes::@{draw};
pub use shapes::@{draw} as paint;
pub use shapes::{Circle, Room, Square};

pub trait Area {
    fn @{area}(&self) -> u32;

    fn twice_area(&self) -> u32 {
        self.@{area}() * 2
    }
}

pub fn total<T: Area>(items: &[T]) -> u32 {
    items.iter().map(Area::@{area}).sum()
}

pub fn @{match}() -> &'static str {
    "match draw area grow"
}

pub fn local_shadow() -> u8 {
    let draw = 3;
    let area = |draw: u8| draw + 1;
    area(draw)
}

pub struct Pen {
    pub draw: u8,
}

impl Pen {
    pub fn draw(&self) -> u8 {
        self.draw
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn reexports_and_shadows() {
        assert_eq!(super::@{draw}(), super::paint());
        assert_eq!(super::local_shadow(), 4);
    }
}
"#,
    ),
    (
        SHAPES,
        "use crate::Area;\r\n\
\r\n\
/// Not text::draw.\r\n\
pub fn @{draw}() -> u8 {\r\n\
    7\r\n\
}\r\n\
\r\n\
pub struct Circle(pub u32);\r\n\
pub struct Square(pub u32);\r\n\
pub struct Room {\r\n\
    pub area: u32,\r\n\
}\r\n\
\r\n\
impl Area for Circle {\r\n\
    fn @{area}(&self) -> u32 {\r\n\
        3 * self.0 * self.0\r\n\
    }\r\n\
}\r\n\
\r\n\
impl Area for Square {\r\n\
    fn @{area}(&self) -> u32 {\r\n\
        self.0 * self.0\r\n\
    }\r\n\
}\r\n\
\r\n\
impl Room {\r\n\
    pub fn area(&self) -> u32 {\r\n\
        self.area\r\n\
    }\r\n\
}\r\n\
\r\n\
impl Circle {\r\n\
    pub fn @{grow}(&mut self) {\r\n\
        self.0 += 1;\r\n\
    }\r\n\
}\r\n\
\r\n\
impl Square {\r\n\
    pub fn grow(&mut self) {\r\n\
        self.0 += 2;\r\n\
    }\r\n\
}\r\n",
    ),
    (
        TEXT,
        r#"pub fn draw() -> &'static str {
    "draw"
}

pub fn twice() -> String {
    draw().repeat(2)
}
"#,
    ),
    (
        MAIN,
        r#"use geometry::{Area, Circle, Room, Square, @{draw}};

mod hud {
    pub fn draw() -> u8 {
        1
    }
}

macro_rules! seven {
    ($value:expr) => {
        assert_eq!($value, 7)
    };
}

fn main() {
    // draw, area, grow and match in a comment stay.
    let mut circle = Circle(1);
    let mut square = Square(1);
    circle.@{grow}();
    square.grow();
    let room = Room { area: 4 };
    assert_eq!(room.area(), room.area);
    assert_eq!(circle.@{area}(), 12);
    assert_eq!(Area::@{area}(&square), 9);
    assert_eq!(geometry::total(&[Circle(2)]), 12);
    assert_eq!(@{draw}(), 7);
    seven!(@{draw}());
    let all = vec![geometry::@{draw}(), geometry::paint(), geometry::shapes::@{draw}()];
    assert_eq!(all, [7, 7, 7]);
    assert_eq!(hud::draw() + geometry::local_shadow(), 5);
    let draw = geometry::Pen { draw: 9 };
    assert_eq!(draw.draw(), draw.draw);
    assert_eq!(geometry::text::twice(), "drawdraw");
    println!("draw {} {}", geometry::@{match}(), square.@{area}());
}
"#,
    ),
    (
        IT,
        r#"use geometry::{Area, Circle};

#[test]
fn renamed_items_work() {
    let draw = 5;
    assert_eq!(geometry::@{draw}() - draw + 5, 7);
    assert_eq!(Circle(2).@{area}(), 12);
    assert_eq!(Circle(2).twice_area(), 24);
    assert_eq!(geometry::text::draw(), "draw");
    assert_eq!(geometry::@{match}(), "match draw area grow");
}
"#,
    ),
];

/// The template with the first `done` renames applied.
fn render(template: &str, done: usize) -> String {
    RENAMES
        .iter()
        .enumerate()
        .fold(template.to_string(), |out, (i, (marker, before, after))| {
            out.replace(
                &format!("@{{{marker}}}"),
                if i < done { after } else { before },
            )
        })
}

struct Workspace(PathBuf);

impl Workspace {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!(
            "resolved-rename-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let ws = Self(root);
        ws.write("Cargo.toml", ROOT_MANIFEST);
        ws.write("crates/geometry/Cargo.toml", GEOMETRY_MANIFEST);
        ws.write("crates/app/Cargo.toml", APP_MANIFEST);
        for (file, template) in TEMPLATES {
            ws.write(file, &render(template, 0));
        }
        ws
    }

    fn write(&self, file: &str, text: &str) {
        let path = self.0.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn index(&self) -> RustWorkspaceIndex {
        RustWorkspaceIndex::load(&self.0).unwrap()
    }

    fn assert_sources(&self, done: usize) {
        for (file, template) in TEMPLATES {
            assert_eq!(
                fs::read(self.0.join(file)).unwrap(),
                render(template, done).as_bytes(),
                "{file} after {done} renames"
            );
        }
    }

    fn cargo(&self, args: &[&str]) -> String {
        let out = RustWorkspaceIndex::cargo(&self.0, args, &self.0.join("target"), None)
            .expect("launch Cargo");
        let log = format!(
            "{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(out.status.success(), "cargo {args:?} failed\n{log}");
        log
    }

    fn check_and_test(&self) {
        self.cargo(&["check", "--offline", "--workspace", "--all-targets", "-j2"]);
        let log = self.cargo(&["test", "--offline", "--workspace", "-j2"]);
        for test in ["reexports_and_shadows ... ok", "renamed_items_work ... ok"] {
            assert!(log.contains(test), "{log}");
        }
        self.cargo(&["run", "--offline", "-p", "app", "-j2"]);
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn offset(index: &RustWorkspaceIndex, file: &str, needle: &str, within: usize) -> usize {
    index
        .source(file)
        .unwrap()
        .find(needle)
        .unwrap_or_else(|| panic!("{needle:?} not in {file}"))
        + within
}

#[test]
fn resolved_renames_change_only_the_named_item_and_the_workspace_still_passes() {
    let ws = Workspace::new();
    ws.check_and_test();

    // Where each rename is asked for: a use, away from the definition.
    let cursors = [
        (MAIN, "geometry::shapes::draw", "geometry::shapes::".len()),
        (MAIN, "circle.area()", "circle.".len()),
        (MAIN, "circle.grow()", "circle.".len()),
        (IT, "geometry::r#match", "geometry::".len()),
    ];
    for (i, (file, needle, within)) in cursors.into_iter().enumerate() {
        let (marker, _, new_name) = RENAMES[i];
        let index = ws.index();
        let plan = index
            .plan_rename(file, offset(&index, file, needle, within), new_name)
            .unwrap_or_else(|e| panic!("{marker}: {e}"));
        assert_eq!(plan.verification(), RenameVerification::Analyzer);
        ws.assert_sources(i);

        let preview = plan.preview(&index).unwrap();
        let expected: Vec<_> = TEMPLATES
            .iter()
            .filter(|(_, t)| t.contains(&format!("@{{{marker}}}")))
            .map(|(file, _)| file.to_string())
            .collect();
        let mut planned: Vec<_> = preview.keys().cloned().collect();
        planned.sort();
        let mut sorted = expected.clone();
        sorted.sort();
        assert_eq!(planned, sorted, "{marker}");
        for (file, template) in TEMPLATES {
            if let Some(text) = preview.get(file) {
                assert_eq!(text, &render(template, i + 1), "{marker}: {file}");
            }
        }
        assert_eq!(plan.apply(&ws.0).unwrap(), planned);
        ws.assert_sources(i + 1);
    }
    ws.check_and_test();
}

fn refused(ws: &Workspace, file: &str, needle: &str, within: usize) -> String {
    let index = ws.index();
    let before: Vec<_> = index
        .files()
        .map(|(f, t)| (f.to_string(), t.to_string()))
        .collect();
    let error = index
        .plan_rename(file, offset(&index, file, needle, within), "replacement")
        .expect_err(needle);
    for (file, text) in before {
        assert_eq!(
            fs::read_to_string(ws.0.join(&file)).unwrap(),
            text,
            "{file}"
        );
    }
    match error {
        PlanError::Refused(why) => why,
        other => panic!("rust-analyzer did not check {needle}: {other}"),
    }
}

/// Acts when the plan first reports a stage containing `at`.
struct At<F: Fn()> {
    at: &'static str,
    action: F,
    cancel: bool,
    seen: Cell<bool>,
    fractions: RefCell<Vec<f32>>,
}

impl<F: Fn()> At<F> {
    fn new(at: &'static str, cancel: bool, action: F) -> Self {
        Self {
            at,
            action,
            cancel,
            seen: Cell::new(false),
            fractions: RefCell::new(Vec::new()),
        }
    }
}

impl<F: Fn()> PlanObserver for At<F> {
    fn cancelled(&self) -> bool {
        self.cancel && self.seen.get()
    }

    fn progress(&self, fraction: f32, stage: &str) {
        self.fractions.borrow_mut().push(fraction);
        if !self.seen.get() && stage.contains(self.at) {
            self.seen.set(true);
            (self.action)();
        }
    }
}

#[test]
fn a_plan_reports_progress_can_be_cancelled_and_refuses_files_changed_meanwhile() {
    let ws = Workspace::new();
    let index = ws.index();
    let at = offset(&index, SHAPES, "pub fn draw() -> u8", "pub fn ".len());

    // Cancelled while the analyzer loads: it stops without waiting it out.
    let cancel = At::new("loading", true, || {});
    let started = Instant::now();
    let error = index
        .plan_rename_observed(SHAPES, at, "render", &cancel)
        .unwrap_err();
    assert_eq!(error, PlanError::Cancelled);
    assert!(started.elapsed() < Duration::from_secs(5), "{started:?}");
    ws.assert_sources(0);

    // Every stage runs in order and the plan is still good afterwards.
    let steady = At::new("never", false, || {});
    let plan = index
        .plan_rename_observed(SHAPES, at, "render", &steady)
        .unwrap();
    let fractions = steady.fractions.borrow();
    assert!(fractions.len() > 5, "{fractions:?}");
    assert!(fractions.windows(2).all(|w| w[0] <= w[1]), "{fractions:?}");
    plan.check_unchanged(&ws.0).unwrap();

    // A source edited while the plan runs refuses it.
    let text = ws.0.join(TEXT);
    let edited = format!("{}// edited meanwhile\n", render(TEMPLATES[2].1, 0));
    let meddle = At::new("finding edits", false, || {
        fs::write(&text, &edited).unwrap();
    });
    let error = index
        .plan_rename_observed(SHAPES, at, "render", &meddle)
        .unwrap_err();
    assert!(
        matches!(&error, PlanError::Refused(why) if why.contains("changed")),
        "{error:?}"
    );
    assert!(plan.check_unchanged(&ws.0).is_err());
    assert!(plan.apply(&ws.0).is_err());
    assert_eq!(fs::read_to_string(&text).unwrap(), edited);
}

#[test]
fn uses_that_cannot_be_resolved_refuse_the_whole_rename() {
    let ws = Workspace::new();
    let lib = render(TEMPLATES[0].1, 0);
    let definition = ("pub fn draw() -> u8", "pub fn ".len());

    for (addition, reason) in [
        (
            "\n#[cfg(feature = \"extra\")]\npub fn extra() -> u8 {\n    draw()\n}\n",
            "disabled by cfg",
        ),
        (
            "\npub fn partly() -> u8 {\n    #[cfg(feature = \"extra\")]\n    let _ = draw();\n    0\n}\n",
            "disabled by cfg",
        ),
        // The enabled configuration cannot say what `draw` means here: with
        // the feature on it is `text::draw`, which is not being renamed.
        (
            "\n#[cfg(feature = \"extra\")]\nmod other {\n    use crate::text::draw;\n    pub fn call() {\n        draw();\n    }\n}\n",
            "disabled by cfg",
        ),
        (
            "\n#[cfg(not(test))]\npub fn release_only() -> u8 {\n    draw()\n}\n",
            "disabled by cfg",
        ),
        // Gated while passing through a macro, and by the macro itself.
        (
            "\nmacro_rules! keep {\n    ($($t:tt)*) => {\n        $($t)*\n    };\n}\nkeep! {\n    #[cfg(feature = \"extra\")]\n    pub fn kept() -> u8 {\n        draw()\n    }\n}\n",
            "disabled by cfg",
        ),
        // A path written as a string is out of a rename's reach.
        (
            "\n#[cfg_attr(feature = \"extra\", serde(default = \"crate::draw\"))]\npub struct Saved;\n",
            "serde attribute",
        ),
        (
            "\n#[macro_export]\nmacro_rules! call {\n    () => {\n        $crate::draw()\n    };\n}\n",
            "macro_rules",
        ),
    ] {
        ws.write(LIB, &format!("{lib}{addition}"));
        let why = refused(&ws, SHAPES, definition.0, definition.1);
        assert!(why.contains(reason) && why.contains(LIB), "{why}");
    }
    ws.write(LIB, &lib);

    // The gate is written in another file than the code it disables.
    ws.write(
        LIB,
        &format!(
            "#[macro_use]\nmod gates;\n{lib}\ngate! {{\n    pub fn behind() -> u8 {{\n        draw()\n    }}\n}}\n"
        ),
    );
    ws.write(
        "crates/geometry/src/gates.rs",
        "macro_rules! gate {\n    ($i:item) => {\n        #[cfg(feature = \"extra\")]\n        $i\n    };\n}\n",
    );
    let why = refused(&ws, SHAPES, definition.0, definition.1);
    assert!(
        why.contains("disabled by cfg") && why.contains(LIB),
        "{why}"
    );
    fs::remove_file(ws.0.join("crates/geometry/src/gates.rs")).unwrap();
    ws.write(LIB, &lib);

    // A source no target compiles still spells the name.
    let orphan = "crates/geometry/src/orphan.rs";
    ws.write(orphan, "pub fn old() {\n    crate::draw();\n}\n");
    let why = refused(&ws, SHAPES, definition.0, definition.1);
    assert!(
        why.contains("cannot resolve") && why.contains(orphan),
        "{why}"
    );
    fs::remove_file(ws.0.join(orphan)).unwrap();

    let why = refused(&ws, TEXT, "draw().repeat", "draw().".len());
    assert!(why.contains("outside the workspace"), "{why}");
    let why = refused(&ws, LIB, "let draw = 3", "let ".len());
    assert!(why.contains("local binding"), "{why}");
    ws.assert_sources(0);
}

/// Reports `free` bytes until the stage named `at`, then almost nothing.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
struct Memory<'a> {
    at: &'static str,
    free: Cell<u64>,
    stages: RefCell<Vec<String>>,
    ran: Cell<bool>,
    root: &'a Path,
}

impl<'a> Memory<'a> {
    fn new(at: &'static str, free: u64, root: &'a Path) -> Self {
        Self {
            at,
            free: Cell::new(free),
            stages: RefCell::default(),
            ran: Cell::new(false),
            root,
        }
    }
}

impl PlanObserver for Memory<'_> {
    fn available_memory(&self) -> Option<u64> {
        Some(self.free.get())
    }

    fn progress(&self, _: f32, stage: &str) {
        self.stages.borrow_mut().push(stage.to_string());
        if stage.contains(self.at) {
            #[cfg(target_os = "linux")]
            self.ran.set(runs_in(self.root));
            self.free.set(64 << 20);
        }
    }
}

/// Whether any process works in `dir`, as rust-analyzer and its children do.
#[cfg(target_os = "linux")]
fn runs_in(dir: &Path) -> bool {
    let dir = dir.canonicalize().unwrap();
    fs::read_dir("/proc")
        .unwrap()
        .filter_map(|entry| fs::read_link(entry.ok()?.path().join("cwd")).ok())
        .any(|cwd| cwd.starts_with(&dir))
}

#[test]
fn low_memory_stops_a_rename_and_leaves_no_analyzer_running() {
    const PLENTY: u64 = 64 << 30;
    let ws = Workspace::new();
    let index = ws.index();
    let at = offset(&index, SHAPES, "pub fn draw() -> u8", "pub fn ".len());

    let none = Memory::new("never", 64 << 20, &ws.0);
    let error = RustWorkspaceIndex::load_observed(&ws.0, &none).unwrap_err();
    assert!(
        matches!(&error, PlanError::Refused(why) if why.contains("not enough free memory")),
        "{error:?}"
    );
    let error = index
        .plan_rename_observed(SHAPES, at, "render", &none)
        .unwrap_err();
    assert!(
        matches!(&error, PlanError::Unverified(why) if why.contains("was not started")),
        "{error:?}"
    );
    assert!(none.stages.borrow().is_empty(), "{:?}", none.stages);

    // Memory runs out while the analyzer is up.
    let later = Memory::new("resolving", PLENTY, &ws.0);
    let error = index
        .plan_rename_observed(SHAPES, at, "render", &later)
        .unwrap_err();
    assert!(
        matches!(&error, PlanError::Unverified(why) if why.contains("not enough free memory")),
        "{error:?}"
    );
    #[cfg(target_os = "linux")]
    {
        assert!(later.ran.get(), "the analyzer never ran");
        assert!(!runs_in(&ws.0), "the analyzer was left running");
    }
    ws.assert_sources(0);
}

#[test]
fn a_missing_analyzer_is_reported_and_never_replaced_by_name_matching() {
    const CHILD: &str = "FORGE_TEST_NO_ANALYZER";
    if let Some(root) = std::env::var_os(CHILD) {
        let index = RustWorkspaceIndex::load(&PathBuf::from(root)).unwrap();
        let at = offset(&index, SHAPES, "pub fn draw() -> u8", "pub fn ".len());
        let error = index.plan_rename(SHAPES, at, "render").unwrap_err();
        assert!(matches!(error, PlanError::Unverified(_)), "{error:?}");
        let message = error.to_string();
        assert!(
            message.starts_with("rename unverified: rust-analyzer is not available"),
            "{message}"
        );
        // The unverified plan stays an explicit, labelled choice.
        let error = index.plan_rename_syntax_only(SHAPES, at, "render");
        assert!(error.unwrap_err().contains("definitions"));
        let at = offset(&index, LIB, "pub fn total", "pub fn ".len());
        let plan = index.plan_rename_syntax_only(LIB, at, "sum_all").unwrap();
        assert_eq!(plan.verification(), RenameVerification::SyntaxOnly);
        return;
    }
    let ws = Workspace::new();
    let empty = ws.0.join("no-tools");
    fs::create_dir(&empty).unwrap();
    let out = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "a_missing_analyzer_is_reported_and_never_replaced_by_name_matching",
            "--nocapture",
        ])
        .env(CHILD, &ws.0)
        .env("PATH", &empty)
        .output()
        .unwrap();
    assert!(
        out.status.success() && String::from_utf8_lossy(&out.stdout).contains("1 passed"),
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    ws.assert_sources(0);
}
