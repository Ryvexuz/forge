//! Levels, scripts and time: what happens in a step and in a frame.

use std::collections::BTreeMap;
use std::rc::Rc;

use foundation::hash::Fnv1a64Hasher;
use game_script::{
    EntityId, Event, Fault, GameHost as _, LevelRequest, LogLevel, ScriptLimits, ScriptRuntime,
    ScriptValue,
};
use window_input::desktop::DesktopEvent;
use window_input::events::MouseButton;

use super::input::Input;
use super::project::{LoadedLevel, Project};
use super::saves::Saves;
use super::screen::Choice;
use super::sound::SoundCommand;
use super::state::{Moment, STEP, World};

/// Steps one frame may catch up on. A computer that is slower than that plays in slow motion.
const MAX_STEPS: u32 = 8;
/// Steps between two writes of a saved game that keeps changing.
const SAVE_EVERY: u32 = 60;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Playing,
    Won(String),
    Lost(String),
}

pub struct GameOptions {
    pub limits: ScriptLimits,
    /// The same seed and input give the same game.
    pub seed: u64,
    pub saves: Saves,
}

impl Default for GameOptions {
    fn default() -> Self {
        Self {
            limits: ScriptLimits::default(),
            seed: 1,
            saves: Saves::in_memory(),
        }
    }
}

pub struct Game {
    project: Project,
    scripts: ScriptRuntime,
    /// Script files the runtime has.
    script_files: BTreeMap<String, String>,
    world: World,
    seed: u64,
    /// Time that has passed but is too short for a step.
    rest: f64,
    since_save: u32,
    /// Size of the window in pixels, for the pointer.
    window: (f32, f32),
    click: Option<Choice>,
    /// The player pressed `quit` in one of the steps.
    quit: bool,
}

impl std::fmt::Debug for Game {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Game")
            .field("world", &self.world)
            .finish_non_exhaustive()
    }
}

impl Game {
    /// Starts the first level of a project.
    pub fn new(project: Project, options: GameOptions) -> Result<Self, String> {
        let GameOptions {
            limits,
            seed,
            saves,
        } = options;
        let level = Rc::new(project.load(&project.first)?);
        let levels = project.levels.iter();
        let levels = levels.map(|(name, level)| (name.clone(), level.as_ref().err().cloned()));
        let input = Input::new(project.input.clone());
        let (world, scripts) = World::new(level.clone(), levels.collect(), input, saves)?;
        let mut game = Self {
            scripts: ScriptRuntime::new(limits, seed),
            script_files: BTreeMap::new(),
            world,
            project,
            seed,
            rest: 0.0,
            since_save: 0,
            window: (1.0, 1.0),
            click: None,
            quit: false,
        };
        game.add_scripts(&level)?;
        for (id, binding) in scripts {
            game.scripts.attach(id, binding);
        }
        Ok(game)
    }

    /// Hands new script files to the runtime, which keeps those of earlier levels.
    fn add_scripts(&mut self, level: &LoadedLevel) -> Result<(), String> {
        for (path, source) in &level.scripts {
            if self.script_files.get(path) != Some(source) {
                self.scripts
                    .add_script(path, source)
                    .map_err(|fault| fault.to_string())?;
                self.script_files.insert(path.clone(), source.clone());
            }
        }
        Ok(())
    }

    fn enter(&mut self, level: Rc<LoadedLevel>) -> Result<(), String> {
        self.scripts.restart(self.seed);
        self.add_scripts(&level)?;
        self.click = None;
        for (id, binding) in self.world.enter(level)? {
            self.scripts.attach(id, binding);
        }
        Ok(())
    }

    /// Goes to the start of a level. Saved values stay.
    pub fn start_level(&mut self, name: &str) -> Result<(), String> {
        let level = if name == self.level_name() {
            self.world.level.clone()
        } else {
            Rc::new(self.project.load(name)?)
        };
        self.enter(level)
    }

    /// Tells the size of the window, which pointer positions are measured by.
    pub fn set_window(&mut self, width: usize, height: usize) {
        self.window = (width.max(1) as f32, height.max(1) as f32);
    }

    /// Takes an event of the window.
    pub fn event(&mut self, event: &DesktopEvent) {
        self.world.input.event(event);
        let over = |world: &mut World, x: i32, y: i32| {
            world
                .screen
                .point_at(x as f32 / self.window.0, y as f32 / self.window.1)
        };
        match *event {
            DesktopEvent::MouseMove { x, y, .. } => {
                over(&mut self.world, x, y);
            }
            DesktopEvent::MouseButton {
                button: MouseButton::Left,
                down: true,
                x,
                y,
                ..
            } if over(&mut self.world, x, y) => {
                self.click = self.world.screen.accept();
            }
            _ => {}
        }
    }

    /// Lets `seconds` pass and gets everything ready to be drawn. Returns how many steps it took.
    pub fn frame(&mut self, seconds: f64) -> Result<u32, String> {
        self.rest += seconds.clamp(0.0, f64::from(MAX_STEPS) * STEP);
        let mut steps = 0;
        while self.rest >= STEP {
            self.rest -= STEP;
            if steps < MAX_STEPS {
                self.step()?;
                steps += 1;
            }
        }
        self.world.moment = Moment::Frame(self.part());
        self.scripts.frame_update(&mut self.world, seconds);
        self.world.moment = Moment::Step;
        self.world.input.end_frame();
        for animation in self.world.animations.values_mut() {
            animation.advance(seconds);
        }
        Ok(steps)
    }

    /// How far the picture is on the way from the step before to the last one.
    pub(super) fn part(&self) -> f32 {
        (self.rest / STEP) as f32
    }

    /// Plays one step: input, physics, scripts, and then the level change they asked for, if any.
    pub fn step(&mut self) -> Result<(), String> {
        let contacts = self.world.simulate()?;
        self.quit |= self.world.input.pressed("quit");
        self.use_menu();
        self.scripts.fixed_update(&mut self.world, STEP, &contacts);
        let change = self.world.change.take();
        self.since_save += 1;
        if self.world.saves.changed()
            && (self.since_save >= SAVE_EVERY || change.is_some())
            && let Err(error) = self.save()
        {
            // The values are still in memory. Later attempts may work, so the game goes on.
            self.world.log(LogLevel::Error, &error);
        }
        match change {
            Some(LevelRequest::Restart) => self.enter(self.world.level.clone()),
            Some(LevelRequest::Load(name)) => self.start_level(&name),
            _ => Ok(()),
        }
    }

    /// Whether the player asked to leave the game, with the action `quit`.
    pub fn quits(&self) -> bool {
        self.quit
    }

    fn use_menu(&mut self) {
        let input = &self.world.input;
        let by = isize::from(input.pressed("menu_down")) - isize::from(input.pressed("menu_up"));
        let accept = input.pressed("menu_accept");
        self.world.screen.move_choice(by);
        let clicked = self.click.take();
        let chosen = || self.world.screen.accept().filter(|_| accept);
        if let Some(choice) = clicked.or_else(chosen) {
            self.choose(choice);
        }
    }

    /// Tells the scripts what the player picked.
    pub fn choose(&mut self, choice: Choice) {
        let data = BTreeMap::from([
            ("menu".to_owned(), ScriptValue::Text(choice.menu)),
            (
                "choice".to_owned(),
                ScriptValue::Number(choice.number as f64),
            ),
        ]);
        let event = Event {
            name: "menu".to_owned(),
            data: Some(ScriptValue::Map(data)),
            sender: None,
        };
        self.send_event(None, event);
    }

    /// Calls `on_event` of one entity, or of all, in the next step.
    pub fn send_event(&mut self, to: Option<EntityId>, event: Event) {
        self.scripts.send_event(to, event);
    }

    /// Writes the saved game now. A game that ends should do this.
    pub fn save(&mut self) -> Result<(), String> {
        self.since_save = 0;
        self.world.saves.write()
    }

    /// The first win or loss since the level started.
    pub fn outcome(&self) -> Outcome {
        match &self.world.outcome {
            Some(LevelRequest::Win(message)) => Outcome::Won(message.clone()),
            Some(LevelRequest::Lose(message)) => Outcome::Lost(message.clone()),
            _ => Outcome::Playing,
        }
    }

    pub fn level_name(&self) -> &str {
        &self.world.level.name
    }

    pub fn project(&self) -> &Project {
        &self.project
    }

    pub fn world(&self) -> &World {
        &self.world
    }

    pub fn world_mut(&mut self) -> &mut World {
        &mut self.world
    }

    /// What went wrong in scripts since the last call. The world's log has it too.
    pub fn take_faults(&mut self) -> Vec<Fault> {
        self.scripts.take_faults()
    }

    /// What to play, stop and move since the last call.
    pub fn take_sounds(&mut self) -> Vec<SoundCommand> {
        let part = self.part();
        let World {
            sounds, entities, ..
        } = &mut self.world;
        sounds.take(|id| Some(entities.get(id)?.drawn(part).translation))
    }

    /// Two games that got the same steps and input have the same sum.
    pub fn checksum(&self) -> u64 {
        let mut hash = Fnv1a64Hasher::new();
        hash.update(&self.scripts.checksum().to_le_bytes());
        self.world.hash(&mut hash);
        hash.finish()
    }
}
