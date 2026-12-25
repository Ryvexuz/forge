//! Several windows with one interface, on SDL's driver without a screen.
//!
//! SDL belongs to the thread that starts it, so this has its own `main` and
//! runs one case after another. Events are played into the runner the way
//! `window-input` reports them.

#[cfg(not(target_os = "linux"))]
fn main() {
    println!("runs on Linux only: SDL has a driver without a screen, Win32 has none");
}

#[cfg(target_os = "linux")]
fn main() {
    // SAFETY: nothing else runs yet that could read the environment.
    unsafe { std::env::set_var("SDL_VIDEO_DRIVER", "dummy") };
    let cases: [(&str, fn()); 17] = [
        ("a second window has its own input", cases::second_window),
        (
            "closing a window asks the application",
            cases::close_second_window,
        ),
        ("a deferred window runs by itself", cases::deferred_window),
        ("closing can be refused", cases::refuse_to_close),
        ("nothing is drawn without a reason", cases::rests),
        ("commands reach the window", cases::commands),
        ("size and scale belong to the window", cases::size_and_scale),
        (
            "a lost graphics card is replaced",
            cases::lost_graphics_card,
        ),
        ("it gives up in the end", cases::graphics_card_stays_away),
        ("a panel in its own window", cases::panel_window),
        (
            "things are dragged between windows",
            cases::carry_between_windows,
        ),
        ("full screen and always on top", cases::full_screen),
        ("selected text is offered to others", cases::selected_text),
        ("closing the window of panels", cases::close_panel_window),
        (
            "a tab is dragged between windows",
            cases::drag_between_windows,
        ),
        (
            "also where positions are unknown",
            cases::drag_between_windows_on_wayland,
        ),
        (
            "a tab let go over nothing opens a window",
            cases::drag_to_nowhere,
        ),
    ];
    for (name, case) in cases {
        case();
        println!("ok: {name}");
    }
}

#[cfg(target_os = "linux")]
mod cases {
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::{Duration, Instant};

    use studio_ui::app::{Options, Runner, Screens};
    use studio_ui::controls::button::Button;
    use studio_ui::controls::dock::{Dock, DockContent, Layout};
    use studio_ui::controls::drag;
    use studio_ui::controls::text::TextField;
    use studio_ui::egui::{
        OutputCommand, ViewportBuilder, ViewportCommand, ViewportId, WindowLevel,
    };
    use studio_ui::output::Tessellated;
    use studio_ui::software_screens::SoftwareScreens;
    use studio_ui::{Pos2, Rect, Ui, pos2};
    use window_input::events::{EventKind, MouseButton};
    use window_input::ui_window::{UiWindow, UiWindowOptions};

    fn runner() -> Runner<SoftwareScreens> {
        runner_with(SoftwareScreens::keeping_pictures())
    }

    fn runner_with<S: Screens + 'static>(screens: S) -> Runner<S> {
        Runner::new("Main", options(), screens).unwrap()
    }

    fn options() -> Options {
        Options {
            window: UiWindowOptions {
                size: (400, 300),
                ..UiWindowOptions::default()
            },
            screen_reader: false,
            ..Options::default()
        }
    }

    /// Runs frames until nothing is waiting.
    fn settle<S: Screens + 'static>(runner: &mut Runner<S>, app: &mut dyn FnMut(&mut Ui)) -> bool {
        let end = Instant::now() + Duration::from_millis(400);
        while Instant::now() < end {
            if !runner.step(app).unwrap() {
                return false;
            }
            std::thread::sleep(Duration::from_millis(4));
        }
        true
    }

    fn click<S: Screens + 'static>(runner: &mut Runner<S>, id: ViewportId, at: Rect) {
        let (x, y) = (at.center().x as i32, at.center().y as i32);
        runner.play(id, &EventKind::MouseMove { x, y });
        for down in [true, false] {
            let button = MouseButton::Left;
            runner.play(id, &EventKind::MouseButton { button, down, x, y });
        }
    }

    #[derive(Default)]
    struct State {
        open: bool,
        main_text: String,
        other_text: String,
        main_field: Option<Rect>,
        other_field: Option<Rect>,
        open_button: Option<Rect>,
    }

    fn other() -> ViewportId {
        ViewportId::from_hash_of("other")
    }

    fn two_windows(ui: &mut Ui, state: &mut State) {
        let button = ui.add(Button::new("Open"));
        state.open_button = Some(button.rect);
        if button.clicked() {
            state.open = true;
        }
        let field = TextField::new("Main").show(ui, &mut state.main_text);
        state.main_field = Some(field.response.rect);
        if state.open {
            let builder = ViewportBuilder::default()
                .with_title("Other")
                .with_inner_size([260.0, 120.0]);
            ui.ctx().show_viewport_immediate(other(), builder, |ui, _| {
                let field = TextField::new("Other").show(ui, &mut state.other_text);
                state.other_field = Some(field.response.rect);
                if ui.input(|input| input.viewport().close_requested()) {
                    state.open = false;
                }
            });
        }
    }

    pub fn second_window() {
        let mut runner = runner();
        let mut state = State::default();
        settle(&mut runner, &mut |ui| two_windows(ui, &mut state));
        assert_eq!(runner.windows(), [ViewportId::ROOT]);
        let picture = runner.with_screens(|s| s.pictures[&ViewportId::ROOT].clone());
        assert_eq!((picture.width, picture.height), (400, 300));

        click(&mut runner, ViewportId::ROOT, state.open_button.unwrap());
        settle(&mut runner, &mut |ui| two_windows(ui, &mut state));
        assert_eq!(runner.windows().len(), 2);
        let picture = runner.with_screens(|s| s.pictures[&other()].clone());
        assert_eq!((picture.width, picture.height), (260, 120));

        // Typing goes to the field of the window it was typed into.
        click(&mut runner, other(), state.other_field.unwrap());
        settle(&mut runner, &mut |ui| two_windows(ui, &mut state));
        runner.play(other(), &EventKind::Text("second".into()));
        settle(&mut runner, &mut |ui| two_windows(ui, &mut state));
        assert_eq!(state.other_text, "second");
        assert_eq!(state.main_text, "");

        click(&mut runner, ViewportId::ROOT, state.main_field.unwrap());
        settle(&mut runner, &mut |ui| two_windows(ui, &mut state));
        runner.play(ViewportId::ROOT, &EventKind::Text("first".into()));
        settle(&mut runner, &mut |ui| two_windows(ui, &mut state));
        assert_eq!(state.main_text, "first");
        assert_eq!(state.other_text, "second");
    }

    pub fn close_second_window() {
        let mut runner = runner();
        let mut state = State {
            open: true,
            ..State::default()
        };
        settle(&mut runner, &mut |ui| two_windows(ui, &mut state));
        assert_eq!(runner.windows().len(), 2);
        runner.play(other(), &EventKind::Close);
        let going_on = settle(&mut runner, &mut |ui| two_windows(ui, &mut state));
        assert!(going_on, "the main window stays");
        assert!(!state.open);
        assert_eq!(runner.windows(), [ViewportId::ROOT]);

        // It can be opened again.
        state.open = true;
        runner.context().request_repaint();
        settle(&mut runner, &mut |ui| two_windows(ui, &mut state));
        assert_eq!(runner.windows().len(), 2);
    }

    pub fn deferred_window() {
        let mut runner = runner();
        let main_frames = Rc::new(RefCell::new(0));
        let own_frames = Arc::new(AtomicU32::new(0));
        let mut app = {
            let (main_frames, own_frames) = (main_frames.clone(), own_frames.clone());
            move |ui: &mut Ui| {
                *main_frames.borrow_mut() += 1;
                let own_frames = own_frames.clone();
                let builder = ViewportBuilder::default().with_inner_size([200.0, 100.0]);
                ui.ctx()
                    .show_viewport_deferred(other(), builder, move |ui, _| {
                        own_frames.fetch_add(1, Ordering::Relaxed);
                        ui.label("By itself");
                    });
            }
        };
        settle(&mut runner, &mut app);
        assert_eq!(runner.windows().len(), 2);
        assert!(own_frames.load(Ordering::Relaxed) > 0);

        let (main_before, own_before) = (*main_frames.borrow(), own_frames.load(Ordering::Relaxed));
        runner.play(other(), &EventKind::MouseMove { x: 20, y: 20 });
        settle(&mut runner, &mut app);
        assert!(own_frames.load(Ordering::Relaxed) > own_before);
        assert_eq!(*main_frames.borrow(), main_before, "the main window rests");
    }

    pub fn refuse_to_close() {
        let mut runner = runner();
        let mut unsaved = true;
        let mut asked = 0;
        let mut app = |ui: &mut Ui, unsaved: bool| {
            if ui.input(|input| input.viewport().close_requested()) {
                asked += 1;
                if unsaved {
                    ui.ctx().send_viewport_cmd(ViewportCommand::CancelClose);
                }
            }
        };
        assert!(settle(&mut runner, &mut |ui| app(ui, unsaved)));
        runner.play(ViewportId::ROOT, &EventKind::Close);
        assert!(settle(&mut runner, &mut |ui| app(ui, unsaved)));
        unsaved = false;
        runner.play(ViewportId::ROOT, &EventKind::Close);
        assert!(!settle(&mut runner, &mut |ui| app(ui, unsaved)));
        assert_eq!(asked, 2);
    }

    pub fn rests() {
        let mut runner = runner();
        let mut frames = 0;
        settle(&mut runner, &mut |_| frames += 1);
        let before = frames;
        settle(&mut runner, &mut |_| frames += 1);
        assert_eq!(frames, before);

        // It wakes up for the time a window asked for, not earlier.
        let wait = Duration::from_millis(80);
        runner.context().request_repaint_after(wait);
        let start = Instant::now();
        while frames == before {
            runner.sleep();
            runner.step(&mut |_| frames += 1).unwrap();
            assert!(start.elapsed() < Duration::from_secs(2));
        }
        assert!(start.elapsed() >= wait - Duration::from_millis(5));

        // Another thread can wake it out of a long sleep.
        let ctx = runner.context().clone();
        let before = frames;
        settle(&mut runner, &mut |_| ());
        let waker = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            ctx.request_repaint();
        });
        let start = Instant::now();
        while frames == before {
            runner.sleep();
            runner.step(&mut |_| frames += 1).unwrap();
        }
        assert!(start.elapsed() < Duration::from_millis(700));
        waker.join().unwrap();
    }

    pub fn commands() {
        let mut runner = runner();
        let mut sent = false;
        settle(&mut runner, &mut |ui| {
            if !sent {
                sent = true;
                ui.ctx()
                    .send_viewport_cmd(ViewportCommand::InnerSize([500.0, 350.0].into()));
                ui.ctx().copy_text("copied".into());
                ui.ctx()
                    .open_url(studio_ui::egui::OpenUrl::new_tab("https://example.org"));
            }
        });
        let picture = runner.with_screens(|s| s.pictures[&ViewportId::ROOT].clone());
        assert_eq!((picture.width, picture.height), (500, 350));
        let text = runner.with_window(ViewportId::ROOT, |window| window.clipboard_text());
        assert_eq!(text, Some(Some("copied".into())));
        let commands = runner.take_commands();
        assert!(
            matches!(&commands[..], [OutputCommand::OpenUrl(open)] if open.url == "https://example.org"),
            "{commands:?}"
        );
        assert_eq!(runner.take_problems(), Vec::<String>::new());
    }

    pub fn full_screen() {
        let mut runner = runner();
        let mut told = None;
        let app = |ui: &mut Ui, wanted: &mut Option<bool>, told: &mut Option<bool>| {
            if let Some(on) = wanted.take() {
                let level = if on {
                    WindowLevel::AlwaysOnTop
                } else {
                    WindowLevel::Normal
                };
                for command in [
                    ViewportCommand::Fullscreen(on),
                    ViewportCommand::WindowLevel(level),
                ] {
                    ui.ctx().send_viewport_cmd(command);
                }
                ui.request_repaint_after(Duration::from_millis(50));
            }
            *told = ui.input(|input| input.viewport().fullscreen);
        };
        for on in [true, false] {
            let mut wanted = Some(on);
            runner.play(ViewportId::ROOT, &EventKind::MouseMove { x: 5, y: 5 });
            settle(&mut runner, &mut |ui| app(ui, &mut wanted, &mut told));
            assert_eq!(told, Some(on));
            let full = runner.with_window(ViewportId::ROOT, |window| window.is_full_screen());
            assert_eq!(full, Some(on));
            // The display of this test has no windows above others. The
            // application hears about that once.
            assert_eq!(runner.take_problems().len(), usize::from(on));
        }
    }

    pub fn selected_text() {
        let mut runner = runner();
        let mut text = "take this".to_owned();
        let mut field = None;
        let mut app = |ui: &mut Ui| {
            field = Some(TextField::new("Name").show(ui, &mut text).response.rect);
        };
        settle(&mut runner, &mut app);
        let rect = field.expect("shown");
        let mut app = |ui: &mut Ui| {
            TextField::new("Name").show(ui, &mut text);
        };
        // A double click selects a word.
        click(
            &mut runner,
            ViewportId::ROOT,
            rect.with_max_x(rect.left() + 20.0),
        );
        click(
            &mut runner,
            ViewportId::ROOT,
            rect.with_max_x(rect.left() + 20.0),
        );
        settle(&mut runner, &mut app);
        let offered = runner.with_window(ViewportId::ROOT, |window| window.selected_text());
        assert_eq!(offered, Some(Some("take".into())));
    }

    pub fn size_and_scale() {
        let mut runner = runner();
        let mut seen = (0.0, 0.0);
        let mut look = |ui: &mut Ui| {
            seen = (ui.ctx().pixels_per_point(), ui.ctx().content_rect().width());
        };
        settle(&mut runner, &mut look);
        runner.play(ViewportId::ROOT, &EventKind::Scale { factor: 2.0 });
        settle(&mut runner, &mut look);
        assert_eq!(seen, (2.0, 200.0));
    }

    /// Draws like the others until its graphics card "fails". It then needs
    /// some attempts to come back.
    struct Fragile {
        inner: SoftwareScreens,
        lost: bool,
        failures_left: u32,
        restarts: Vec<Vec<ViewportId>>,
        shown: u32,
    }

    impl Fragile {
        fn new() -> Self {
            Self {
                inner: SoftwareScreens::default(),
                lost: false,
                failures_left: 0,
                restarts: Vec::new(),
                shown: 0,
            }
        }
    }

    impl Screens for Fragile {
        fn show(
            &mut self,
            id: ViewportId,
            window: &UiWindow,
            size: [u32; 2],
            frame: Tessellated,
        ) -> Result<bool, String> {
            assert!(!self.lost, "drew without a graphics card");
            self.shown += 1;
            self.inner.show(id, window, size, frame)
        }

        fn skip(&mut self, frame: Tessellated) {
            self.inner.skip(frame);
        }

        fn close(&mut self, id: ViewportId) {
            self.inner.close(id);
        }

        fn lost(&self) -> Option<String> {
            self.lost.then(|| "a test took it away".into())
        }

        fn restart(&mut self, windows: &[(ViewportId, &UiWindow)]) -> Result<(), String> {
            self.restarts
                .push(windows.iter().map(|(id, _)| *id).collect());
            if self.failures_left > 0 {
                self.failures_left -= 1;
                return Err("not ready".into());
            }
            self.lost = false;
            Ok(())
        }
    }

    pub fn lost_graphics_card() {
        let mut runner = runner_with(Fragile::new());
        let mut state = State {
            open: true,
            ..State::default()
        };
        settle(&mut runner, &mut |ui| two_windows(ui, &mut state));
        click(&mut runner, other(), state.other_field.unwrap());
        settle(&mut runner, &mut |ui| two_windows(ui, &mut state));
        runner.play(other(), &EventKind::Text("be".into()));
        settle(&mut runner, &mut |ui| two_windows(ui, &mut state));

        let shown = runner.with_screens(|screens| {
            screens.lost = true;
            screens.failures_left = 2;
            screens.shown
        });
        // Typed while there is nothing to draw with.
        runner.play(other(), &EventKind::Text("fore".into()));
        assert!(runner.step(&mut |ui| two_windows(ui, &mut state)).unwrap());
        assert_eq!(state.other_text, "be", "the frame waits");
        for _ in 0..3 {
            settle(&mut runner, &mut |ui| two_windows(ui, &mut state));
        }
        // The field still had the keyboard and the text before it.
        assert_eq!(state.other_text, "before");
        assert_eq!(runner.windows().len(), 2);
        runner.with_screens(|screens| {
            assert_eq!(screens.restarts, vec![vec![ViewportId::ROOT, other()]; 3]);
            assert!(screens.shown >= shown + 2, "both windows are drawn again");
        });
        let problems = runner.take_problems();
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("a test took it away"));
    }

    pub fn graphics_card_stays_away() {
        let mut runner = runner_with(Fragile::new());
        settle(&mut runner, &mut |_| ());
        runner.with_screens(|screens| {
            screens.lost = true;
            screens.failures_left = u32::MAX;
        });
        let start = Instant::now();
        let error = loop {
            match runner.step(&mut |_| ()) {
                Ok(true) => runner.sleep(),
                Ok(false) => panic!("the window closed"),
                Err(error) => break error,
            }
            assert!(start.elapsed() < Duration::from_secs(60));
        };
        assert!(error.contains("a test took it away"), "{error}");
        assert_eq!(runner.with_screens(|screens| screens.restarts.len()), 7);
    }

    /// Panels that remember where they were drawn.
    #[derive(Default)]
    struct Panels {
        drawn: std::collections::HashMap<String, (ViewportId, Rect)>,
        presses: u32,
        closed: Vec<String>,
        commits: u32,
    }

    impl DockContent for Panels {
        fn title(&self, panel: &str) -> String {
            panel.to_owned()
        }
        fn show(&mut self, ui: &mut Ui, panel: &str) {
            let place = (ui.ctx().viewport_id(), ui.max_rect());
            self.drawn.insert(panel.to_owned(), place);
            if ui.add(Button::new("Press")).clicked() {
                self.presses += 1;
            }
        }
        fn can_close(&self, panel: &str) -> bool {
            panel != "view"
        }
    }

    struct Bench {
        runner: Runner<SoftwareScreens>,
        dock: Dock,
        panels: Panels,
    }

    impl Bench {
        fn new(options: Options) -> Self {
            let layout = Layout::row([
                (1.0, Layout::tabs(["view", "code"])),
                (1.0, Layout::tabs(["list"])),
            ]);
            let mut bench = Self {
                runner: Runner::new("Main", options, SoftwareScreens::default()).unwrap(),
                dock: Dock::new("bench", layout),
                panels: Panels::default(),
            };
            bench.move_window(ViewportId::ROOT, 40, 60);
            bench.settle();
            bench
        }

        fn move_window(&self, id: ViewportId, x: i32, y: i32) {
            self.runner
                .with_window(id, |window| window.set_position(x, y))
                .unwrap();
        }

        fn settle(&mut self) {
            let (dock, panels) = (&mut self.dock, &mut self.panels);
            self.runner.context().request_repaint();
            settle(&mut self.runner, &mut |ui| {
                let out = dock.show(ui, panels);
                panels.closed.extend(out.closed);
                panels.commits += u32::from(out.edit.committed);
            });
        }

        fn window_of(&self, panel: &str) -> ViewportId {
            self.panels.drawn[panel].0
        }

        /// The middle of a panel, and of the first tab above it.
        fn middle(&self, panel: &str) -> Pos2 {
            self.panels.drawn[panel].1.center()
        }

        fn first_tab(&self, panel: &str) -> Pos2 {
            self.panels.drawn[panel].1.left_top() + studio_ui::vec2(20.0, -12.0)
        }

        fn arrangement(&self) -> (Vec<String>, Vec<Vec<String>>) {
            let names = |layout: &Layout| -> Vec<String> {
                layout.panels().into_iter().map(str::to_owned).collect()
            };
            (
                self.dock.layout().as_ref().map(names).unwrap_or_default(),
                self.dock
                    .windows()
                    .iter()
                    .map(|window| names(&window.layout))
                    .collect(),
            )
        }

        fn drag_to(&mut self, id: ViewportId, from: Pos2, to: Pos2) {
            let at = |pos: Pos2| (pos.x as i32, pos.y as i32);
            let ((x, y), button) = (at(from), MouseButton::Left);
            self.runner.play(id, &EventKind::MouseMove { x, y });
            self.settle();
            let down = true;
            let press = EventKind::MouseButton { button, down, x, y };
            self.runner.play(id, &press);
            self.settle();
            for step in 1..=4 {
                let (x, y) = at(from + (to - from) * (step as f32 / 4.0));
                self.runner.play(id, &EventKind::MouseMove { x, y });
                self.settle();
            }
        }

        fn let_go(&mut self, id: ViewportId, at: Pos2) {
            let (x, y) = (at.x as i32, at.y as i32);
            let (button, down) = (MouseButton::Left, false);
            let release = EventKind::MouseButton { button, down, x, y };
            self.runner.play(id, &release);
        }
    }

    fn list(names: &[&str]) -> Vec<String> {
        names.iter().map(|&name| name.to_owned()).collect()
    }

    pub fn panel_window() {
        let mut bench = Bench::new(options());
        assert_eq!(bench.runner.windows().len(), 1);
        bench.dock.float("list");
        bench.settle();
        assert_eq!(bench.runner.windows().len(), 2);
        assert_eq!(
            bench.arrangement(),
            (list(&["view", "code"]), vec![list(&["list"])])
        );
        // It works like before, in its own window.
        let id = bench.window_of("list");
        assert_ne!(id, ViewportId::ROOT);
        let button = bench.panels.drawn["list"].1.left_top() + studio_ui::vec2(20.0, 12.0);
        click(
            &mut bench.runner,
            id,
            Rect::from_center_size(button, studio_ui::vec2(2.0, 2.0)),
        );
        bench.settle();
        assert_eq!(bench.panels.presses, 1);
        // Where a person puts it is where it opens again.
        bench.move_window(id, 520, 200);
        bench
            .runner
            .with_window(id, |window| window.set_size((300, 260)));
        bench.settle();
        let window = &bench.dock.windows()[0];
        assert_eq!(window.position, Some([520.0, 200.0]));
        assert_eq!(window.size, [300.0, 260.0]);
        let saved = bench.dock.save();
        drop(bench);

        let mut bench = Bench::new(options());
        bench.dock.restore(&saved, |_| true).unwrap();
        bench.settle();
        let id = bench.window_of("list");
        let place = bench
            .runner
            .with_window(id, |window| (window.position(), window.size()));
        assert_eq!(place, Some((Some((520, 200)), (300, 260))));
        bench.dock.put_back("list");
        bench.settle();
        assert_eq!(bench.runner.windows(), [ViewportId::ROOT]);
        assert_eq!(bench.window_of("list"), ViewportId::ROOT);
    }

    pub fn close_panel_window() {
        let mut bench = Bench::new(options());
        for panel in ["list", "view"] {
            bench.dock.float(panel);
        }
        bench.settle();
        assert_eq!(bench.runner.windows().len(), 3);
        for panel in ["list", "view"] {
            let id = bench.window_of(panel);
            bench.runner.play(id, &EventKind::Close);
            bench.settle();
        }
        assert_eq!(bench.runner.windows(), [ViewportId::ROOT]);
        assert_eq!(bench.panels.closed, ["list"]);
        // What can not be closed is back in the main window.
        assert_eq!(bench.arrangement(), (list(&["view", "code"]), vec![]));
    }

    /// Takes "code" out, then drags "list" from the main window into its window
    /// and back again.
    pub fn drag_between_windows() {
        let mut bench = Bench::new(options());
        bench.dock.float("code");
        bench.settle();
        let other = bench.window_of("code");
        bench.move_window(other, 540, 100);
        bench.settle();
        let commits = bench.panels.commits;

        // A place in the other window, as the main window counts it.
        let shift = studio_ui::vec2(500.0, 40.0);
        let to = bench.middle("code") + shift;
        let from = bench.first_tab("list");
        bench.drag_to(ViewportId::ROOT, from, to);
        bench.let_go(ViewportId::ROOT, to);
        bench.settle();
        assert_eq!(
            bench.arrangement(),
            (list(&["view"]), vec![list(&["code", "list"])])
        );
        assert_eq!(bench.panels.commits, commits + 1);
        assert_eq!(bench.window_of("list"), other);

        // Back, to the left half of the view.
        let from = bench.first_tab("code");
        let view = bench.panels.drawn["view"].1;
        let to = pos2(view.left() + 20.0, view.center().y) - shift;
        bench.drag_to(other, from, to);
        bench.let_go(other, to);
        bench.settle();
        assert_eq!(
            bench.arrangement(),
            (list(&["code", "view"]), vec![list(&["list"])])
        );
    }

    /// Where no window knows its position the drop waits for the window that
    /// gets the pointer next.
    pub fn drag_between_windows_on_wayland() {
        let mut bench = Bench::new(Options {
            window_positions: false,
            ..options()
        });
        bench.dock.float("code");
        bench.settle();
        let other = bench.window_of("code");
        assert_eq!(bench.dock.windows()[0].position, None);

        let from = bench.first_tab("code");
        let outside = pos2(-200.0, 40.0);
        bench.drag_to(other, from, outside);
        bench.let_go(other, outside);
        bench.runner.play(other, &EventKind::PointerLeft);
        let (x, y) = {
            let at = bench.middle("list");
            (at.x as i32, at.y as i32)
        };
        bench
            .runner
            .play(ViewportId::ROOT, &EventKind::MouseMove { x, y });
        bench.settle();
        assert_eq!(
            bench.arrangement(),
            (list(&["view", "list", "code"]), vec![])
        );
        assert_eq!(bench.runner.windows(), [ViewportId::ROOT]);
    }

    /// A window with something to take hold of and a place to drop things.
    #[derive(Default)]
    struct Desk {
        source: Option<Rect>,
        place: Option<Rect>,
        over: u32,
        dropped: Vec<u32>,
    }

    impl Desk {
        fn show(&mut self, ui: &mut Ui, thing: u32) {
            let source = ui.add(Button::new("Thing"));
            self.source = Some(source.rect);
            let source = source.interact(studio_ui::Sense::drag());
            if source.drag_started() {
                drag::carry(ui, &source, vec![thing], "A thing", None);
            }
            let size = studio_ui::vec2(100.0, 80.0);
            let (rect, place) = ui.allocate_exact_size(size, studio_ui::Sense::hover());
            self.place = Some(rect);
            if let Some(over) = drag::over(ui, &place, |it| it.items::<u32>().is_some()) {
                self.over += 1;
                if over.dropped {
                    let things = over.carried.items::<u32>().unwrap_or_default();
                    self.dropped.extend(things);
                }
            }
        }
    }

    pub fn carry_between_windows() {
        for known in [true, false] {
            let options = Options {
                window_positions: known,
                ..options()
            };
            let mut runner =
                Runner::new("Main", options, SoftwareScreens::keeping_pictures()).unwrap();
            let mut desks = [Desk::default(), Desk::default()];
            let app = |ui: &mut Ui, [main, second]: &mut [Desk; 2]| {
                main.show(ui, 1);
                let builder = ViewportBuilder::default()
                    .with_title("Other")
                    .with_inner_size([260.0, 160.0]);
                ui.ctx()
                    .show_viewport_immediate(other(), builder, |ui, _| second.show(ui, 2));
            };
            settle(&mut runner, &mut |ui| app(ui, &mut desks));
            let places = [(100, 100), (600, 100)];
            let ids = [ViewportId::ROOT, other()];
            for (id, (x, y)) in ids.into_iter().zip(places) {
                runner.with_window(id, |window| window.set_position(x, y));
            }
            settle(&mut runner, &mut |ui| app(ui, &mut desks));

            for (from, to) in [(0, 1), (1, 0)] {
                let start = desks[from].source.unwrap().center();
                let end = desks[to].place.unwrap().center();
                // The target, as the window the drag began in counts it.
                let shift = (places[to].0 - places[from].0) as f32;
                let away = if known {
                    end + studio_ui::vec2(shift, 0.0)
                } else {
                    pos2(-300.0, -50.0)
                };
                let whole = |at: Pos2| (at.x.round() as i32, at.y.round() as i32);
                let button = |down: bool, at: Pos2| {
                    let (x, y) = whole(at);
                    let button = MouseButton::Left;
                    EventKind::MouseButton { button, down, x, y }
                };
                let (x, y) = whole(start);
                runner.play(ids[from], &EventKind::MouseMove { x, y });
                runner.play(ids[from], &button(true, start));
                settle(&mut runner, &mut |ui| app(ui, &mut desks));
                for part in [0.1, 0.5, 1.0] {
                    let (x, y) = whole(start + (away - start) * part);
                    runner.play(ids[from], &EventKind::MouseMove { x, y });
                    settle(&mut runner, &mut |ui| app(ui, &mut desks));
                }
                assert_eq!(desks[to].over > 0, known, "seen before it is let go");
                runner.play(ids[from], &button(false, away));
                if !known {
                    runner.play(ids[from], &EventKind::PointerLeft);
                    let (x, y) = whole(end);
                    runner.play(ids[to], &EventKind::MouseMove { x, y });
                }
                settle(&mut runner, &mut |ui| app(ui, &mut desks));
                assert_eq!(
                    desks[to].dropped,
                    [from as u32 + 1],
                    "{from} to {to}, {known}"
                );
                assert!(desks[from].dropped.is_empty() || from == 1);
                runner.play(ids[to], &EventKind::PointerLeft);
            }
        }
    }

    pub fn drag_to_nowhere() {
        for window_positions in [true, false] {
            let mut bench = Bench::new(Options {
                window_positions,
                ..options()
            });
            let from = bench.first_tab("list");
            let to = pos2(450.0, 200.0);
            bench.drag_to(ViewportId::ROOT, from, to);
            assert_eq!(bench.runner.windows().len(), 1, "not before it is let go");
            bench.let_go(ViewportId::ROOT, to);
            bench.settle();
            assert_eq!(
                bench.arrangement(),
                (list(&["view", "code"]), vec![list(&["list"])])
            );
            if window_positions {
                // The tab stays under the pointer.
                let [x, y] = bench.dock.windows()[0].position.unwrap();
                let pointer = to + studio_ui::vec2(40.0, 60.0);
                assert!((pointer.x - x - 40.0).abs() < 2.0, "{x}");
                assert!((pointer.y - y - 13.0).abs() < 2.0, "{y}");
            }
        }
    }
}
