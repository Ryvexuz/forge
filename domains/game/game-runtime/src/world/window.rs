//! Plays a game in a window until the player leaves.

use std::time::{Duration, Instant};

use gpu::scene::SceneWindow;
use gpu::{GpuError, NativeSurfaceTarget};
use window_input::desktop::{
    DesktopEvent, DesktopPlacement, DesktopWindow, DesktopWindowOptions, NativeWindowHandle,
};

use super::costs::Meter;
use super::game::{Game, GameOptions};
use super::input::INPUT_FILE;
use super::languages::LanguageChoice;
use super::looks::{Looks, keep_to};
use super::online::{Online, announce};
use super::overlay::Overlay;
use super::run::{Source, print_log};
use super::saves::{Saves, user_folder};
use super::show::Show;
use super::speaker::Speaker;

const WIDTH: usize = 1280;
const HEIGHT: usize = 720;
/// How long to wait while nothing of the window can be seen.
const HIDDEN: Duration = Duration::from_millis(50);
/// A GPU that is lost again this soon after it came back is not going to work.
const RELAPSE: Duration = Duration::from_secs(30);

/// Plays until the player quits. The saved game is the file `slot` in the user's folder for this
/// game, where the player's own `input.toml` can be, too. In the game of somebody else it gets what
/// scripts keep for this player, such as settings. With `language` it is played in that one, and the
/// player's own choice stays as it is.
pub fn play(
    source: Source<'_>,
    slot: &str,
    online: &Online,
    looks: &Looks,
    language: Option<&str>,
) -> Result<(), String> {
    let (mut project, name) = source.open(false)?;
    let folder = user_folder(|key| std::env::var_os(key), &name)?;
    let own = folder.join(INPUT_FILE);
    match std::fs::read_to_string(&own) {
        Ok(text) => project
            .input
            .apply(&text)
            .map_err(|e| format!("{}: {e}", own.display()))?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("{}: {error}", own.display())),
    }
    let mut ways = online.ways(&name, Some(&folder));
    let options = GameOptions {
        saves: Saves::open(&folder, slot)?,
        seed: seed(),
        role: online.role(&mut ways)?,
        doors: Some(Box::new(ways)),
        smooth: true,
        language: match language {
            Some(code) => LanguageChoice::just(project.languages.book.language(code)?.as_str())?,
            None => LanguageChoice::of_player(&folder),
        },
        ..GameOptions::default()
    };
    let title = project.document(&project.first)?.name.clone();
    let mut game = Game::new(project, options)?;
    if let Some(quality) = looks.quality {
        game.set_quality(quality);
    }
    if let Some(ms) = looks.gpu_ms {
        game.set_gpu_ms(ms)?;
    }
    announce(&game);
    let mut speaker = match Speaker::live() {
        Ok(speaker) => Some(speaker),
        Err(error) => {
            eprintln!("warning: there is no sound: {error}");
            None
        }
    };
    let mut display = Display::open(&title)?;
    let result = turn(&mut game, &mut display, speaker.as_mut(), looks.stats);
    // Also after an error, so that nothing the player did is lost.
    let saved = game.save();
    game.leave_and_wait();
    result.and(saved)
}

/// Different in every session. Scripts get their random numbers from it.
pub(super) fn seed() -> u64 {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    now.map_or(1, |now| now.as_nanos() as u64)
}

fn turn(
    game: &mut Game,
    display: &mut Display,
    mut speaker: Option<&mut Speaker>,
    stats: bool,
) -> Result<(), String> {
    let start = Instant::now();
    let mut last = start;
    let mut meter = stats.then(|| Meter::new(start));
    game.count_costs(stats);
    loop {
        for event in display.window.pump_events() {
            game.event(&event);
            if matches!(event, DesktopEvent::Close) {
                return Ok(());
            }
        }
        if display.window.close_requested() {
            return Ok(());
        }
        let size = display.window.drawable_size();
        if let Some((width, height)) = size {
            game.set_window(width as usize, height as usize);
        }
        let now = Instant::now();
        game.frame((now - last).as_secs_f64())?;
        if let Some(meter) = &mut meter {
            let gpu = display.take_gpu_ms();
            if let Some(text) = meter.frame(now, now - last, gpu, || game.take_costs()) {
                game.world_mut().screen_mut().show_stats(&text);
            }
        }
        last = now;
        print_log(game, "");
        // They are in the log already.
        game.take_faults();
        if game.wants_to_quit() {
            return Ok(());
        }
        display.window.hold_mouse(game.holds_mouse());
        if let Some(speaker) = &mut speaker {
            let view = game.picture().view;
            for problem in speaker.play(game, &view) {
                eprintln!("warning: {problem}");
            }
        }
        match size {
            Some(size) => display.draw(game, size, start.elapsed().as_secs_f32())?,
            None => std::thread::sleep(HIDDEN),
        }
        profiler::frame();
    }
}

struct Display {
    // Dropped first: its surface belongs to the window.
    scene: Option<SceneWindow>,
    window: DesktopWindow,
    show: Show,
    overlay: Overlay,
    reopened: Option<Instant>,
    /// What the renderer keeps to at the moment.
    gpu_ms: Option<f64>,
}

impl Display {
    fn open(title: &str) -> Result<Self, String> {
        let options = DesktopWindowOptions {
            class_name: "BroadswordGameWindow",
            use_arrow_cursor: true,
            offscreen_tool_ex_style: false,
            global_message_pump: false,
        };
        let window = DesktopWindow::open(title, WIDTH, HEIGHT, DesktopPlacement::Normal, options)?;
        let mut display = Self {
            scene: None,
            window,
            show: Show::default(),
            overlay: Overlay::default(),
            reopened: None,
            gpu_ms: None,
        };
        display
            .open_scene()
            .map_err(|e| format!("this game needs a GPU to be drawn: {e}"))?;
        display.window.allow_resize();
        Ok(display)
    }

    fn open_scene(&mut self) -> Result<(), GpuError> {
        let target = match self.window.native_handle() {
            NativeWindowHandle::Win32 { hwnd, hinstance } => {
                NativeSurfaceTarget::Win32 { hwnd, hinstance }
            }
            NativeWindowHandle::Wayland { display, surface } => {
                NativeSurfaceTarget::Wayland { display, surface }
            }
            NativeWindowHandle::Xlib {
                display,
                window,
                screen,
            } => NativeSurfaceTarget::Xlib {
                display,
                window,
                screen,
            },
        };
        let (width, height) = self
            .window
            .drawable_size()
            .unwrap_or((WIDTH as u32, HEIGHT as u32));
        // SAFETY: The handles come from a live window of this thread, and `scene` is dropped before
        // `window`: it is the first field, and a lost one is dropped before the next is opened.
        let scene = unsafe { SceneWindow::open(target, width, height)? };
        self.window.mark_gpu_surface_created();
        self.scene = Some(scene);
        self.gpu_ms = None;
        self.show.forget();
        self.overlay.forget();
        Ok(())
    }

    /// What the last measured picture cost on the GPU.
    fn take_gpu_ms(&mut self) -> Option<f64> {
        let times = self.scene.as_mut()?.renderer_mut().take_gpu_times()?;
        Some(times.total_ms)
    }

    fn draw(&mut self, game: &Game, size: (u32, u32), seconds: f32) -> Result<(), String> {
        let Some(scene) = &mut self.scene else {
            return Err("the GPU is gone".to_owned());
        };
        if self.gpu_ms != game.gpu_ms() {
            self.gpu_ms = game.gpu_ms();
            keep_to(scene.renderer_mut(), self.gpu_ms);
        }
        self.show.sync(game, scene.renderer_mut())?;
        let notes = self.show.take_notes();
        for note in notes.into_iter().chain(self.overlay.take_notes()) {
            eprintln!("warning: {note}");
        }
        let ctx = scene.renderer().context().clone();
        let format = scene.format();
        let overlay = &mut self.overlay;
        let shown = self.show.frame(&game.picture(), seconds, |frame| {
            scene.render_with(frame, size.0, size.1, |image, size| {
                overlay.draw(game, &ctx, format, image, size)
            })
        });
        let error = match shown {
            // Without an image from the compositor there is no vsync to wait for either.
            Ok(false) => {
                std::thread::sleep(HIDDEN);
                return Ok(());
            }
            Ok(true) => return Ok(()),
            Err(error) => error,
        };
        self.scene = None;
        if self.reopened.is_some_and(|at| at.elapsed() < RELAPSE) {
            return Err(format!("the GPU stopped working twice: {error}"));
        }
        eprintln!("warning: the GPU stopped working and is started again: {error}");
        self.reopened = Some(Instant::now());
        self.open_scene().map_err(|e| e.to_string())
    }
}
