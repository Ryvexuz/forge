//! Levels, scripts and time: what happens in a step and in a frame.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::rc::Rc;
use std::time::{Duration, Instant};

use foundation::hash::Fnv1a64Hasher;
use game_script::{
    EntityId, Event, Fault, GameHost as _, LevelRequest, LogLevel, ScriptLimits, ScriptRuntime,
    ScriptValue,
};
use window_input::desktop::DesktopEvent;

use super::input::{ActionState, Input};
use super::models::GraphEvent;
use super::net::client::{Client, Wish};
use super::net::party::{Acting, FIRST_PLAYER, Party};
use super::net::past::Past;
use super::net::server::Server;
use super::net::{Connection, NetReport, Role};
use super::project::{LoadedLevel, Project};
use super::saves::Saves;
use super::screen::{Choice, Used};
use super::sound::SoundCommand;
use super::state::{Moment, STEP, World};

/// Steps one frame may catch up on. A computer that is slower than that plays in slow motion.
const MAX_STEPS: u32 = 8;
/// The same for a game that joined another one, where time does not wait.
const CATCH_UP: u32 = 120;
/// Time to say goodbye when the program ends.
const GOODBYE: Duration = Duration::from_millis(400);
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
    /// Whether others take part.
    pub role: Role,
}

impl Default for GameOptions {
    fn default() -> Self {
        Self {
            limits: ScriptLimits::default(),
            seed: 1,
            saves: Saves::in_memory(),
            role: Role::Alone,
        }
    }
}

/// The way to other computers.
enum Line {
    None,
    Server(Box<Server>),
    Client(Box<Client>),
}

pub struct Game {
    project: Project,
    scripts: ScriptRuntime,
    /// Script files the runtime has.
    script_files: BTreeMap<String, String>,
    world: World,
    seed: u64,
    line: Line,
    /// Real time since the start, for the network.
    clock: Duration,
    /// Time that has passed but is too short for a step.
    rest: f64,
    since_save: u32,
    /// A screen used the button that would end the game otherwise.
    back: bool,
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
            role,
        } = options;
        let level = Rc::new(project.load(&project.first)?);
        let levels = project.levels.iter();
        let levels = levels.map(|(name, level)| (name.clone(), level.as_ref().err().cloned()));
        let input = Input::new(project.input.clone());
        let (line, party) = match role {
            Role::Alone => (Line::None, Party::alone()),
            Role::Host(options) => {
                let settings = options.settings.unwrap_or(project.network);
                let (server, party) = Server::new(options, settings, &project.input)?;
                (Line::Server(Box::new(server)), party)
            }
            Role::Join(options) => {
                let (client, party) = Client::new(options)?;
                (Line::Client(Box::new(client)), party)
            }
        };
        let (mut world, scripts) =
            World::new(level.clone(), levels.collect(), input, saves, party)?;
        world.sounds.set_seed(seed);
        let mut game = Self {
            scripts: ScriptRuntime::new(limits, seed),
            script_files: BTreeMap::new(),
            world,
            project,
            seed,
            line,
            clock: Duration::ZERO,
            rest: 0.0,
            since_save: 0,
            back: false,
            quit: false,
        };
        game.add_scripts(&level)?;
        for (id, binding) in scripts {
            game.scripts.attach(id, binding);
        }
        game.begin_level()?;
        Ok(game)
    }

    /// Tells everybody about the level that has just been set up.
    fn begin_level(&mut self) -> Result<(), String> {
        if let Line::Server(server) = &mut self.line {
            server.start_round(&self.world)?;
            self.world.party.past = server.past();
        }
        let party = &self.world.party;
        if party.side.server && party.me.is_some() {
            self.scripts.player_changed(FIRST_PLAYER, true);
        }
        Ok(())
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
        for (id, binding) in self.world.enter(level, Past::default())? {
            self.scripts.attach(id, binding);
        }
        self.begin_level()
    }

    /// Goes to the start of a level. Saved values stay. In a game that joined another one, the
    /// server says where to go.
    pub fn start_level(&mut self, name: &str) -> Result<(), String> {
        if matches!(self.line, Line::Client(_)) {
            return Err("only the server can go to another level".to_owned());
        }
        self.go_to(name)
    }

    fn go_to(&mut self, name: &str) -> Result<(), String> {
        let level = if name == self.level_name() {
            self.world.level.clone()
        } else {
            Rc::new(self.project.load(name)?)
        };
        self.enter(level)
    }

    /// Tells the size of the window, which pointer positions are measured by.
    pub fn set_window(&mut self, width: usize, height: usize) {
        let size = [width.max(1) as f32, height.max(1) as f32];
        self.world.screen.set_size(size);
    }

    /// Takes an event of the window.
    pub fn event(&mut self, event: &DesktopEvent) {
        if !self.world.screen.event(event) {
            self.world.input.event(event);
        }
    }

    /// Lets `seconds` pass and gets everything ready to be drawn. Returns how many steps it took.
    pub fn frame(&mut self, seconds: f64) -> Result<u32, String> {
        self.clock += Duration::try_from_secs_f64(seconds).unwrap_or_default();
        self.receive()?;
        let passed = seconds.clamp(0.0, f64::from(MAX_STEPS) * STEP);
        let (passed, most) = match &mut self.line {
            // A client that is far behind has more to make up for.
            Line::Client(client) => (client.pace(passed, self.rest), CATCH_UP),
            _ => (passed, MAX_STEPS),
        };
        self.rest += passed;
        let mut steps = 0;
        while self.rest >= STEP {
            self.rest -= STEP;
            if steps < most {
                self.step()?;
                steps += 1;
            }
        }
        match &mut self.line {
            Line::None => {}
            Line::Server(server) => server.flush(self.clock),
            Line::Client(client) => client.flush(self.clock),
        }
        if !self.world.party.side.shows {
            // Nobody looks or listens.
            self.world.sounds.silence();
            return Ok(steps);
        }
        let part = self.part();
        if let Line::Client(client) = &mut self.line {
            client.draws(part);
        }
        self.world.moment = Moment::Frame(part);
        self.scripts.frame_update(&mut self.world, seconds);
        self.world.moment = Moment::Step;
        let quit = self.world.input.frame_state("quit");
        let back = std::mem::take(&mut self.back);
        self.quit |= quit.is_some_and(ActionState::went_down) && !back;
        self.world.input.end_frame();
        for animation in self.world.animations.values_mut() {
            animation.advance(seconds);
        }
        self.show_screens(seconds as f32);
        Ok(steps)
    }

    /// Gets menus and displays ready to be drawn.
    fn show_screens(&mut self, seconds: f32) {
        let part = self.part();
        let view = self.world.screen.has_places().then(|| self.view());
        let notice = self.notice();
        let World {
            screen, entities, ..
        } = &mut self.world;
        screen.set_notice(notice);
        let [width, height] = screen.size();
        screen.frame(seconds, |place| {
            let at = match place.entity {
                Some(id) => entities.get(id)?.drawn(part).transform_point(place.at),
                None => place.at,
            };
            view?.project(at, width / height)
        });
    }

    /// How far the picture is on the way from the step before to the last one.
    pub(super) fn part(&self) -> f32 {
        (self.rest / STEP).clamp(0.0, 1.0) as f32
    }

    /// Takes in what came from other computers.
    fn receive(&mut self) -> Result<(), String> {
        match &mut self.line {
            Line::None => {}
            Line::Server(server) => {
                server.receive(self.clock, &mut self.world, &mut self.scripts);
            }
            Line::Client(client) => {
                if let Some(Wish::Enter(name)) = client.receive(self.clock, &mut self.world) {
                    let entered = self.go_to(&name);
                    self.rest = 0.0;
                    if let Line::Client(client) = &mut self.line {
                        client.entered(&mut self.world, entered);
                    }
                }
            }
        }
        Ok(())
    }

    /// Plays one step: input, `control`, physics, the other hooks, and then the level change they
    /// asked for, if any.
    ///
    /// With other computers it takes [`Self::frame`], which also receives and sends.
    pub fn step(&mut self) -> Result<(), String> {
        if let Line::Client(client) = &mut self.line {
            let rest = self.rest;
            client.step(&mut self.world, &mut self.scripts, rest)?;
            self.step_graphs()?;
            self.world.step_feet();
            self.world.step_effects();
            self.use_screens();
            return Ok(());
        }
        self.world.begin_step();
        let mut time = self.scripts.time() + STEP;
        if let Line::Server(server) = &mut self.line {
            server.begin_step(&mut self.world, &mut self.scripts);
            time = server.time();
        }
        self.world.party.steering = true;
        for id in self.scripts.steered() {
            if let Line::Server(server) = &self.line {
                let owner = self.world.owner(id);
                self.world.party.acting = server.acting(owner, self.world.party.me);
            }
            self.scripts
                .control(&mut self.world, id, (time, STEP), false);
        }
        self.world.party.steering = false;
        self.world.party.acting = Acting::Here;
        let contacts = self.world.simulate()?;
        self.step_graphs()?;
        self.world.step_feet();
        self.world.step_effects();
        self.use_screens();
        self.scripts.fixed_update(&mut self.world, STEP, &contacts);
        self.world.party.give_up_entities();
        if let Line::Server(server) = &mut self.line {
            server.end_step(&mut self.world, &self.scripts);
        }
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

    /// Animation graphs go on, and scripts hear of what their clips mark.
    fn step_graphs(&mut self) -> Result<(), String> {
        for (id, GraphEvent { name, weight }) in self.world.step_graphs()? {
            let data = BTreeMap::from([
                ("name".to_owned(), ScriptValue::Text(name)),
                ("weight".to_owned(), ScriptValue::Number(weight.into())),
            ]);
            let event = Event {
                name: "animation".to_owned(),
                data: Some(ScriptValue::Map(data)),
                sender: None,
                everywhere: true,
            };
            self.send_event(Some(id), event);
        }
        Ok(())
    }

    /// What the player does to menus and displays reaches the scripts in the same step.
    fn use_screens(&mut self) {
        let World { screen, input, .. } = &mut self.world;
        self.back |= screen.steer(input);
        for used in screen.take_used() {
            match used {
                Used::Menu(choice) => self.choose(choice),
                Used::Script(handler, value) => self.scripts.screen_used(handler, value),
            }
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
            everywhere: false,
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

    /// What this game has to do with others.
    pub fn connection(&self) -> Connection {
        match &self.line {
            Line::None => Connection::Alone,
            Line::Server(_) => Connection::Hosting,
            Line::Client(client) => client.connection(),
        }
    }

    /// What the player should know about the connection, if there is something.
    pub fn notice(&self) -> Option<String> {
        match self.connection() {
            Connection::Joining => Some("Connecting...".to_owned()),
            Connection::Ended(why) => Some(format!("The connection has ended: {why}")),
            Connection::Alone | Connection::Hosting | Connection::Playing => None,
        }
    }

    /// Where players reach this server, and the public half of its key.
    pub fn server_address(&self) -> Option<(SocketAddr, game_net::PublicKey)> {
        match &self.line {
            Line::Server(server) => Some((server.address(), server.key())),
            _ => None,
        }
    }

    /// How the connection of a game does that joined another one.
    pub fn net_report(&self) -> Option<NetReport> {
        match &self.line {
            Line::Client(client) => Some(client.report()),
            _ => None,
        }
    }

    /// What went over the line, for all players of a server together.
    pub fn server_stats(&self) -> Option<game_net::PeerStats> {
        match &self.line {
            Line::Server(server) => Some(server.stats()),
            _ => None,
        }
    }

    #[cfg(test)]
    pub(super) fn server(&self) -> &Server {
        match &self.line {
            Line::Server(server) => server,
            _ => panic!("this is not a server"),
        }
    }

    /// Says goodbye and takes a moment for it, because it may get lost on the way. For programs
    /// that end afterwards.
    pub fn leave_and_wait(&mut self) {
        self.leave();
        let start = Instant::now();
        while start.elapsed() < GOODBYE {
            let now = self.clock + start.elapsed();
            match &mut self.line {
                Line::None => return,
                Line::Server(server) => server.fade(now),
                Line::Client(client) => client.fade(now),
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Says goodbye. Players who leave without it are expected back for a while.
    pub fn leave(&mut self) {
        match &mut self.line {
            Line::None => {}
            Line::Server(server) => server.close("the server has stopped"),
            Line::Client(client) => client.leave(),
        }
    }

    /// Whether the window should hide the mouse, keep it and report it as
    /// [`DesktopEvent::MouseMotion`].
    pub fn holds_mouse(&self) -> bool {
        self.world.screen.holds_mouse()
    }

    /// Whether the player pressed the action `quit`.
    pub fn wants_to_quit(&self) -> bool {
        self.quit
    }

    pub fn seed(&self) -> u64 {
        self.seed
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
