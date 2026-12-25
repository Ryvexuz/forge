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
    let cases: [(&str, fn()); 9] = [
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
    use studio_ui::controls::text::TextField;
    use studio_ui::egui::{OutputCommand, ViewportBuilder, ViewportCommand, ViewportId};
    use studio_ui::output::Tessellated;
    use studio_ui::software_screens::SoftwareScreens;
    use studio_ui::{Rect, Ui};
    use window_input::events::{EventKind, MouseButton};
    use window_input::ui_window::{UiWindow, UiWindowOptions};

    fn runner() -> Runner<SoftwareScreens> {
        runner_with(SoftwareScreens::keeping_pictures())
    }

    fn runner_with<S: Screens + 'static>(screens: S) -> Runner<S> {
        let options = Options {
            window: UiWindowOptions {
                size: (400, 300),
                ..UiWindowOptions::default()
            },
            screen_reader: false,
            ..Options::default()
        };
        Runner::new("Main", options, screens).unwrap()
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
}
