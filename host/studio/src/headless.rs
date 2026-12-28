//! The level editor without a window: for scripts from the command line, and for agents.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use game_editor::commands::{Desk, Step};
use game_editor::session::Session;
use game_runtime::world::{Audience, Rehearsed, Source, rehearse_for};
use game_script::LogLevel;
use level_screen::{LevelScreen, Stage};
use live_link::level_document::LevelDocument;
use reflect::command::{Effect, Loose, Refusal};
use studio_ui::egui::RawInput;
use studio_ui::gpu_output::GpuOutput;
use studio_ui::output::Tessellated;
use studio_ui::software::{Image, SoftwareRenderer};
use studio_ui::{Color32, Context, Rect, Theme, pos2, vec2};

use crate::door::{Link, Trouble};
use crate::files::level_in;

/// How long a picture may wait for models, ground and shaders.
const PATIENCE: Duration = Duration::from_secs(60);
/// Frames until the camera, the size of the picture and what is chosen show.
const FRAMES: u32 = 4;

/// Pictures with the graphics card, or without one.
enum Pictures {
    Card(Box<(GpuOutput, Stage)>),
    /// Levels show as lines.
    Lines(SoftwareRenderer),
}

pub struct Headless {
    pub screen: LevelScreen,
    ctx: Context,
    /// Made for the first picture. Without one no graphics card is touched.
    pictures: Option<Pictures>,
    /// What the picture that is being made cannot show.
    said: Vec<String>,
    time: f64,
    /// The level is a new one, in which nothing has been done yet after this step.
    empty: Option<u64>,
    /// Where to look for a window that has the level open, and who asks.
    doors: Option<(PathBuf, &'static str)>,
    window: Option<Link>,
}

/// Commands that only look, but take long or have to do with the camera, so that a window does not
/// have to stand still for them.
const HERE: [&str; 2] = ["level.play", "level.check"];
/// These have to do with files outside of the project, which are only open to whoever started this
/// program with them. The window finds what is new in the project by itself.
const OUTSIDE: [&str; 3] = ["file.find", "file.bring_in", "game.export"];
/// Pictures that one rehearsal can show.
const MOST_PICTURES: usize = 12;

/// What was to be heard and seen in a game that was played by instructions.
#[derive(Default)]
pub struct Watched {
    pub lines: Vec<String>,
    /// The name that the instructions gave it, and the PNG file.
    pub pictures: Vec<(String, Vec<u8>)>,
}

impl Audience for Watched {
    fn hear(&mut self, level: LogLevel, line: &str) {
        const MOST: usize = 500;
        if self.lines.len() < MOST {
            self.lines.push(match level {
                LogLevel::Info => line.to_owned(),
                LogLevel::Warning => format!("warning: {line}"),
                LogLevel::Error => format!("error: {line}"),
            });
        }
    }

    fn see(&mut self, path: &Path, png: Vec<u8>) -> Result<(), String> {
        if self.pictures.len() >= MOST_PICTURES {
            return Err(format!("more than {MOST_PICTURES} pictures at once"));
        }
        self.pictures.push((path.display().to_string(), png));
        Ok(())
    }
}

impl Headless {
    /// Opens a level, or the first one of a project folder. A level that is not there yet is a new
    /// one, whose file is written when it is saved.
    pub fn open(path: &Path) -> Result<Self, String> {
        let path = level_in(path)?;
        let is_level = path.extension().is_some_and(|ending| ending == "bslevel");
        let new = !path.exists() && is_level;
        let session = if new {
            let name = path.file_stem().unwrap_or_default().to_string_lossy();
            Session::create(&path, LevelDocument::new(name))
        } else {
            Session::open(&path)
        };
        let mut screen = LevelScreen::new(session.map_err(|e| e.to_string())?);
        // Nobody looks at a window that stands still, so commands wait for what they need.
        screen.session_mut().set_patient(true);
        screen.sound = false;
        screen.show_view_only(true);
        // Whoever gets pictures wants to see the level. `view.show` brings the icons back.
        screen.show_marks(false);
        let ctx = Context::default();
        studio_ui::install(&ctx, Theme::Dark);
        let step = screen.session().editor.last_step();
        Ok(Self {
            empty: new.then_some(step),
            doors: None,
            window: None,
            screen,
            ctx,
            pictures: None,
            said: Vec::new(),
            time: 0.0,
        })
    }

    /// Runs a command, or a script with `script.run`.
    pub fn run(&mut self, name: &str, inputs: &Loose) -> Result<Loose, Refusal> {
        let known = LevelScreen::table().get(name)?.desc();
        if known.effect == Effect::Asks {
            return Err(Refusal::NotNow(format!(
                "`{name}` asks somebody at the screen, and nobody is there"
            )));
        }
        let here = known.effect == Effect::Shows
            || HERE.contains(&known.name.as_str())
            || OUTSIDE.contains(&known.name.as_str())
            || known.name.starts_with("view.");
        self.join();
        let Some(window) = &mut self.window else {
            return self.screen.run_command(name, inputs, Step::default());
        };
        let done = match here {
            true => window.follow(&mut self.screen).map(|()| None),
            false => {
                let chosen = self.screen.session().editor.selection();
                let mut chosen = chosen.iter().copied().collect();
                let done = window.run(name, inputs, &mut chosen);
                // It may be something that is not known here yet.
                if done.is_ok()
                    && !chosen.iter().eq(self.screen.session().editor.selection())
                    && let Err(Trouble::Gone) = window.follow(&mut self.screen)
                {
                    self.window = None;
                }
                self.screen.session_mut().editor.select(chosen);
                done.map(Some)
            }
        };
        match done {
            Ok(Some(answer)) => Ok(answer),
            Ok(None) => self.screen.run_command(name, inputs, Step::default()),
            Err(Trouble::Refused(problem)) => Err(problem),
            Err(Trouble::Gone) => {
                self.window = None;
                self.screen.read_again().map_err(Refusal::Failed)?;
                self.empty = None;
                Err(Refusal::NotNow(
                    "the window with the level was closed; from now on this works on the level as \
                     it was saved"
                        .to_owned(),
                ))
            }
        }
    }

    /// Works on the level in the window that has it open, now or later, instead of a copy. `who`
    /// is `agent` or `script`.
    pub fn share(&mut self, folder: PathBuf, who: &'static str) {
        self.doors = Some((folder, who));
        self.join();
    }

    fn join(&mut self) {
        // What was done to the copy here would be lost.
        if self.window.is_none()
            && let Some((folder, who)) = &self.doors
            && !self.unsaved()
            && self.unsaved_files().is_empty()
        {
            self.window = Link::to(folder, self.screen.session().path(), who);
        }
    }

    /// Whether the level is the one in a window.
    pub fn in_window(&self) -> bool {
        self.window.is_some()
    }

    /// Whether the level has changes that its file does not have.
    pub fn unsaved(&self) -> bool {
        let editor = &self.screen.session().editor;
        editor.is_dirty() && self.empty != Some(editor.last_step())
    }

    /// Other files with such changes.
    pub fn unsaved_files(&self) -> Vec<String> {
        self.screen.unsaved()
    }

    /// Plays the level by instructions as somebody at the keyboard would, and says how it went. It
    /// is played as it is now, saved or not.
    pub fn rehearse(&mut self, instructions: &str) -> (Result<Rehearsed, String>, Watched) {
        let mut watched = Watched::default();
        self.join();
        let done = self.follow().and_then(|()| {
            let session = self.screen.session_mut();
            session.files_changed();
            session.read_all();
            let project = session.to_play()?;
            rehearse_for(Source::Open(&project), instructions, &mut watched)
        });
        (done, watched)
    }

    /// Takes over what the level in the window is now.
    fn follow(&mut self) -> Result<(), String> {
        let Some(window) = &mut self.window else {
            return Ok(());
        };
        match window.follow(&mut self.screen) {
            Ok(()) => Ok(()),
            Err(Trouble::Refused(why)) => Err(why.to_string()),
            Err(Trouble::Gone) => {
                self.window = None;
                self.screen.read_again()?;
                self.empty = None;
                Ok(())
            }
        }
    }

    /// The view of the level as a picture, and why it is less than it should be.
    pub fn picture(&mut self, size: [u32; 2]) -> Result<(Image, Option<String>), String> {
        self.said.clear();
        let mut problem = None;
        if self.pictures.is_none() {
            let card = GpuOutput::without_window()
                .and_then(|output| Ok((Stage::patient(&output)?, output)));
            self.pictures = Some(match card {
                Ok((stage, output)) => Pictures::Card(Box::new((output, stage))),
                Err(error) => {
                    problem = Some(format!(
                        "There is no usable graphics card, so the level shows as lines: {error}"
                    ));
                    Pictures::Lines(SoftwareRenderer::new(Color32::BLACK))
                }
            });
        }
        self.join();
        self.follow()?;
        // Whoever asks for a picture may have changed files in ways of their own.
        self.screen.session_mut().files_changed();
        if !self.screen.session_mut().read_all() {
            problem = Some("Some files of the level are still being read.".to_owned());
        }
        let begin = Instant::now();
        let mut frames = 0;
        loop {
            let (image, waits) = self.frame(size)?;
            frames += 1;
            let late = begin.elapsed() > PATIENCE;
            if frames >= FRAMES && (!waits || late) {
                if late && waits {
                    problem = Some("The picture is not finished yet; look again.".to_owned());
                }
                let said = std::mem::take(&mut self.said);
                let all: Vec<_> = problem.into_iter().chain(said).collect();
                return Ok((image, (!all.is_empty()).then(|| all.join("\n"))));
            }
            if waits {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }

    /// One frame, and whether the next one will show more.
    fn frame(&mut self, size: [u32; 2]) -> Result<(Image, bool), String> {
        self.time += 1.0 / 60.0;
        let sides = size.map(|side| side as f32);
        let raw = RawInput {
            screen_rect: Some(Rect::from_min_size(
                pos2(0.0, 0.0),
                vec2(sides[0], sides[1]),
            )),
            time: Some(self.time),
            ..RawInput::default()
        };
        let Self {
            screen,
            ctx,
            pictures,
            said,
            ..
        } = self;
        let mut failed = None;
        let mut waits = screen.session().loading() > 0;
        let picture = match pictures {
            Some(Pictures::Card(card)) => card.1.picture(),
            _ => None,
        };
        let mut out = ctx.run_ui(raw, |ui| {
            let out = screen.show(ui, picture);
            if let Some(Pictures::Card(card)) = pictures {
                let (output, stage) = &mut **card;
                if let Err(error) = stage.draw(output, screen, out.picture) {
                    failed = Some(error);
                }
                // One thing that cannot be shown is no reason to show nothing.
                for problem in stage.take_problems() {
                    if !said.contains(&problem) {
                        said.push(problem);
                    }
                }
                waits |= stage.is_sharpening();
            }
        });
        if let Some(error) = failed {
            return Err(error);
        }
        let frame = Tessellated::from_output(ctx, &mut out);
        let image = match pictures {
            Some(Pictures::Card(card)) => card.0.image(frame, size)?,
            Some(Pictures::Lines(renderer)) => {
                let Ok(()) = frame.draw(renderer, size);
                renderer.image.clone()
            }
            None => return Err("there is nothing to draw with".to_owned()),
        };
        Ok((image, waits))
    }
}
