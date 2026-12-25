//! Pausing, slow motion and the wish to end the program.
//!
//! Time belongs to a player who is alone. With others in the game it always goes on as usual.

use game_script::{ClockHost, PlayerId, PlayerInfo};

use super::game::Game;
use super::net::Connection;
use super::state::World;

/// What scripts want of time in this level, and of the program.
#[derive(Clone, Copy, Debug)]
pub(super) struct Clock {
    paused: bool,
    speed: f32,
    pub quit: bool,
}

impl Default for Clock {
    fn default() -> Self {
        Self {
            paused: false,
            speed: 1.0,
            quit: false,
        }
    }
}

impl Clock {
    /// For a new level.
    pub fn restart(&mut self) {
        (self.paused, self.speed) = (false, 1.0);
    }
}

impl World {
    /// Whether nobody else plays here, at this computer or another one.
    fn is_alone(&self) -> bool {
        let party = &self.party;
        let others = |(id, info): (&PlayerId, &PlayerInfo)| Some(*id) != party.me && info.connected;
        party.side.server && party.me.is_some() && !party.players.iter().any(others)
    }

    /// Ends a pause and slow motion as soon as they would concern somebody else.
    pub(super) fn share_time(&mut self) {
        if !self.is_alone() {
            self.clock.restart();
        }
    }

    /// How fast time goes, 0 in a pause.
    pub(super) fn pace(&self) -> f32 {
        if !self.is_alone() {
            1.0
        } else if self.clock.paused {
            0.0
        } else {
            self.clock.speed
        }
    }
}

impl ClockHost for World {
    fn pause(&mut self, on: bool) -> bool {
        self.clock.paused = on && self.is_alone();
        self.clock.paused
    }

    fn is_paused(&self) -> bool {
        self.pace() == 0.0
    }

    fn set_speed(&mut self, speed: f32) -> bool {
        let alone = self.is_alone();
        if alone {
            self.clock.speed = speed;
        }
        alone
    }

    fn speed(&self) -> f32 {
        self.pace()
    }

    fn quit(&mut self) {
        self.clock.quit = true;
    }
}

impl Game {
    /// Takes the place of a step while time stands still or is slower than usual: the player goes on
    /// with menus, and scripts answer.
    pub(super) fn still_step(&mut self) -> Result<(), String> {
        let world = &mut self.world;
        world
            .input
            .between_steps(world.screen.has_input(), world.pace() == 0.0);
        self.use_screens();
        self.scripts.stand_still(&mut self.world);
        self.world.party.give_up_entities();
        self.end_step()
    }

    /// The player wants to end the program. Scripts have the last word while they run.
    pub(super) fn ask_to_quit(&mut self) {
        let plays = !matches!(
            self.connection(),
            Connection::Joining | Connection::Ended(_)
        ) || self.world.party.side.server;
        if !plays || !self.scripts.asked_to_quit(&mut self.world) {
            self.world.clock.quit = true;
        }
    }
}
