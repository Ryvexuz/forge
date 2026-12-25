//! What the tests of the screen share: a project on the disk, and the screen on top of it.
#![allow(dead_code)] // Each test file uses its own selection.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use project_screen::{Moved, Notice, Pick, ProjectScreen};
use studio_ui::accesskit::Role;
use studio_ui::harness::{Harness, Node};
use studio_ui::{Key, Modifiers};

/// A folder that is gone when the test is over.
pub struct Folder(pub PathBuf);

impl Folder {
    pub fn empty(name: &str) -> Self {
        let id = std::process::id();
        let to = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("project-{name}-{id}"));
        let _ = fs::remove_dir_all(&to);
        fs::create_dir_all(&to).unwrap();
        Self(to.canonicalize().unwrap())
    }

    /// With a copy of the example game.
    pub fn game(name: &str) -> Self {
        let folder = Self::empty(name);
        let from = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../platform/game-script/examples/key_and_door");
        copy(&from, &folder.0);
        folder
    }

    pub fn write(&self, path: &str, data: impl AsRef<[u8]>) {
        let full = self.0.join(path);
        fs::create_dir_all(full.parent().unwrap()).unwrap();
        fs::write(full, data).unwrap();
    }

    pub fn text(&self, path: &str) -> String {
        fs::read_to_string(self.0.join(path)).unwrap()
    }

    pub fn has(&self, path: &str) -> bool {
        self.0.join(path).exists()
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn copy(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

pub struct State {
    pub files: ProjectScreen,
    pub picks: Vec<Pick>,
    pub notices: Vec<Notice>,
    pub moved: Vec<Moved>,
}

pub type Screen = Harness<State>;

pub fn open(folder: &Folder) -> Screen {
    open_with([1100.0, 640.0], folder)
}

pub fn open_with(size: [f32; 2], folder: &Folder) -> Screen {
    let state = State {
        files: ProjectScreen::default(),
        picks: Vec::new(),
        notices: Vec::new(),
        moved: Vec::new(),
    };
    let mut h = Harness::new(size, state, |ui, state| {
        state.files.update(ui.ctx());
        state.picks.extend(state.files.show(ui));
        state.notices.extend(state.files.take_notices());
        state.moved.extend(state.files.take_moved());
    });
    let ctx = h.ctx.clone();
    h.state.files.rescan(&ctx, &folder.0);
    until(&mut h, "the files", |h| !h.state.files.scanning());
    h
}

pub fn until(h: &mut Screen, what: &str, done: impl Fn(&Screen) -> bool) {
    let end = Instant::now() + Duration::from_secs(60);
    while !done(h) {
        assert!(
            Instant::now() < end,
            "waited too long for {what}\n{}",
            h.tree_text()
        );
        std::thread::sleep(Duration::from_millis(5));
        h.frame();
    }
    h.settle();
}

/// Everything that was asked for is done and shows.
pub fn ready(h: &mut Screen) {
    let ctx = h.ctx.clone();
    let root = h.state.files.root().to_path_buf();
    h.frame();
    until(h, "a task", |h| !h.state.files.busy());
    h.state.files.rescan(&ctx, &root);
    until(h, "the list", |h| {
        !h.state.files.scanning() && !h.state.files.busy()
    });
}

pub fn files(h: &Screen) -> Vec<String> {
    let all = h.nodes().iter();
    all.filter(|node| node.role == Role::ListBoxOption)
        .map(|node| node.name.clone())
        .collect()
}

pub fn file(h: &Screen, name: &str) -> Node {
    h.find(Role::ListBoxOption, name)
}

pub fn selected(h: &Screen) -> Vec<String> {
    let all = h.nodes().iter();
    all.filter(|node| node.role == Role::ListBoxOption && node.selected == Some(true))
        .map(|node| node.name.clone())
        .collect()
}

/// Goes to a folder by its name in the tree.
pub fn go(h: &mut Screen, folder: &str) {
    h.click(Role::TreeItem, folder);
    ready(h);
}

pub fn choose(h: &mut Screen, list: &str, option: &str) {
    h.click(Role::ComboBox, list);
    // Files are options of a list as well, so this one is told by its place.
    let open = h.find_all(Role::ListBoxOption, option);
    let last = open
        .last()
        .unwrap_or_else(|| panic!("no {option}\n{}", h.tree_text()));
    h.click_at(last.rect.center());
    ready(h);
}

pub fn search(h: &mut Screen, text: &str) {
    let at = h.find(Role::TextInput, "Find a file").rect.center();
    h.slow_click_at(at);
    h.key_with(Modifiers::CTRL, Key::A);
    h.key(Key::Delete);
    h.type_text(text);
    ready(h);
}

pub fn said(h: &Screen) -> Vec<&str> {
    h.state.notices.iter().map(Notice::text).collect()
}
