//! Levels, scripts and time: what happens in a step and in a frame.

use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use foundation::hash::Fnv1a64Hasher;
use game_script::{
    EntityId, Event, Fault, GameHost as _, LevelRequest, LogLevel, ReloadReport, ScriptLimits,
    ScriptRuntime, ScriptValue, WordHost as _,
};
use gpu::scene::{Quality, Smoothing};
use threads::Pool;
use window_input::desktop::DesktopEvent;

use super::costs::{CostReport, Costs, Lap};
use super::crew::Task;
use super::input::{ActionState, Input};
use super::languages::{LanguageChoice, Spoken, engine_text};
use super::looks::{self, Blurs};
use super::meet::{Company, Doors, Meet};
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
use super::state::{Moment, STEP, Setup, World};
use super::stream::start_scripts;
use super::walk::Tiles;

/// Steps one frame may catch up on. A computer that is slower than that plays in slow motion.
const MAX_STEPS: u32 = 8;
/// The same for a game that joined another one, where time does not wait.
const CATCH_UP: u32 = 120;
/// Time to say goodbye, because that may get lost on the way.
pub(super) const GOODBYE: Duration = Duration::from_millis(400);
/// Players hear of a server that says nothing for this long.
const SILENT: Duration = Duration::from_secs(2);
/// Steps between two writes of a saved game that keeps changing.
const SAVE_EVERY: u32 = 60;
/// The same with a level that is remembered, which is more work.
const REMEMBER_EVERY: u32 = 600;
/// Parts of a step whose share for the ground is known by itself.
const NETWORK: &str = "network, with the scripts that it calls";
const LOADING: &str = "loading of parts";
const GROUND: &str = "ground to stand on";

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
    /// For a level that is loaded in parts: whether the game goes on while files far away are
    /// still being read, as somebody who plays wants it. Without it the game waits for them, so
    /// that it does not depend on how fast the computer is.
    pub smooth: bool,
    /// Who computes what a step waits for. The game is the same with any number of threads.
    pub pool: Pool,
    /// Lets scripts host and join while the game runs.
    pub doors: Option<Box<dyn Doors>>,
    /// What the player reads. Without a choice that is the language the texts are written in
    /// first.
    pub language: LanguageChoice,
    /// Who may stop the scripts.
    #[cfg(feature = "debugger")]
    pub debugger: Option<Rc<game_script::debug::Debugger>>,
}

impl Default for GameOptions {
    fn default() -> Self {
        Self {
            limits: ScriptLimits::default(),
            seed: 1,
            saves: Saves::in_memory(),
            role: Role::Alone,
            smooth: false,
            pool: Pool::shared(),
            doors: None,
            language: LanguageChoice::default(),
            #[cfg(feature = "debugger")]
            debugger: None,
        }
    }
}

/// The way to other computers.
#[derive(Default)]
pub(super) enum Line {
    #[default]
    None,
    Server(Box<Server>),
    Client(Box<Client>),
}

pub struct Game {
    pub(super) project: Project,
    pub(super) scripts: ScriptRuntime,
    /// Script files the runtime has.
    script_files: BTreeMap<String, String>,
    /// Those that were replaced while the game ran. They count instead of what levels say.
    replaced: BTreeSet<String>,
    pub(super) world: World,
    seed: u64,
    pub(super) line: Line,
    /// When the line began, by the clock.
    pub(super) line_since: Duration,
    pub(super) company: Company,
    /// Real time since the start, for the network.
    pub(super) clock: Duration,
    /// Time that has passed but is too short for a step.
    rest: f64,
    /// Real time for menus that is too short for a step, while the game's own time is slower.
    still: f64,
    since_save: u32,
    /// A screen used the button that would end the game otherwise.
    back: bool,
    costs: Option<Costs>,
    /// The next level while it is being read, in a game that goes on meanwhile.
    loading: Option<Task<Result<LoadedLevel, String>>>,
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
            smooth,
            pool,
            doors,
            language,
            #[cfg(feature = "debugger")]
            debugger,
        } = options;
        let spoken = Spoken::new(project.languages.clone(), language);
        let files = Arc::new(project.files_in(&spoken.first()));
        let linked = !matches!(role, Role::Alone);
        let level = project.loader(&project.first, files.clone(), linked)?;
        let level = Rc::new(level.run()?);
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
        let setup = Setup {
            levels: levels.collect(),
            input,
            saves,
            party,
            files,
            crew: Arc::default(),
            smooth,
            seed,
            pool,
            meet: Meet::new(doors),
            spoken,
            tiles: Tiles::of(&project.root),
        };
        let (world, scripts) = World::new(level.clone(), setup)?;
        let mut game = Self {
            scripts: ScriptRuntime::new(limits, seed),
            script_files: BTreeMap::new(),
            replaced: BTreeSet::new(),
            world,
            project,
            seed,
            line,
            line_since: Duration::ZERO,
            company: Company::default(),
            clock: Duration::ZERO,
            rest: 0.0,
            still: 0.0,
            since_save: 0,
            back: false,
            costs: None,
            loading: None,
        };
        #[cfg(feature = "debugger")]
        if let Some(debugger) = debugger {
            game.scripts.set_debugger(debugger);
        }
        game.add_scripts(&level)?;
        start_scripts(&mut game.scripts, scripts);
        game.begin_level()?;
        game.meet()?;
        Ok(game)
    }

    /// How long the line has been there.
    fn line_time(&self) -> Duration {
        self.clock.saturating_sub(self.line_since)
    }

    /// Returns the line before.
    pub(super) fn set_line(&mut self, line: Line, since: Duration) -> Line {
        self.line_since = since;
        std::mem::replace(&mut self.line, line)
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
            if !self.replaced.contains(path) && self.script_files.get(path) != Some(source) {
                self.scripts
                    .add_script(path, source)
                    .map_err(|fault| fault.to_string())?;
                self.script_files.insert(path.clone(), source.clone());
            }
        }
        Ok(())
    }

    /// Whether a level of this game, or [`Self::reload_script`], brought this script or module.
    pub fn has_script(&self, path: &str) -> bool {
        self.script_files.contains_key(path)
    }

    /// Goes on with another version of a script or module, as [`ScriptRuntime::reload_script`] does,
    /// also in the levels that come. One that does not work is refused, and the game goes on as
    /// before.
    pub fn reload_script(&mut self, path: &str, source: &str) -> Result<ReloadReport, Box<Fault>> {
        let done = self.scripts.reload_script(&mut self.world, path, source)?;
        self.script_files.insert(path.to_owned(), source.to_owned());
        self.replaced.insert(path.to_owned());
        Ok(done)
    }

    fn enter(&mut self, level: Rc<LoadedLevel>) -> Result<(), String> {
        if let Some((line, party)) = self.company.take_next() {
            self.set_line(line, self.clock);
            self.world.party = party;
        }
        self.scripts.restart(self.seed);
        self.add_scripts(&level)?;
        let scripts = self.world.enter(level, Past::default())?;
        start_scripts(&mut self.scripts, scripts);
        self.begin_level()
    }

    /// Goes to a level. Saved values stay, and a level that says `remember` is as it was left. The
    /// level that is being played starts over, as if nothing had happened in it. In a game that joined another one, the
    /// server says where to go.
    ///
    /// In a [smooth](GameOptions::smooth) game the level is there some frames later. It stands
    /// still until then.
    pub fn start_level(&mut self, name: &str) -> Result<(), String> {
        if matches!(self.line, Line::Client(_)) {
            return Err("only the server can go to another level".to_owned());
        }
        self.go_to(name)
    }

    fn go_to(&mut self, name: &str) -> Result<(), String> {
        // The saved game is about the player's own world, not about that of a server.
        if name == self.level_name() && self.world.party.side.server {
            self.world.saves.keep_level(name, None);
        } else {
            self.world.remember(&self.scripts);
        }
        self.load(name)
    }

    /// Goes to a level as the saved game has it.
    pub(super) fn load(&mut self, name: &str) -> Result<(), String> {
        // Whatever was on its way is not wanted any more.
        self.loading = None;
        let linked = !matches!(self.line, Line::None);
        let linked = self.company.next_is_linked().unwrap_or(linked);
        let here = &self.world.level;
        // Playing together needs to know more about the files than playing alone.
        let level = if name == here.name && (here.fingerprint.is_some() || !linked) {
            here.clone()
        } else {
            let files = self.world.files.clone();
            let loader = self.project.loader(name, files, linked)?;
            if self.world.stream.is_smooth() {
                self.loading = Some(self.world.crew.run(move || loader.run()));
                return Ok(());
            }
            Rc::new(loader.run()?)
        };
        self.enter(level)
    }

    /// Goes where the server is.
    pub(super) fn follow(&mut self, name: &str) {
        let entered = self.go_to(name);
        self.rest = 0.0;
        if self.loading.is_some() {
            return;
        }
        if let Line::Client(client) = &mut self.line {
            client.entered(&mut self.world, entered);
        }
    }

    /// Enters the next level if it has been read.
    fn arrive(&mut self) -> Result<(), String> {
        let Some(result) = self.loading.as_ref().and_then(Task::poll) else {
            return Ok(());
        };
        self.loading = None;
        self.rest = 0.0;
        // Going home from a server is not its business.
        let follows = self.company.next_is_linked().is_none();
        let level = result.and_then(|result| result);
        let entered = level.and_then(|level| self.enter(Rc::new(level)));
        match &mut self.line {
            Line::Client(client) if follows => {
                client.entered(&mut self.world, entered);
                Ok(())
            }
            _ => entered,
        }
    }

    /// Tells the size of the window, which pointer positions are measured by.
    pub fn set_window(&mut self, width: usize, height: usize) {
        let size = [width.max(1) as f32, height.max(1) as f32];
        self.world.screen.set_size(size);
    }

    /// Takes an event of the window.
    pub fn event(&mut self, event: &DesktopEvent) {
        if self.world.screen.event(event) {
            self.world.input.notice_device(event);
        } else {
            self.world.input.event(event);
        }
    }

    /// Lets `seconds` pass and gets everything ready to be drawn. Returns how many steps it took.
    pub fn frame(&mut self, seconds: f64) -> Result<u32, String> {
        profiler::zone!("game");
        self.clock += Duration::try_from_secs_f64(seconds).unwrap_or_default();
        self.world.stream.new_frame();
        self.receive();
        self.arrive()?;
        self.world.share_time();
        let longest = f64::from(MAX_STEPS) * STEP;
        let pace = f64::from(self.world.pace());
        let passed = (seconds * pace).clamp(0.0, longest);
        let (passed, most) = match &mut self.line {
            // A client that is far behind has more to make up for.
            Line::Client(client) => (client.pace(passed, self.rest), CATCH_UP),
            _ => (passed, MAX_STEPS),
        };
        self.rest += passed;
        let (mut steps, mut still) = (0, 0);
        while self.rest >= STEP && self.loading.is_none() && self.world.pace() > 0.0 {
            self.rest -= STEP;
            if steps < most {
                if !self.try_step()? {
                    // Time stands still until what is near has been read.
                    self.rest = 0.0;
                    break;
                }
                steps += 1;
            }
        }
        self.still = if self.world.pace() < 1.0 {
            self.still + seconds.clamp(0.0, longest)
        } else {
            0.0
        };
        while self.still >= STEP {
            self.still -= STEP;
            // Steps count for menus as well.
            still += 1;
            if still > steps && self.loading.is_none() {
                self.still_step()?;
            }
        }
        self.meet()?;
        let now = self.line_time();
        match &mut self.line {
            Line::None => {}
            Line::Server(server) => server.flush(now),
            Line::Client(client) => client.flush(now),
        }
        if !self.world.party.side.shows {
            // Nobody looks or listens.
            self.world.sounds.silence();
            return Ok(steps);
        }
        self.world.look_far();
        let part = self.part();
        if let Line::Client(client) = &mut self.line {
            client.draws(part);
        }
        self.world.show_carried(part);
        self.world.moment = Moment::Frame(part);
        if self.loading.is_none() {
            self.scripts
                .frame_update(&mut self.world, seconds * pace, seconds);
        }
        self.world.moment = Moment::Step;
        let quit = self.world.input.frame_state("quit");
        let back = std::mem::take(&mut self.back);
        if quit.is_some_and(ActionState::went_down) && !back {
            self.ask_to_quit();
        }
        self.world.input.end_frame();
        self.world.sight.go_on(seconds as f32);
        self.world.show_carried(part);
        self.show_screens(seconds as f32);
        Ok(steps)
    }

    /// Gets menus and displays ready to be drawn.
    fn show_screens(&mut self, seconds: f32) {
        let part = self.part();
        let view = self.world.screen.has_places().then(|| self.view());
        let notice = self.notice();
        let World {
            screen,
            entities,
            sequences,
            ..
        } = &mut self.world;
        screen.set_notice(notice);
        screen.set_cover(sequences.cover(part));
        let [width, height] = screen.size();
        screen.frame(seconds, |place| {
            let at = match place.entity {
                Some(id) => entities.get(id)?.drawn(part).transform_point(place.at),
                None => place.at,
            };
            view?.project(at, width / height)
        });
        self.world.report_missing_words();
    }

    /// How far the picture is on the way from the step before to the last one.
    pub(super) fn part(&self) -> f32 {
        (self.rest / STEP).clamp(0.0, 1.0) as f32
    }

    /// Takes in what came from other computers.
    fn receive(&mut self) {
        profiler::zone!("network");
        let now = self.line_time();
        match &mut self.line {
            Line::None => {}
            Line::Server(server) => server.receive(now, &mut self.world, &mut self.scripts),
            Line::Client(client) => {
                if let Some(Wish::Enter(name)) = client.receive(now, &mut self.world) {
                    self.follow(&name);
                }
            }
        }
    }

    /// Plays one step: input, `control`, physics, the other hooks, and then the level change they
    /// asked for, if any.
    ///
    /// With other computers it takes [`Self::frame`], which also receives and sends.
    ///
    /// In a pause only menus and what hangs on them go on.
    pub fn step(&mut self) -> Result<(), String> {
        self.world.stream.new_frame();
        self.world.share_time();
        if self.world.pace() == 0.0 {
            return self.still_step();
        }
        self.try_step().map(|_| ())
    }

    /// Returns whether there was a step. There is none while something near is still being read.
    fn try_step(&mut self) -> Result<bool, String> {
        profiler::zone!("step");
        let mut lap = None;
        self.lap(&mut lap, "");
        self.world.walk_observe();
        if let Line::Client(client) = &mut self.line {
            let rest = self.rest;
            client.step(&mut self.world, &mut self.scripts, rest)?;
            self.lap(&mut lap, NETWORK);
            let ground = self.world.stream.take_ground_time();
            Costs::split(&mut self.costs, NETWORK, GROUND, ground);
            self.send_scenes();
            self.step_graphs()?;
            self.world.step_balance()?;
            self.lap(&mut lap, "animation");
            // Minds and walkers only for what this computer alone has.
            self.world.step_minds(&mut self.scripts);
            self.lap(&mut lap, "minds");
            let costs = &mut self.costs;
            self.world.walk_step(&self.scripts, &mut |part| {
                Costs::lap(costs, &mut lap, part);
            })?;
            self.world.step_feet();
            self.lap(&mut lap, "animation");
            self.world.step_effects();
            self.world.step_decals();
            self.lap(&mut lap, "effects");
            self.use_screens();
            self.lap(&mut lap, "menus");
            self.world.step_loose();
            self.lap(&mut lap, "animation");
            // What scripts keep for the player here, such as settings.
            self.since_save += 1;
            if let Err(error) = self.save_sometimes(false) {
                self.world.log(LogLevel::Error, &error);
            }
            self.lap(&mut lap, "saves and changes of the level");
            Costs::end(&mut self.costs, lap);
            profiler::step();
            return Ok(true);
        }
        let goes_on = self.world.stream(&mut self.scripts);
        let ground = self.world.stream.take_ground_time();
        if !goes_on {
            return Ok(false);
        }
        self.world.deliver_kept(&mut self.scripts);
        self.lap(&mut lap, LOADING);
        Costs::split(&mut self.costs, LOADING, GROUND, ground);
        self.world.begin_step();
        self.lap(&mut lap, "bookkeeping");
        let mut time = self.scripts.time() + STEP;
        if let Line::Server(server) = &mut self.line {
            server.begin_step(&mut self.world, &mut self.scripts);
            time = server.time();
        }
        self.lap(&mut lap, "network");
        self.world.wade(time)?;
        let control = profiler::open!("scripts: control");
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
        control.end();
        self.lap(&mut lap, "scripts");
        self.world.step_sequences(&mut self.scripts, STEP);
        self.send_scenes();
        self.lap(&mut lap, "cutscenes");
        for (id, event) in self.world.step_rides()? {
            self.scripts.send_event(Some(id), event);
        }
        self.lap(&mut lap, "rides");
        let contacts = self.world.simulate()?;
        for (id, event) in self.world.splashes() {
            self.scripts.send_event(Some(id), event);
        }
        self.lap(&mut lap, "physics");
        self.step_graphs()?;
        self.world.step_balance()?;
        self.lap(&mut lap, "animation");
        self.world.step_minds(&mut self.scripts);
        self.lap(&mut lap, "minds");
        // After the graphs, so that what scripts say in this step goes before what walkers do.
        let costs = &mut self.costs;
        self.world.walk_step(&self.scripts, &mut |part| {
            Costs::lap(costs, &mut lap, part);
        })?;
        self.world.step_feet();
        self.lap(&mut lap, "animation");
        self.world.step_effects();
        self.world.step_decals();
        self.lap(&mut lap, "effects");
        self.use_screens();
        self.lap(&mut lap, "menus");
        for id in self.world.grow_old() {
            self.scripts.destroy(id);
        }
        let hooks = profiler::open!("scripts");
        self.scripts.fixed_update(&mut self.world, STEP, &contacts);
        hooks.end();
        self.lap(&mut lap, "scripts");
        self.world.step_loose();
        self.lap(&mut lap, "animation");
        self.world.follow_paths();
        self.lap(&mut lap, "rides");
        self.world.party.give_up_entities();
        if let Line::Server(server) = &mut self.line {
            server.end_step(&mut self.world, &self.scripts);
        }
        self.lap(&mut lap, "network");
        self.end_step()?;
        self.lap(&mut lap, "saves and changes of the level");
        Costs::end(&mut self.costs, lap);
        profiler::plot!("entities", self.world.entities.len());
        profiler::step();
        Ok(true)
    }

    /// Goes to another level if scripts asked for it, and writes the saved game now and then.
    pub(super) fn end_step(&mut self) -> Result<(), String> {
        let change = self.world.change.take();
        self.since_save += 1;
        let moves_on = change.is_some();
        match change {
            Some(LevelRequest::Restart) => {
                let name = self.level_name().to_owned();
                self.start_level(&name)?;
            }
            Some(LevelRequest::Load(name)) => self.start_level(&name)?,
            _ => {}
        }
        if let Err(error) = self.save_sometimes(moves_on) {
            // The values are still in memory. Later attempts may work, so the game goes on.
            self.world.log(LogLevel::Error, &error);
        }
        Ok(())
    }

    fn lap(&mut self, lap: &mut Option<Lap>, part: &'static str) {
        Costs::lap(&mut self.costs, lap, part);
    }

    /// Begins or ends to count what steps cost.
    pub fn count_costs(&mut self, on: bool) {
        self.costs = on.then(Costs::default);
        self.scripts.count_costs(on);
    }

    /// Counts for how long this thread had a processor in place of how long its steps took. What
    /// other programs do hardly adds to that, but what other threads do for a step is not in it:
    /// for all of it, the game needs a pool of one thread. By the clock where the system does not
    /// tell.
    pub fn count_own_costs(&mut self) {
        self.count_costs(true);
        self.costs = Some(Costs::new(true));
    }

    /// What steps cost since the last call. Empty unless [`Self::count_costs`] is on.
    pub fn take_costs(&mut self) -> CostReport {
        let costs = self.costs.as_mut().map(Costs::take);
        costs.unwrap_or_default().report(self.scripts.take_costs())
    }

    /// Writes the saved game if it is time to.
    fn save_sometimes(&mut self, now: bool) -> Result<(), String> {
        profiler::zone!("saves");
        let world = &mut self.world;
        world.saves.outcome()?;
        if now {
            // The level is new and has nothing to remember yet.
            self.since_save = 0;
            return world.saves.write();
        }
        // Values and level belong together: what was taken out of a chest is not in it any more.
        let remembers = world.remembers();
        let every = if remembers {
            REMEMBER_EVERY
        } else {
            SAVE_EVERY
        };
        if self.since_save < every || !(remembers || world.saves.changed()) {
            return Ok(());
        }
        self.since_save = 0;
        world.remember(&self.scripts);
        match world.stream.is_smooth() {
            true => world.saves.write_beside(&world.crew),
            false => world.saves.write()?,
        }
        Ok(())
    }

    /// Scripts hear of what cutscenes tell them.
    fn send_scenes(&mut self) {
        for (id, event) in self.world.sequences.take_news() {
            self.scripts.send_event(Some(id), event);
        }
    }

    /// Animation graphs go on, and scripts hear of what their clips mark.
    fn step_graphs(&mut self) -> Result<(), String> {
        profiler::zone!("animation graphs");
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
    pub(super) fn use_screens(&mut self) {
        profiler::zone!("menus");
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
        self.world.remember(&self.scripts);
        self.world.saves.write()
    }

    /// The first win or loss since the level started, with the words in the language of the player.
    pub fn outcome(&self) -> Outcome {
        let words = self.world.reader();
        match &self.world.outcome {
            Some(LevelRequest::Win(message)) => Outcome::Won(words.show(message).into_owned()),
            Some(LevelRequest::Lose(message)) => Outcome::Lost(words.show(message).into_owned()),
            _ => Outcome::Playing,
        }
    }

    /// What this game has to do with others.
    pub fn connection(&self) -> Connection {
        match &self.line {
            Line::None if self.company.is_joining() => Connection::Joining,
            Line::None => Connection::Alone,
            Line::Server(_) => Connection::Hosting,
            Line::Client(client) => client.connection(),
        }
    }

    /// What the player should know about the connection, if there is something, in the language of
    /// the player.
    pub fn notice(&self) -> Option<String> {
        let say = |key| Some(self.world.engine_word(key, []));
        if self.loading.is_some() {
            return say("loading");
        }
        match self.connection() {
            // The game goes on until then, and its menu says what it wants.
            Connection::Joining if self.company.is_joining() => None,
            Connection::Joining => say("connecting"),
            Connection::Ended(why) => {
                let why = engine_text("why.", &why).unwrap_or(why);
                Some(self.world.engine_word("ended", [("why", why)]))
            }
            Connection::Playing => {
                let silent = match &self.line {
                    // Until the server has said how things are, they are as the level starts.
                    Line::Client(client) if !client.is_playing() => {
                        return say("connecting");
                    }
                    Line::Client(client) => client.silence(),
                    _ => Duration::ZERO,
                };
                match silent > SILENT {
                    true => say("waiting"),
                    false => None,
                }
            }
            Connection::Alone | Connection::Hosting => None,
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
            let now = self.line_time() + start.elapsed();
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
        self.company.leave();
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

    /// Whether the program is to end: the player pressed the action `quit` and no script has
    /// `on_quit`, or a script called `game.quit`.
    pub fn wants_to_quit(&self) -> bool {
        self.world.clock.quit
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

    /// Shows everything in another language from now on and remembers that, as `text.set_language`
    /// in a script does. `None` goes by the language of the computer.
    pub fn set_language(&mut self, code: Option<&str>) -> Result<(), String> {
        self.world.set_language(code)
    }

    /// How much work a picture is, as `game.set_quality`, `game.set_smoothing` and `game.set_blur` in
    /// a script say.
    pub fn quality(&self) -> Quality {
        let quality = self.world.quality;
        Quality {
            smoothing: self.world.smoothing.unwrap_or(quality.smoothing),
            shutter: self.world.blurs.motion.unwrap_or(quality.shutter),
            focus: self.world.blurs.focus.unwrap_or(quality.focus),
            ..quality
        }
    }

    pub fn set_quality(&mut self, quality: Quality) {
        self.world.quality = quality;
    }

    /// Without one the quality says how edges get smooth.
    pub fn set_smoothing(&mut self, way: Option<Smoothing>) {
        self.world.smoothing = way;
    }

    pub fn set_blurs(&mut self, blurs: Blurs) {
        self.world.blurs = blurs;
    }

    /// How long the GPU may take for one picture in a window, as `game.set_gpu_time` in a script
    /// says. When it needs more, the scene is drawn with fewer pixels.
    pub const fn gpu_ms(&self) -> Option<f64> {
        self.world.gpu_ms
    }

    /// Without a time every picture has all its pixels.
    pub fn set_gpu_ms(&mut self, ms: Option<f64>) -> Result<(), String> {
        self.world.gpu_ms = looks::checked(ms)?;
        Ok(())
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
        sounds.take(|id| Some(entities.get(id)?.drawn(part)))
    }

    /// Two games that got the same steps and input have the same sum.
    pub fn checksum(&self) -> u64 {
        let mut hash = Fnv1a64Hasher::new();
        hash.update(&self.scripts.checksum().to_le_bytes());
        self.world.hash(&mut hash);
        hash.finish()
    }
}
