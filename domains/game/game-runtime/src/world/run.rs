//! Plays a level for `broadsword-game`: in a window, or a number of frames without one.

use std::path::Path;

use game_script::LogLevel;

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
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SmokeReport {
    pub level: String,
    pub frames: usize,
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
            "level={} frames={} entities={} scripts={} models={} sounds={} outcome={outcome} checksum={:016x} window=headless",
            self.level,
            self.frames,
            self.entities,
            self.scripts,
            self.models,
            self.sounds,
            self.checksum
        )
    }
}

/// Plays `frames` frames without a window, input or sound. Nothing is saved. A script error is a
/// failure.
pub fn smoke(source: Source<'_>, frames: usize) -> Result<SmokeReport, String> {
    let (project, _) = source.open(true)?;
    let mut game = Game::new(project, GameOptions::default())?;
    let (mut models, mut sounds) = (0, 0);
    for frame in 0..frames {
        game.frame(STEP)?;
        print_log(&mut game, "");
        if let Some(fault) = game.take_faults().first() {
            return Err(format!("frame {frame}: {fault}"));
        }
        models = models.max(game.picture().models.len());
        let started = |command: &&SoundCommand| matches!(command, SoundCommand::Start(..));
        sounds += game.take_sounds().iter().filter(started).count();
    }
    let entities = game.world().entities();
    let scripted = entities
        .iter()
        .filter(|(_, entity)| entity.components.script.is_some());
    Ok(SmokeReport {
        level: game.level_name().to_owned(),
        frames,
        entities: entities.len(),
        scripts: scripted.count(),
        models,
        sounds,
        outcome: game.outcome(),
        checksum: game.checksum(),
    })
}

/// Shows what scripts print, and their errors, where a developer looks for them. `who` comes before
/// each line.
pub(super) fn print_log(game: &mut Game, who: &str) {
    for (level, text) in game.world_mut().take_log() {
        match level {
            LogLevel::Info => println!("{who}{text}"),
            LogLevel::Warning => eprintln!("{who}warning: {text}"),
            LogLevel::Error => eprintln!("{who}error: {text}"),
        }
    }
}
