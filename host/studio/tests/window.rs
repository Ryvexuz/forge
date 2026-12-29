//! Agents and scripts work on the level in an open window, together with the person there.
//! No window or graphics card is used.

use std::path::PathBuf;
use std::process::Command;
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use foundation::vec::Vec3;
use game_editor::commands::Step;
use reflect::command::{Loose, Refusal};
use studio::Studio;
use studio::headless::Headless;
use studio::settings::Store;
use studio::template::Template;
use studio_ui::harness::Harness;

struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        // The path of a socket must be short.
        let path = std::env::temp_dir().join(format!("w-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        let folder = Self(path.canonicalize().unwrap());
        Template::FirstLevel.make(&folder.0.join("game")).unwrap();
        folder
    }

    fn level(&self) -> PathBuf {
        self.0.join("game/levels/main.bslevel")
    }

    fn doors(&self) -> PathBuf {
        self.0.join("forge-studio")
    }

    /// The socket of the window. Pipes of Windows are no files.
    #[cfg(unix)]
    fn door(&self) -> Option<PathBuf> {
        let mut all = std::fs::read_dir(self.doors()).ok()?;
        Some(all.next()?.ok()?.path())
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A script in a process of its own, which looks for windows where those of the test are.
fn outside(folder: &Folder) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_forge-studio"));
    for place in ["XDG_RUNTIME_DIR", "TMPDIR", "LOCALAPPDATA"] {
        command.env(place, &folder.0);
    }
    command.arg("--script");
    command
}

type Window = Harness<Studio>;

/// A window with the level, which looks for agents before each frame.
fn window(folder: &Folder) -> Window {
    let store = Store::at(folder.0.join("settings.json"));
    let mut studio = Studio::new(store, Box::new(|_, _| channel().1));
    studio.share(folder.doors(), || {});
    studio.open(&folder.level());
    let mut window = Harness::new([1440.0, 860.0], studio, |ui, studio| {
        studio.serve();
        studio.show(ui, None);
    });
    window.frame();
    window.frame();
    window
}

/// Lets somebody outside work while the window goes on.
fn meanwhile<T: Send>(window: &mut Window, work: impl FnOnce() -> T + Send) -> T {
    let end = Instant::now() + Duration::from_secs(60);
    std::thread::scope(|scope| {
        let work = scope.spawn(work);
        while !work.is_finished() {
            assert!(Instant::now() < end, "it takes too long");
            window.frame();
            std::thread::sleep(Duration::from_millis(2));
        }
        work.join().unwrap()
    })
}

fn agent(folder: &Folder) -> Headless {
    let mut agent = Headless::open(&folder.level()).unwrap();
    agent.share(folder.doors(), "agent");
    agent
}

fn json(text: &str) -> Loose {
    Loose::from_json(&foundation::json::parse_json(text).unwrap())
}

fn run(agent: &mut Headless, name: &str, inputs: &str) -> Loose {
    let done = agent.run(name, &json(inputs));
    done.unwrap_or_else(|why| panic!("{name} {inputs}: {why}"))
}

fn refused(agent: &mut Headless, name: &str, inputs: &str) -> String {
    match agent.run(name, &json(inputs)) {
        Err(Refusal::NotNow(why)) => why,
        other => panic!("{name}: {other:?}"),
    }
}

fn id(answer: &Loose) -> u64 {
    answer.get("id").and_then(Loose::number).unwrap() as u64
}

fn words(answer: &Loose) -> String {
    answer.to_json()
}

/// A step that the person makes.
fn make(window: &mut Window, name: &str) -> u64 {
    let screen = window.state.level_mut().unwrap();
    let inputs = [
        ("name", name.into()),
        ("at", Vec3::ZERO.to_array().map(f64::from).into()),
    ];
    let made = screen.run_command("object.create", &inputs.into(), Step::default());
    id(&made.unwrap())
}

#[test]
fn the_window_and_an_agent_work_on_one_level() {
    let folder = Folder::new("one");
    let mut window = window(&folder);
    let stool = make(&mut window, "Stool");
    window.frame();
    let camera = |window: &mut Window| {
        let screen = window.state.level_mut().unwrap();
        words(
            &screen
                .run_command("view.read", &Loose::None, Step::default())
                .unwrap_or_default(),
        )
    };
    let before = camera(&mut window);

    let lamp = meanwhile(&mut window, || {
        let mut agent = agent(&folder);
        assert!(agent.in_window());
        // What the person has done and not saved.
        let found = run(&mut agent, "object.list", r#"{"name": "Stool"}"#);
        assert!(words(&found).contains("Stool"), "{found:?}");
        let lamp = run(
            &mut agent,
            "object.create",
            r#"{"name": "Lamp", "at": [1, 2, 3], "light": {"range": 5}}"#,
        );
        // Its own choice, without a number in the command.
        run(
            &mut agent,
            "object.choose",
            &format!(r#"{{"ids": [{}]}}"#, id(&lamp)),
        );
        run(&mut agent, "object.rename", r#"{"name": "Bright Lamp"}"#);
        run(
            &mut agent,
            "view.look",
            r#"{"from": [9, 9, 9], "at": [0, 0, 0]}"#,
        );
        let inside = r#"{"text": "view.look({ from = {8, 8, 8}, at = {0, 0, 0} })\nobject.create({ name = 'Bench', at = {0, 0, 0} })"}"#;
        run(&mut agent, "script.run", inside);
        // It is in the copy as well, from which pictures are made.
        let own = agent.screen.session_mut().editor.level().clone();
        assert!(own.entities.values().any(|e| e.name == "Bright Lamp"));
        id(&lamp)
    });
    window.frame();
    assert_eq!(camera(&mut window), before);
    let editor = &window.state.level_mut().unwrap().session_mut().editor;
    assert_eq!(editor.name(lamp), Some("Bright Lamp"));
    // The person has chosen what they made last, and still does.
    assert_eq!(
        editor.selection().iter().copied().collect::<Vec<_>>(),
        [stool]
    );
    assert_eq!(editor.undo_label(), Some("Run Script (agent)"));
    assert!(
        window
            .tree_text()
            .contains("An agent works on this level now")
    );
    // Undo is on the side of the person.
    let editor = &mut window.state.level_mut().unwrap().session_mut().editor;
    assert!(editor.undo() && editor.undo() && editor.undo());
    assert_eq!(editor.name(lamp), None);
    assert_eq!(editor.name(stool), Some("Stool"));
}

#[test]
fn an_agent_takes_back_only_its_own_steps() {
    let folder = Folder::new("undo");
    let mut window = window(&folder);
    make(&mut window, "Stool");
    meanwhile(&mut window, || {
        let mut agent = agent(&folder);
        assert!(refused(&mut agent, "level.undo", "{}").contains("the person"));
        run(
            &mut agent,
            "object.create",
            r#"{"name": "A", "at": [0, 0, 0]}"#,
        );
        run(
            &mut agent,
            "object.create",
            r#"{"name": "B", "at": [0, 0, 0]}"#,
        );
        let went = run(&mut agent, "level.undo", r#"{"steps": 5}"#);
        assert_eq!(went.get("steps").and_then(Loose::list).unwrap().len(), 2);
        run(&mut agent, "level.redo", "{}");
        for (name, inputs) in [
            ("level.save_as", r#"{"path": "levels/other.bslevel"}"#),
            ("level.reload", "{}"),
            ("script.record", r#"{"on": true}"#),
        ] {
            assert!(refused(&mut agent, name, inputs).contains("up to the person"));
        }
        assert!(!agent.unsaved(), "it has no work of its own");
    });
    let names = |window: &mut Window| {
        let level = window
            .state
            .level_mut()
            .unwrap()
            .session_mut()
            .editor
            .level()
            .clone();
        let names = level.entities.into_values().map(|entity| entity.name);
        names
            .filter(|name| ["A", "B", "Stool"].contains(&&**name))
            .collect::<Vec<_>>()
    };
    assert_eq!(names(&mut window), ["Stool", "A"]);
    // Now the last step is one of the person again.
    make(&mut window, "Table");
    meanwhile(&mut window, || {
        let mut agent = agent(&folder);
        assert!(refused(&mut agent, "level.undo", "{}").contains("the person"));
    });
}

#[test]
fn files_are_shared_as_well() {
    let folder = Folder::new("files");
    let mut window = window(&folder);
    let path = meanwhile(&mut window, || {
        let mut agent = agent(&folder);
        let made = run(
            &mut agent,
            "file.create",
            r#"{"kind": "effect", "path": "effects/fire"}"#,
        );
        let path = made.get("path").and_then(Loose::text).unwrap().to_owned();
        let change = format!(r#"{{"path": "{path}", "to": {{"warm_up": 4}}}}"#);
        run(&mut agent, "content.change", &change);
        // A camera of its own needs the state of the window, with this file.
        run(
            &mut agent,
            "view.look",
            r#"{"from": [9, 9, 9], "at": [0, 0, 0]}"#,
        );
        assert_eq!(agent.screen.unsaved(), [path.as_str()]);
        path
    });
    let screen = window.state.level_mut().unwrap();
    assert_eq!(screen.unsaved(), [path.as_str()]);
    let at = [("path", path.as_str().into()), ("at", "warm_up".into())];
    let read = |screen: &mut level_screen::LevelScreen| {
        let read = screen.run_command("content.read", &at.clone().into(), Step::default());
        read.unwrap().get("value").and_then(Loose::number)
    };
    assert_eq!(read(screen), Some(4.0));
    // The person does not want it.
    let undo = [("path", path.as_str().into()), ("command", "undo".into())];
    screen
        .run_command("panel.run", &undo.into(), Step::default())
        .unwrap();
    assert_ne!(read(screen), Some(4.0));
    meanwhile(&mut window, || {
        let mut agent = agent(&folder);
        let at = format!(r#"{{"path": "{path}", "at": "warm_up"}}"#);
        let read = run(&mut agent, "content.read", &at);
        assert_ne!(read.get("value").and_then(Loose::number), Some(4.0));
    });
}

#[test]
fn an_agent_takes_back_only_its_own_steps_in_files() {
    let folder = Folder::new("files-undo");
    let mut window = window(&folder);
    const PATH: &str = "effects/fire.bsfx";
    let step = |command: &str| format!(r#"{{"path": "{PATH}", "command": "{command}"}}"#);
    let warm = |to: u32| format!(r#"{{"path": "{PATH}", "to": {{"warm_up": {to}}}}}"#);
    let read = |agent: &mut Headless| {
        let at = format!(r#"{{"path": "{PATH}", "at": "warm_up"}}"#);
        let read = run(agent, "content.read", &at);
        read.get("value").and_then(Loose::number)
    };
    // One connection for all of it, as an agent has it. The person acts in between.
    let (ask, asked) = channel::<(&str, String)>();
    let (tell, told) = channel::<()>();
    std::thread::scope(|scope| {
        let work = scope.spawn(|| {
            // They end the loop below if something goes wrong here.
            let (ask, told) = (ask, told);
            let by_hand = |name: &'static str, inputs: String| {
                ask.send((name, inputs)).unwrap();
                told.recv().unwrap();
            };
            let mut agent = agent(&folder);
            let new = r#"{"kind": "effect", "path": "effects/fire"}"#;
            run(&mut agent, "file.create", new);
            run(&mut agent, "content.change", &warm(4));
            run(&mut agent, "content.change", &warm(5));
            run(&mut agent, "panel.run", &step("undo"));
            assert_eq!(read(&mut agent), Some(4.0));
            run(&mut agent, "panel.run", &step("redo"));
            assert_eq!(read(&mut agent), Some(5.0));
            // The person goes on in the same file.
            by_hand("content.change", warm(9));
            let why = refused(&mut agent, "panel.run", &step("undo"));
            assert!(why.contains("the person"), "{why}");
            assert_eq!(read(&mut agent), Some(9.0));
            by_hand("panel.run", step("undo"));
            // That one is theirs to do again, and the one before is of the agent.
            refused(&mut agent, "panel.run", &step("redo"));
            run(&mut agent, "panel.run", &step("undo"));
            assert_eq!(read(&mut agent), Some(4.0));
            // A script is one step in the file.
            let text = format!(
                r#"{{"text": "for n = 1, 2 do content.change({{path = '{PATH}', to = {{warm_up = n}}}}) end"}}"#
            );
            run(&mut agent, "script.run", &text);
            assert_eq!(read(&mut agent), Some(2.0));
            run(&mut agent, "panel.run", &step("undo"));
            assert_eq!(read(&mut agent), Some(4.0));
            // What the person has taken back stays so.
            by_hand("panel.run", step("undo"));
            refused(&mut agent, "panel.run", &step("redo"));
        });
        let end = Instant::now() + Duration::from_secs(60);
        while !work.is_finished() {
            assert!(Instant::now() < end, "it takes too long");
            window.frame();
            if let Ok((name, inputs)) = asked.recv_timeout(Duration::from_millis(2)) {
                let screen = window.state.level_mut().unwrap();
                let done = screen.run_command(name, &json(&inputs), Step::default());
                done.unwrap();
                tell.send(()).unwrap();
            }
        }
        work.join().unwrap();
    });
}

#[test]
fn an_agent_sees_large_ground_that_is_not_saved() {
    let folder = Folder::new("ground");
    let mut window = window(&folder);
    let by_hand = |window: &mut Window, name: &str, inputs: &str| {
        let screen = window.state.level_mut().unwrap();
        let done = screen.run_command(name, &json(inputs), Step::default());
        done.unwrap_or_else(|why| panic!("{name}: {why}"));
    };
    // How high the ground is in the level of the window, and in the copy that pictures are of.
    let heights = |screen: &mut level_screen::LevelScreen| {
        let at = json(r#"{"at": [[20, 20], [-90, 5], [0, 0]]}"#);
        let answer = screen.run_command("ground.height", &at, Step::default());
        words(&answer.unwrap())
    };
    let seen = |window: &mut Window| {
        let wanted = heights(window.state.level_mut().unwrap());
        meanwhile(window, || {
            let mut agent = agent(&folder);
            let look = r#"{"from": [9, 9, 9], "at": [0, 0, 0]}"#;
            run(&mut agent, "view.look", look);
            assert_eq!(heights(&mut agent.screen), wanted);
            // The second time nothing has changed.
            run(&mut agent, "view.look", look);
            assert_eq!(heights(&mut agent.screen), wanted);
        });
        wanted
    };
    by_hand(
        &mut window,
        "ground.create",
        r#"{"size": 256, "large": true}"#,
    );
    let flat = seen(&mut window);
    by_hand(&mut window, "level.save", "{}");
    let raise = r#"{"tool": "raise", "through": [[20, 20]], "radius": 12, "strength": 5}"#;
    by_hand(&mut window, "ground.shape", raise);
    let hill = seen(&mut window);
    assert_ne!(hill, flat);
    by_hand(&mut window, "level.save", "{}");
    assert_eq!(seen(&mut window), hill);
    // The file has the hill, and the level in the window has not any more.
    by_hand(&mut window, "level.undo", "{}");
    assert_eq!(seen(&mut window), flat);
    // With a layer the land is another one than that in the file.
    by_hand(&mut window, "ground.add_layer", r#"{"name": "Sand"}"#);
    by_hand(&mut window, "ground.add_layer", r#"{"name": "Rock"}"#);
    let raise = raise.replace("20, 20", "0, 0");
    by_hand(&mut window, "ground.shape", &raise);
    let other = seen(&mut window);
    assert!(other != flat && other != hill);
}

#[test]
fn an_agent_waits_while_the_person_drags_something() {
    let folder = Folder::new("drag");
    let mut window = window(&folder);
    let stool = make(&mut window, "Stool");
    let editor = &mut window.state.level_mut().unwrap().session_mut().editor;
    editor.begin_group();
    let start = Instant::now();
    let (send, wait) = channel();
    std::thread::scope(|scope| {
        let folder = &folder;
        scope.spawn(move || {
            let mut agent = agent(folder);
            run(
                &mut agent,
                "object.create",
                r#"{"name": "Lamp", "at": [0, 0, 0]}"#,
            );
            send.send(()).unwrap();
        });
        while start.elapsed() < Duration::from_millis(600) {
            window.frame();
            assert!(wait.try_recv().is_err());
            std::thread::sleep(Duration::from_millis(2));
        }
        let editor = &mut window.state.level_mut().unwrap().session_mut().editor;
        editor.finish_group("Drag", None);
        while wait.try_recv().is_err() {
            assert!(start.elapsed() < Duration::from_secs(30));
            window.frame();
        }
    });
    let editor = &window.state.level_mut().unwrap().session_mut().editor;
    assert_eq!(editor.undo_label(), Some("Create Object (agent)"));
    assert!(editor.name(stool).is_some());
}

/// Enough to do for many frames.
const LONG: &str = r#"{"text": "for n = 1, 24000 do object.create({ name = 'Post ' .. n, at = {n % 60, 0, n // 60} }) end content.change({ path = 'effects/fire.bsfx', to = { warm_up = 4 } }) return 'done'"}"#;

/// Runs [`LONG`] for an agent while `each` sees every frame. Gives its answer.
fn long_script(
    window: &mut Window,
    folder: &Folder,
    mut each: impl FnMut(&mut Window),
) -> Result<Loose, Refusal> {
    let end = Instant::now() + Duration::from_secs(120);
    std::thread::scope(|scope| {
        let work = scope.spawn(|| agent(folder).run("script.run", &json(LONG)));
        while !work.is_finished() {
            assert!(Instant::now() < end, "it takes too long");
            window.frame();
            each(window);
        }
        work.join().unwrap()
    })
}

fn working(window: &mut Window) -> bool {
    let screen = window.state.level_mut().unwrap();
    screen.working().is_some_and(|(_, commands)| commands > 50)
}

#[test]
fn a_long_script_of_an_agent_leaves_the_window_alive_and_is_one_step() {
    let folder = Folder::new("long");
    let mut window = window(&folder);
    let stool = make(&mut window, "Stool");
    let screen = window.state.level_mut().unwrap();
    let new = r#"{"kind": "effect", "path": "effects/fire"}"#;
    let done = screen.run_command("file.create", &json(new), Step::default());
    done.unwrap();
    let before = screen.session().editor.level().clone();

    let (mut frames, mut slices, mut said) = (0, Vec::new(), false);
    let done = long_script(&mut window, &folder, |window| {
        if !working(window) {
            return;
        }
        frames += 1;
        let begin = Instant::now();
        window.state.serve();
        slices.push(begin.elapsed());
        said |= window.tree_text().contains("An agent works on the level");
        if frames != 5 || !working(window) {
            return;
        }
        // The person can look, and nothing else.
        let screen = window.state.level_mut().unwrap();
        let mut ask =
            |name: &str, inputs: &str| screen.run_command(name, &json(inputs), Step::default());
        let look = r#"{"from": [30, 30, 30], "at": [0, 0, 0]}"#;
        ask("view.look", look).unwrap();
        ask("object.choose", &format!(r#"{{"ids": [{stool}]}}"#)).unwrap();
        for (name, inputs) in [
            ("object.create", r#"{"name": "Mine"}"#),
            ("level.undo", "{}"),
            ("level.save", "{}"),
            ("play.run", "{}"),
        ] {
            let why = ask(name, inputs).unwrap_err().to_string();
            assert!(why.contains("a script works"), "{name}: {why}");
        }
    });
    let done = done.unwrap();
    assert_eq!(done.get("returned").and_then(Loose::text), Some("\"done\""));
    assert!(frames > 10 && said, "{frames} frames, said: {said}");
    // One command can take longer than its share, and this machine has other work to do.
    slices.sort();
    let middle = slices[slices.len() / 2];
    println!(
        "{frames} frames, slices of {middle:?}, longest {:?}",
        slices.last()
    );
    assert!(middle < Duration::from_millis(30), "{middle:?}");

    let screen = window.state.level_mut().unwrap();
    assert_eq!(screen.unsaved(), ["effects/fire.bsfx"]);
    let editor = &mut screen.session_mut().editor;
    assert_eq!(editor.level().entities.len(), before.entities.len() + 24000);
    assert_eq!(editor.undo_label(), Some("Run Script (agent)"));
    let chosen: Vec<u64> = editor.selection().iter().copied().collect();
    assert_eq!(chosen, [stool]);
    assert!(editor.undo());
    assert_eq!(*editor.level(), before);
}

#[test]
fn a_script_that_is_stopped_or_left_alone_has_done_nothing() {
    let folder = Folder::new("stop");
    let mut window = window(&folder);
    let screen = window.state.level_mut().unwrap();
    let new = r#"{"kind": "effect", "path": "effects/fire"}"#;
    let done = screen.run_command("file.create", &json(new), Step::default());
    done.unwrap();
    let before = screen.session().editor.level().clone();
    let same = |window: &mut Window| {
        let screen = window.state.level_mut().unwrap();
        assert_eq!(*screen.session().editor.level(), before);
        assert!(!screen.session().editor.grouping());
        assert_eq!(screen.unsaved(), Vec::<String>::new());
        make(window, "Afterwards");
        let editor = &mut window.state.level_mut().unwrap().session_mut().editor;
        assert!(editor.undo());
    };

    // The button of the person.
    let done = long_script(&mut window, &folder, |window| {
        if window.tree_text().contains("Stop Script") {
            window.click(studio_ui::accesskit::Role::Button, "Stop Script");
        }
    });
    let why = done.unwrap_err().to_string();
    assert!(why.contains("was stopped"), "{why}");
    same(&mut window);

    // The agent is gone in the middle of it.
    let script = folder.0.join("long.luau");
    let long = json(LONG);
    std::fs::write(&script, long.get("text").and_then(Loose::text).unwrap()).unwrap();
    let mut agent = outside(&folder);
    let agent = agent.args([&script, &folder.level()]).spawn().unwrap();
    let end = Instant::now() + Duration::from_secs(60);
    let mut agent = Some(agent);
    loop {
        assert!(Instant::now() < end, "it takes too long");
        window.frame();
        match (&mut agent, working(&mut window)) {
            (Some(process), true) => {
                process.kill().unwrap();
                process.wait().unwrap();
                agent = None;
            }
            (None, false) => break,
            _ => {}
        }
    }
    same(&mut window);

    // The person lets nobody in any more.
    let done = long_script(&mut window, &folder, |window| {
        if working(window) {
            window.state.level_mut().unwrap().shares = false;
        }
    });
    assert!(done.is_err());
    same(&mut window);
}

#[test]
fn when_the_window_closes_the_agent_goes_on_alone() {
    let folder = Folder::new("close");
    let mut window = window(&folder);
    meanwhile(&mut window, || {
        let mut agent = agent(&folder);
        run(
            &mut agent,
            "object.create",
            r#"{"name": "Kept", "at": [0, 0, 0]}"#,
        );
        run(&mut agent, "level.save", "{}");
        run(
            &mut agent,
            "object.create",
            r#"{"name": "Lost", "at": [0, 0, 0]}"#,
        );
    });
    let mut agent = agent(&folder);
    assert!(agent.in_window());
    drop(window);
    let why = refused(
        &mut agent,
        "object.create",
        r#"{"name": "Late", "at": [0, 0, 0]}"#,
    );
    assert!(why.contains("was closed"), "{why}");
    let all = words(&run(&mut agent, "object.list", "{}"));
    assert!(all.contains("Kept") && !all.contains("Lost"), "{all}");
    run(
        &mut agent,
        "object.create",
        r#"{"name": "Late", "at": [0, 0, 0]}"#,
    );
    assert!(agent.unsaved());
    // With work of its own it does not go into a new window, which would lose it.
    let mut window = self::window(&folder);
    run(&mut agent, "object.list", "{}");
    assert!(!agent.in_window());
    run(&mut agent, "level.save", "{}");
    // An editor stays in the thread that made it, so this one answers for itself.
    meanwhile(&mut window, || {
        let mut agent = self::agent(&folder);
        run(&mut agent, "object.list", "{}");
        assert!(agent.in_window());
    });
}

#[test]
fn a_script_from_the_command_line_works_in_the_window_unless_told_otherwise() {
    let folder = Folder::new("line");
    let mut window = window(&folder);
    let script = folder.0.join("make.luau");
    std::fs::write(
        &script,
        "return object.create({ name = arguments[1], at = {0, 0, 0} }).id",
    )
    .unwrap();
    let before = std::fs::read(folder.level()).unwrap();
    let start = |options: &[&str], name: &str| {
        let done = outside(&folder)
            .args(options)
            .args([&script, &folder.level()])
            .arg(name)
            .output()
            .unwrap();
        let wrong = String::from_utf8_lossy(&done.stderr).into_owned();
        assert!(done.status.success(), "{wrong}");
        wrong
    };
    let told = meanwhile(&mut window, || start(&[], "Here"));
    assert!(told.contains("open in a window"), "{told}");
    let told = meanwhile(&mut window, || start(&["--apart"], "There"));
    assert!(told.contains("not saved"), "{told}");
    let editor = &window.state.level_mut().unwrap().session_mut().editor;
    let named = |name: &str| editor.level().entities.values().any(|e| e.name == name);
    assert!(named("Here") && !named("There"));
    assert_eq!(editor.undo_label(), Some("Run Script (script)"));
    assert_eq!(std::fs::read(folder.level()).unwrap(), before);
}

#[test]
fn one_window_has_the_door_and_can_close_it() {
    let folder = Folder::new("door");
    let mut window = window(&folder);
    let is_open = || agent(&folder).in_window();
    assert!(meanwhile(&mut window, is_open));

    // A second window leaves the first one alone.
    let mut second = self::window(&folder);
    second.frame();
    make(&mut window, "Of the First");
    let seen = || words(&run(&mut agent(&folder), "object.list", "{}"));
    assert!(meanwhile(&mut window, seen).contains("Of the First"));
    drop(second);
    assert!(meanwhile(&mut window, seen).contains("Of the First"));

    // The person turns it off, and it stays so.
    let ask = |window: &mut Window| {
        let screen = window.state.level_mut().unwrap();
        screen
            .run_command("ask.share", &Loose::None, Step::default())
            .unwrap();
        window.frame();
    };
    ask(&mut window);
    assert!(!is_open());
    drop(window);
    let mut window = self::window(&folder);
    assert!(!is_open());
    ask(&mut window);
    assert!(meanwhile(&mut window, is_open));
    drop(window);
    assert!(!is_open());
}

#[cfg(unix)]
#[test]
fn the_socket_is_only_for_this_user() {
    use std::io::{BufRead as _, BufReader, Write as _};
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::{UnixListener, UnixStream};

    let folder = Folder::new("socket");
    let mut window = window(&folder);
    let door = folder.door().unwrap();
    let mode = std::fs::metadata(folder.doors())
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o700);

    // Nonsense is answered, or ends the talk.
    let mut lines = BufReader::new(UnixStream::connect(&door).unwrap());
    let mut answer = String::new();
    meanwhile(&mut window, || {
        lines.get_mut().write_all(b"{\"what\": 1}\n").unwrap();
        lines.read_line(&mut answer).unwrap();
        assert!(answer.contains("refused"), "{answer}");
        lines.get_mut().write_all(b"not json\n").unwrap();
        answer.clear();
        assert_eq!(lines.read_line(&mut answer).unwrap(), 0, "{answer}");
    });

    // One is left over from a window that crashed.
    drop(window);
    assert_eq!(folder.door(), None);
    drop(UnixListener::bind(&door).unwrap());
    assert!(!agent(&folder).in_window());
    let window = self::window(&folder);
    assert!(agent(&folder).in_window());

    // Others could look into this one.
    drop(window);
    std::fs::set_permissions(folder.doors(), PermissionsExt::from_mode(0o755)).unwrap();
    let window = self::window(&folder);
    assert_eq!(folder.door(), None);
    assert!(window.tree_text().contains("others can get into it"));
}
