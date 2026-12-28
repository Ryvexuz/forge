//! Plays a level for `broadsword-game`: in a window, or a number of frames without one.

use std::path::Path;

use game_script::{GameHost as _, LogLevel};

use super::game::{Game, GameOptions, Outcome};
use super::package::Package;
use super::project::Project;
use super::sound::SoundCommand;
use super::state::STEP;

/// What to play.
#[derive(Clone, Copy, Debug)]
pub enum Source<'a> {
    Level(&'a Path),
    /// The manifest of an exported game.
    Package(&'a Path),
    /// One that is open already, as an editor has it.
    Open(&'a Project),
}

impl Source<'_> {
    /// The project and the name of its folder for saved games. `check` compares every file of a
    /// package first.
    pub(super) fn open(self, check: bool) -> Result<(Project, String), String> {
        match self {
            Source::Level(path) => {
                let project = Project::open(path)?;
                let name = project.name();
                Ok((project, name))
            }
            Source::Package(manifest) => {
                let package = Package::open(manifest)?;
                if check {
                    package.verify()?;
                }
                Ok((package.project()?, package.game))
            }
            Source::Open(project) => Ok((project.clone(), project.name())),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SmokeReport {
    pub level: String,
    pub frames: usize,
    pub players: usize,
    pub entities: usize,
    pub scripts: usize,
    /// Most models in one frame.
    pub models: usize,
    pub sounds: usize,
    pub outcome: Outcome,
    pub checksum: u64,
}

impl std::fmt::Display for SmokeReport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let outcome = match &self.outcome {
            Outcome::Playing => "playing",
            Outcome::Won(_) => "won",
            Outcome::Lost(_) => "lost",
        };
        write!(
            f,
            "level={} frames={} players={} entities={} scripts={} models={} sounds={} outcome={outcome} checksum={:016x} window=headless",
            self.level,
            self.frames,
            self.players,
            self.entities,
            self.scripts,
            self.models,
            self.sounds,
            self.checksum
        )
    }
}

/// What there was to see and to hear while nobody watched.
#[derive(Default)]
pub(super) struct Watch {
    models: usize,
    sounds: usize,
}

impl Watch {
    /// Looks at a frame that has just been played. A script error is a failure.
    pub fn look(&mut self, game: &mut Game, frame: usize) -> Result<(), String> {
        print_log(game, "");
        if let Some(fault) = game.take_faults().first() {
            return Err(format!("frame {frame}: {fault}"));
        }
        self.models = self.models.max(game.picture().models.len());
        let started = |command: &&SoundCommand| matches!(command, SoundCommand::Start(..));
        self.sounds += game.take_sounds().iter().filter(started).count();
        Ok(())
    }

    pub fn report(&self, game: &Game, frames: usize) -> SmokeReport {
        let entities = game.world().entities();
        let scripted = entities
            .iter()
            .filter(|(_, entity)| entity.components.script.is_some());
        SmokeReport {
            level: game.level_name().to_owned(),
            frames,
            players: game.world().players().len(),
            entities: entities.len(),
            scripts: scripted.count(),
            models: self.models,
            sounds: self.sounds,
            outcome: game.outcome(),
            checksum: game.checksum(),
        }
    }
}

/// Plays `frames` frames without a window, input or sound, or fewer if a script ends the program. Nothing is saved. A script error is a
/// failure.
pub fn smoke(source: Source<'_>, frames: usize) -> Result<SmokeReport, String> {
    let (project, _) = source.open(true)?;
    let mut game = Game::new(project, GameOptions::default())?;
    let mut watch = Watch::default();
    let mut played = 0;
    while played < frames && !game.wants_to_quit() {
        game.frame(STEP)?;
        watch.look(&mut game, played)?;
        played += 1;
    }
    Ok(watch.report(&game, played))
}

/// Shows what scripts print, and their errors, where a developer looks for them. `who` comes before
/// each line.
pub(super) fn print_log(game: &mut Game, who: &str) {
    for (level, text) in game.world_mut().take_log() {
        print_line(level, &format!("{who}{text}"));
    }
}

pub(super) fn print_line(level: LogLevel, line: &str) {
    match level {
        LogLevel::Info => println!("{line}"),
        LogLevel::Warning => eprintln!("warning: {line}"),
        LogLevel::Error => eprintln!("error: {line}"),
    }
}
