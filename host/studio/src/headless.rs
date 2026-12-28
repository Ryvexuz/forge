//! The level editor without a window: for scripts from the command line, and for agents.

use std::path::Path;
use std::time::{Duration, Instant};

use game_editor::commands::{Desk, Step};
use game_editor::session::Session;
use level_screen::{LevelScreen, Stage};
use live_link::level_document::LevelDocument;
use reflect::command::{Loose, Refusal};
use studio_ui::egui::RawInput;
use studio_ui::gpu_output::GpuOutput;
use studio_ui::output::Tessellated;
use studio_ui::software::{Image, SoftwareRenderer};
use studio_ui::{Color32, Context, Rect, Theme, pos2, vec2};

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
    time: f64,
    /// The level is a new one, in which nothing has been done yet after this step.
    empty: Option<u64>,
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
        let ctx = Context::default();
        studio_ui::install(&ctx, Theme::Dark);
        let step = screen.session().editor.last_step();
        Ok(Self {
            empty: new.then_some(step),
            screen,
            ctx,
            pictures: None,
            time: 0.0,
        })
    }

    /// Runs a command, or a script with `script.run`.
    pub fn run(&mut self, name: &str, inputs: &Loose) -> Result<Loose, Refusal> {
        let known = LevelScreen::table().get(name)?.desc();
        if known.effect == reflect::command::Effect::Asks {
            return Err(Refusal::NotNow(format!(
                "`{name}` asks somebody at the screen, and nobody is there"
            )));
        }
        self.screen.run_command(name, inputs, Step::default())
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

    /// The view of the level as a picture, and why it is less than it should be.
    pub fn picture(&mut self, size: [u32; 2]) -> Result<(Image, Option<String>), String> {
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
                return Ok((image, problem));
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
                failed = failed
                    .take()
                    .or_else(|| stage.take_problems().into_iter().next());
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
