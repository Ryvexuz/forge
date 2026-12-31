//! Agent-facing world: one scenario, `step` / `observe`, deterministic given the same
//! actions. Instances do not share state, so callers can run them side by side.
//!
//! The crash and race scenarios are the first worlds. The backend is swappable: `Legacy`
//! is the original symplectic Euler integrator (the default CSV), `Plateau` has
//! beams that keep their force while they are crushed.

use crate::model::Body;
use crate::solver::{Solver, SymplecticEuler};
use crate::vec3::Vec3;
use crate::{Config, Sim};

/// Which integrator advances the nodes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    /// `SymplecticEuler`. This is what `cargo run` does with no `--solver` flag.
    Legacy,
}

/// Driver controls for a world that has a car. Ignored numbers are refused.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Action {
    pub throttle: f64,
    pub brake: f64,
    pub steer: f64,
}

impl Action {
    pub fn coast() -> Self {
        Self {
            throttle: 0.0,
            brake: 0.0,
            steer: 0.0,
        }
    }
}

/// What an agent reads after a step. `reward_j` is the change in total mechanical energy
/// over the step (joules): the engine can add energy, contact and plasticity remove it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Observation {
    pub t: f64,
    pub speed_mps: f64,
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub min_y: f64,
    pub max_beam_strain: f64,
    pub broken_beams: usize,
    pub reward_j: f64,
    pub seed: u64,
}

/// One simulation instance.
pub struct World {
    pub sim: Sim,
    seed: u64,
    last_reward: f64,
}

impl World {
    pub fn cube(cfg: Config, backend: Backend, seed: u64) -> Self {
        let solver = backend_solver(backend);
        let sim = Sim::with_solver(cfg, solver);
        Self {
            sim,
            seed,
            last_reward: 0.0,
        }
    }

    /// A body with no wheels. A body that has wheels is refused: use `load_car`.
    pub fn load(cfg: Config, body: &Body, backend: Backend, seed: u64) -> Result<Self, String> {
        let sim = Sim::from_body_with_solver(cfg, body, backend_solver(backend))?;
        Ok(Self {
            sim,
            seed,
            last_reward: 0.0,
        })
    }

    /// A body that may have wheels (a car). A body without wheels works too.
    pub fn load_car(cfg: Config, body: &Body, backend: Backend, seed: u64) -> Result<Self, String> {
        let sim = Sim::from_car_with_solver(cfg, body, backend_solver(backend))?;
        Ok(Self {
            sim,
            seed,
            last_reward: 0.0,
        })
    }

    /// A body with no wheels, using a custom solver backend.
    pub fn load_with_solver(
        cfg: Config,
        body: &Body,
        solver: Box<dyn Solver>,
        seed: u64,
    ) -> Result<Self, String> {
        let sim = Sim::from_body_with_solver(cfg, body, solver)?;
        Ok(Self {
            sim,
            seed,
            last_reward: 0.0,
        })
    }

    /// A body that may have wheels (a car), using a custom solver backend.
    pub fn load_car_with_solver(
        cfg: Config,
        body: &Body,
        solver: Box<dyn Solver>,
        seed: u64,
    ) -> Result<Self, String> {
        let sim = Sim::from_car_with_solver(cfg, body, solver)?;
        Ok(Self {
            sim,
            seed,
            last_reward: 0.0,
        })
    }

    pub fn from_sim(sim: Sim, seed: u64) -> Self {
        Self {
            sim,
            seed,
            last_reward: 0.0,
        }
    }

    pub fn seed(&self) -> u64 {
        self.seed
    }

    pub fn observe(&self) -> Observation {
        self.observation(self.last_reward)
    }

    /// Advance one output step (`cfg.substeps` physics steps) under `action`.
    pub fn step(&mut self, action: Action) -> Result<Observation, String> {
        if let Some(car) = self.sim.car.as_mut() {
            car.set_controls(action.throttle, action.brake, action.steer)?;
        } else if action.throttle != 0.0 || action.brake != 0.0 || action.steer != 0.0 {
            return Err("this scenario has no vehicle to steer, brake or throttle".into());
        }
        let before = self.sim.total_energy();
        self.sim.advance();
        self.sim.check()?;
        let reward = self.sim.total_energy() - before;
        self.last_reward = reward;
        Ok(self.observation(reward))
    }

    fn observation(&self, reward: f64) -> Observation {
        let sample = self.sim.sample();
        let (c, v) = com(&self.sim);
        Observation {
            t: sample.t,
            speed_mps: v.length(),
            x: c.x,
            y: c.y,
            z: c.z,
            min_y: sample.min_y,
            max_beam_strain: sample.max_beam_strain,
            broken_beams: sample.broken_beams,
            reward_j: reward,
            seed: self.seed,
        }
    }
}

fn backend_solver(backend: Backend) -> Box<dyn Solver> {
    match backend {
        Backend::Legacy => Box::new(SymplecticEuler::default()),
    }
}

fn com(sim: &Sim) -> (Vec3, Vec3) {
    let mut m = 0.0;
    let mut p = Vec3::ZERO;
    let mut v = Vec3::ZERO;
    for i in 0..sim.pos.len() {
        let mi = sim.mass[i];
        m += mi;
        p += sim.pos[i] * mi;
        v += sim.vel[i] * mi;
    }
    if m > 0.0 {
        (p * (1.0 / m), v * (1.0 / m))
    } else {
        (Vec3::ZERO, Vec3::ZERO)
    }
}
