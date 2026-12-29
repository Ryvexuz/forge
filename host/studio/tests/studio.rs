//! Studio from the start page to a level and back, with mouse and keyboard.
//! No window, file dialog or graphics card is used.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use foundation::vec::Vec3;
use game_runtime::world::{Game, GameOptions, Project};
use game_script::GameHost as _;
use studio::Studio;
use studio::files::{Asker, Question};
use studio::settings::{Settings, Store};
use studio::template::Template;
use studio_ui::accesskit::Role;
use studio_ui::egui::{ViewportCommand, ViewportEvent, ViewportId};
use studio_ui::harness::Harness;
use studio_ui::{Key, Modifiers, Theme};
use window_input::desktop::DesktopEvent;

struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let id = std::process::id();
        let path = std::env::temp_dir().join(format!("forge-studio-{name}-{id}"));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Self(path.canonicalize().unwrap())
    }

    fn settings(&self) -> Store {
        Store::at(self.0.join("config/studio.json"))
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

type Asked = (Question, Option<PathBuf>, Sender<Vec<PathBuf>>);

/// The dialogs that Studio opened, for the test to answer.
#[derive(Clone, Default)]
struct Dialogs(Rc<RefCell<Vec<Asked>>>);

impl Dialogs {
    fn asker(&self) -> Asker {
        let asked = self.0.clone();
        Box::new(move |question, folder| -> Receiver<Vec<PathBuf>> {
            let (send, receive) = channel();
            asked.borrow_mut().push((question, folder, send));
            receive
        })
    }

    fn answer(&self, path: Option<&Path>) -> Question {
        let (question, _, send) = self.0.borrow_mut().remove(0);
        send.send(path.into_iter().map(Path::to_owned).collect())
            .unwrap();
        question
    }
}

struct State {
    studio: Studio,
    /// Commands for the window, without its title.
    window: Vec<ViewportCommand>,
    title: String,
}

type Window = Harness<State>;

fn window(store: Store, dialogs: &Dialogs) -> Window {
    let state = State {
        studio: Studio::new(store, dialogs.asker()),
        window: Vec::new(),
        title: String::new(),
    };
    Harness::new([1440.0, 860.0], state, |ui, state| {
        state.studio.show(ui, None);
        // The commands are read here because the harness has no window.
        let sent = ui.ctx().viewport(|viewport| viewport.commands.clone());
        for command in sent {
            match command {
                ViewportCommand::Title(title) => state.title = title,
                command => state.window.push(command),
            }
        }
    })
}

fn loaded(h: &mut Window) {
    let end = Instant::now() + Duration::from_secs(60);
    let busy = |h: &Window| {
        let level = h.state.studio.level().expect("a level is open");
        level.session().loading() > 0
    };
    while busy(h) {
        assert!(Instant::now() < end, "files take too long");
        std::thread::sleep(Duration::from_millis(5));
        h.frame();
    }
    h.settle();
}

fn close_window(h: &mut Window) {
    let raw = h.raw_input();
    let info = raw.viewports.entry(ViewportId::ROOT).or_default();
    info.events.push(ViewportEvent::Close);
    h.settle();
}

/// Moves something, so that there is work to save.
fn change(h: &mut Window) {
    let editor = &mut h.state.studio.level_mut().unwrap().session_mut().editor;
    let first = *editor.level().entities.keys().next().unwrap();
    let mut to = editor.local(first).unwrap();
    to.translation += Vec3::new(1.0, 0.0, 0.0);
    editor.set_local(first, to).unwrap();
    h.settle();
}

fn has_text(h: &Window, text: &str) -> bool {
    h.tree_text().contains(text)
}

#[test]
fn every_template_makes_a_project_that_opens_and_runs() {
    let folder = Folder::new("templates");
    for template in Template::ALL {
        let dialogs = Dialogs::default();
        let mut h = window(Store::none(), &dialogs);
        h.settle();
        h.click(Role::Button, template.name());
        let project = folder.0.join(template.name());
        assert_eq!(
            dialogs.answer(Some(&project)),
            Question::NewProject(template)
        );
        h.settle();
        loaded(&mut h);
        let screen = h.state.studio.level_mut().unwrap();
        screen.sound = false;
        assert_eq!(screen.session().problems(), []);
        assert!(!screen.session().editor.is_dirty());
        h.key(Key::F5);
        for _ in 0..120 {
            h.frame();
        }
        assert!(h.state.studio.level().unwrap().game().is_some());
        // "Mirrors" are none.
        let wrong = has_text(&h, "Error") || has_text(&h, "error");
        assert!(!wrong, "{}", h.tree_text());
    }
}

#[test]
fn templates_leave_out_no_file() {
    fn list(folder: &Path, root: &Path, out: &mut Vec<String>) {
        for entry in folder.read_dir().unwrap() {
            let path = entry.unwrap().path();
            // What the game keeps there for a quicker start is not part of the project.
            if path.ends_with(".broadsword") {
                continue;
            }
            if path.is_dir() {
                list(&path, root, out);
            } else {
                let inside = path.strip_prefix(root).unwrap();
                out.push(inside.to_str().unwrap().replace('\\', "/"));
            }
        }
    }
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    let example = here.join("../../platform/game-script/examples/key_and_door");
    let own = here.join("templates/first_level");
    for (template, root) in [(Template::KeyAndDoor, example), (Template::FirstLevel, own)] {
        let mut there = Vec::new();
        list(&root, &root, &mut there);
        assert!(!there.is_empty());
        for path in there {
            assert!(template.files().any(|(name, _)| name == path), "{path}");
        }
    }
}

#[test]
fn a_project_is_not_made_over_other_files() {
    let folder = Folder::new("occupied");
    let mine = folder.0.join("mine.txt");
    std::fs::write(&mine, "mine").unwrap();
    let dialogs = Dialogs::default();
    let mut h = window(Store::none(), &dialogs);
    h.settle();
    h.click(Role::Button, "New Game");
    dialogs.answer(Some(&folder.0));
    h.settle();
    assert!(h.state.studio.level().is_none());
    assert!(has_text(&h, "needs a folder of its own"));
    assert_eq!(std::fs::read_to_string(mine).unwrap(), "mine");
    assert_eq!(folder.0.read_dir().unwrap().count(), 1);
}

#[test]
fn a_dismissed_dialog_changes_nothing() {
    let dialogs = Dialogs::default();
    let mut h = window(Store::none(), &dialogs);
    h.settle();
    h.click(Role::Button, "Open Level…");
    // Only one at a time.
    h.click(Role::Button, "Open Level…");
    assert_eq!(dialogs.0.borrow().len(), 1);
    assert_eq!(dialogs.answer(None), Question::OpenLevel);
    h.settle();
    assert!(h.state.studio.level().is_none());
    h.click(Role::Button, "Open Level…");
    assert_eq!(dialogs.0.borrow().len(), 1);
}

#[test]
fn closing_the_window_asks_about_unsaved_work() {
    let folder = Folder::new("closing");
    let level = Template::FirstLevel.make(&folder.0.join("game")).unwrap();
    let before = std::fs::read(&level).unwrap();
    let mut h = window(Store::none(), &Dialogs::default());
    h.state.studio.open(&level);
    h.settle();
    loaded(&mut h);
    assert_eq!(h.state.title, "First level – Studio");
    change(&mut h);
    assert_eq!(h.state.title, "• First level – Studio");

    close_window(&mut h);
    assert_eq!(h.state.window, [ViewportCommand::CancelClose]);
    h.click(Role::Button, "Cancel");
    assert_eq!(h.state.window, [ViewportCommand::CancelClose]);
    assert!(h.state.studio.level().is_some());

    h.state.window.clear();
    close_window(&mut h);
    h.key(Key::Enter);
    let sent = [ViewportCommand::CancelClose, ViewportCommand::Close];
    assert_eq!(h.state.window, sent);
    assert_ne!(std::fs::read(&level).unwrap(), before);

    // The window answers the command with the same event, which goes through.
    h.state.window.clear();
    close_window(&mut h);
    assert_eq!(h.state.window, []);
}

#[test]
fn another_level_opens_after_the_first_is_saved_or_given_up() {
    let folder = Folder::new("another");
    let first = Template::FirstLevel.make(&folder.0.join("a")).unwrap();
    let second = Template::KeyAndDoor.make(&folder.0.join("b")).unwrap();
    let dialogs = Dialogs::default();
    let mut h = window(folder.settings(), &dialogs);
    h.state.studio.open(&first);
    h.settle();
    loaded(&mut h);
    change(&mut h);
    h.key_with(Modifiers::CTRL, Key::O);
    let start = dialogs.0.borrow()[0].1.clone();
    assert_eq!(start, Some(folder.0.clone()), "next to the project");
    dialogs.answer(Some(&second));
    h.settle();
    h.click(Role::Button, "Don't Save");
    loaded(&mut h);
    let open = h.state.studio.level().unwrap();
    assert_eq!(open.session().path(), second);
    assert_eq!(h.state.studio.settings().recent, [second.clone(), first]);

    // Back on the start page, both are there.
    h.key_with(Modifiers::CTRL, Key::W);
    assert!(h.state.studio.level().is_none());
    assert_eq!(h.state.title, "Studio");
    h.click(Role::Button, "Take a – main off the list");
    assert_eq!(
        h.state.studio.settings().recent,
        std::slice::from_ref(&second)
    );

    // And in the next run.
    drop(h);
    let mut h = window(folder.settings(), &dialogs);
    h.settle();
    h.click(Role::Button, "b – gate");
    let open = h.state.studio.level().unwrap();
    assert_eq!(open.session().path(), second);
}

#[test]
fn a_level_that_is_gone_leaves_the_list() {
    let folder = Folder::new("gone");
    let level = Template::FirstLevel.make(&folder.0.join("game")).unwrap();
    let mut settings = Settings::default();
    settings.opened(&level);
    folder.settings().save(&settings).unwrap();
    std::fs::remove_dir_all(folder.0.join("game")).unwrap();
    let mut h = window(folder.settings(), &Dialogs::default());
    h.settle();
    h.click(Role::Button, "game – main");
    assert!(h.state.studio.level().is_none());
    assert!(h.state.studio.settings().recent.is_empty());
}

#[test]
fn settings_come_back_and_a_damaged_file_is_kept() {
    let folder = Folder::new("settings");
    let settings = Settings {
        recent: vec!["/games/a “b”.bslevel".into(), "/games/ä.bslevel".into()],
        arrangement: Some("{\"some\": \"text\"}".into()),
        breakpoints: [("/games".to_owned(), "{\"a “b”\":[]}".to_owned())].into(),
        window: Some([1200, 700]),
        alone: true,
    };
    let mut store = folder.settings();
    assert_eq!(store.load().unwrap(), Settings::default());
    store.save(&settings).unwrap();
    assert_eq!(store.load().unwrap(), settings);

    let file = folder.0.join("config/studio.json");
    for damaged in ["{\"version\": 1, \"rec", "{\"version\": 99}"] {
        std::fs::write(&file, damaged).unwrap();
        let mut store = folder.settings();
        assert!(store.load().unwrap_err().contains("stay as they are"));
        store.save(&settings).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), damaged);
    }
}

#[test]
fn breakpoints_are_there_again_even_after_a_crash() {
    let folder = Folder::new("breakpoints");
    let level = Template::FirstLevel.make(&folder.0.join("game")).unwrap();
    let open = || {
        let mut h = window(folder.settings(), &Dialogs::default());
        h.state.studio.open(&level);
        h.settle();
        loaded(&mut h);
        let screen = h.state.studio.level_mut().unwrap();
        screen.sound = false;
        screen.open_file("scripts/player.luau");
        h.settle();
        h
    };
    let mut h = open();
    h.key_with(Modifiers::CTRL, Key::G);
    h.type_text("10");
    h.key(Key::Enter);
    h.key(Key::F9);
    assert!(has_text(&h, "·   Breakpoint"), "{}", h.tree_text());
    // Nobody tells Studio that it is over.
    drop(h);
    let mut h = open();
    assert!(!has_text(&h, "·   Breakpoint"));
    h.key_with(Modifiers::CTRL, Key::G);
    h.type_text("10");
    h.key(Key::Enter);
    h.settle();
    assert!(has_text(&h, "·   Breakpoint"), "{}", h.tree_text());
    // Without any, nothing is left of them.
    h.key(Key::F9);
    drop(h);
    let settings = folder.settings().load().unwrap();
    assert!(
        settings.breakpoints.is_empty(),
        "{:?}",
        settings.breakpoints
    );
}

#[test]
fn the_figure_of_the_first_level_walks_runs_and_jumps() {
    const STEP: f64 = 1.0 / 60.0;
    let (w, shift, space) = (0x57, 0x10, 0x20);
    let folder = Folder::new("walks");
    let level = Template::FirstLevel.make(&folder.0.join("game")).unwrap();
    let project = Project::open(&level).unwrap();
    let mut game = Game::new(project, GameOptions::default()).unwrap();
    // Where the figure is after some steps, and the highest it was.
    let mut play = |keys: &[(usize, bool)], steps: usize| {
        for &(vk, down) in keys {
            game.event(&if down {
                DesktopEvent::KeyDown {
                    vk,
                    is_repeat: false,
                    ctrl: false,
                    shift: false,
                    t0_us: 0,
                }
            } else {
                DesktopEvent::KeyUp { vk }
            });
        }
        let (mut at, mut top) = (Vec3::ZERO, f32::MIN);
        for _ in 0..steps {
            game.frame(STEP).unwrap();
            assert!(game.take_faults().is_empty());
            let player = game.world().find_by_name("Player").unwrap();
            at = game.world().transform(player).unwrap().translation;
            top = top.max(at.y);
        }
        (at, top)
    };
    let (start, _) = play(&[], 30);
    let (walked, _) = play(&[(w, true)], 60);
    let way = start.z - walked.z;
    assert!((3.0..=4.5).contains(&way), "walked {way} m in a second");
    let (ran, _) = play(&[(shift, true)], 30);
    let way = walked.z - ran.z;
    assert!((2.8..=3.8).contains(&way), "ran {way} m in half a second");
    let (still, _) = play(&[(w, false), (shift, false)], 30);

    // Holding the key and pressing it in the air do not jump again.
    let (_, top) = play(&[(space, true)], 35);
    assert!(
        (0.8..=1.6).contains(&(top - still.y)),
        "jumped {}",
        top - still.y
    );
    let (_, again) = play(&[(space, false), (space, true)], 20);
    assert!(again <= top + 0.05);
    let (landed, _) = play(&[(space, false)], 60);
    assert!((landed.y - still.y).abs() < 0.02);
}

/// With `STUDIO_PICTURES` set to a folder, pictures of the start page are kept
/// there.
#[test]
fn everything_on_the_start_page_has_a_name_at_every_size() {
    let mut settings = Settings::default();
    for level in [
        "/home/me/Games/Harbour/levels/pier.bslevel",
        "/home/me/Games/Harbour/levels/market.bslevel",
        "/home/me/Projects/2026/experiments/A name that is far too long to fit/levels/one.bslevel",
    ] {
        settings.opened(Path::new(level));
    }
    let folder = Folder::new("page");
    folder.settings().save(&settings).unwrap();
    for (theme, size) in [
        (Theme::Dark, [1440.0, 860.0]),
        (Theme::Light, [1440.0, 860.0]),
        (Theme::Dark, [640.0, 400.0]),
    ] {
        let studio = Studio::new(folder.settings(), Dialogs::default().asker());
        let mut h = Harness::with(size, 1.0, theme, studio, |ui, studio| studio.show(ui, None));
        h.settle();
        assert!(h.unnamed_controls().is_empty());
        for card in ["Open Level…", "New Game", "Harbour – pier"] {
            let rect = h.find(Role::Button, card).rect;
            assert!(
                rect.left() >= 0.0 && rect.right() <= size[0],
                "{card}: {rect}"
            );
        }
        if let Some(pictures) = std::env::var_os("STUDIO_PICTURES") {
            let name = format!("start-{}-{}.png", theme.name().to_lowercase(), size[0]);
            let png = h.image().encode_png().unwrap();
            std::fs::write(Path::new(&pictures).join(name), png).unwrap();
        }
    }
}

#[test]
fn files_come_into_the_project_through_the_dialog() {
    let folder = Folder::new("bring");
    let dialogs = Dialogs::default();
    let mut h = window(Store::none(), &dialogs);
    h.settle();
    h.click(Role::Button, Template::ALL[0].name());
    let project = folder.0.join("game");
    dialogs.answer(Some(&project));
    h.settle();
    loaded(&mut h);
    let outside = ["one.txt", "two.txt"].map(|name| folder.0.join(name));
    for path in &outside {
        std::fs::write(path, "text").unwrap();
    }
    h.click(Role::Button, "More for files");
    h.click(Role::MenuItem, "Bring In Files…");
    let (question, _, send) = dialogs.0.borrow_mut().remove(0);
    assert_eq!(question, Question::BringIn);
    send.send(outside.to_vec()).unwrap();
    let end = Instant::now() + Duration::from_secs(30);
    while !project.join("two.txt").exists() {
        assert!(Instant::now() < end, "{}", h.tree_text());
        std::thread::sleep(Duration::from_millis(5));
        h.frame();
    }
    assert!(project.join("one.txt").exists() && outside[0].exists());
}

#[test]
fn heights_of_the_ground_come_and_go_through_dialogs() {
    let folder = Folder::new("heights");
    let dialogs = Dialogs::default();
    let mut h = window(Store::none(), &dialogs);
    h.settle();
    h.click(Role::Button, Template::ALL[0].name());
    dialogs.answer(Some(&folder.0.join("game")));
    h.settle();
    loaded(&mut h);
    let [from, to] = ["from.raw", "to.r16"].map(|name| folder.0.join(name));
    let numbers: Vec<u8> = (0..17 * 17_u16).flat_map(u16::to_le_bytes).collect();
    std::fs::write(&from, &numbers).unwrap();
    h.click(Role::Tab, "Ground");
    h.settle();
    h.click(Role::Button, "Import Heights…");
    assert_eq!(dialogs.answer(Some(&from)), Question::HeightsFrom);
    let wait = |h: &mut Window, done: &dyn Fn(&Window) -> bool| {
        let end = Instant::now() + Duration::from_secs(30);
        while !done(h) {
            assert!(Instant::now() < end, "{}", h.tree_text());
            std::thread::sleep(Duration::from_millis(5));
            h.frame();
        }
    };
    wait(&mut h, &|h| {
        let level = h.state.studio.level().unwrap().session().editor.level();
        level.terrain.is_some()
    });
    h.settle();
    h.click(Role::Button, "Export…");
    assert_eq!(dialogs.answer(Some(&to)), Question::HeightsTo);
    wait(&mut h, &|_| to.exists());
    assert_eq!(std::fs::read(&to).unwrap(), numbers);
}

#[test]
fn the_newest_settings_are_in_the_file_and_a_problem_is_told() {
    let folder = Folder::new("kept");
    let mut store = folder.settings();
    assert_eq!(store.load().unwrap(), Settings::default());
    let with = |width| Settings {
        window: Some([width, 700]),
        ..Settings::default()
    };
    for width in 1..=50 {
        store.keep(&with(width), || {});
    }
    // It waits for the thread.
    drop(store);
    assert_eq!(folder.settings().load().unwrap(), with(50));
    // What is kept first does not come after what is saved.
    let mut store = folder.settings();
    store.keep(&with(51), || {});
    store.save(&with(52)).unwrap();
    assert_eq!(folder.settings().load().unwrap(), with(52));
    assert_eq!(store.problem(), None);

    // A file where the folder should be.
    std::fs::write(folder.0.join("none"), "").unwrap();
    let mut store = Store::at(folder.0.join("none/studio.json"));
    let (woken, wakes) = std::sync::mpsc::channel();
    store.keep(&with(1), move || woken.send(()).unwrap());
    wakes.recv().unwrap();
    assert!(store.problem().unwrap().contains("were not saved"));
    assert_eq!(store.problem(), None, "once");
}
