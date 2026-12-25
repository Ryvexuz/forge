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
    let cases: [(&str, fn()); 7] = [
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

    use studio_ui::app::{Options, Runner};
    use studio_ui::controls::button::Button;
    use studio_ui::controls::text::TextField;
    use studio_ui::egui::{OutputCommand, ViewportBuilder, ViewportCommand, ViewportId};
    use studio_ui::software_screens::SoftwareScreens;
    use studio_ui::{Rect, Ui};
    use window_input::events::{EventKind, MouseButton};
    use window_input::ui_window::UiWindowOptions;

    fn runner() -> Runner<SoftwareScreens> {
        let options = Options {
            window: UiWindowOptions {
                size: (400, 300),
                ..UiWindowOptions::default()
            },
            screen_reader: false,
            ..Options::default()
        };
        Runner::new("Main", options, SoftwareScreens::keeping_pictures()).unwrap()
    }

    /// Runs frames until nothing is waiting.
    fn settle(runner: &mut Runner<SoftwareScreens>, app: &mut dyn FnMut(&mut Ui)) -> bool {
        let end = Instant::now() + Duration::from_millis(400);
        while Instant::now() < end {
            if !runner.step(app).unwrap() {
                return false;
            }
            std::thread::sleep(Duration::from_millis(4));
        }
        true
    }

    fn click(runner: &mut Runner<SoftwareScreens>, id: ViewportId, at: Rect) {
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
}
