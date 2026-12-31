//! Puts the solvers and the debris of this crate into a [`Sim`] of `crash-sim-core`.

use crate::debris::debris_factory;
use crate::solver_plateau::PlateauSolver;
use crash_sim_core::model::Body;
use crash_sim_core::solver::Solver;
use crash_sim_core::vec3::Vec3;
use crash_sim_core::{Config, Sim};

pub fn from_body_with_debris(cfg: Config, body: &Body) -> Result<Sim, String> {
    Sim::from_body_with_solver_and_debris(
        cfg,
        body,
        Box::new(crash_sim_core::solver::SymplecticEuler::default()),
        Some(debris_factory),
    )
}

pub fn from_car_with_debris(cfg: Config, body: &Body) -> Result<Sim, String> {
    Sim::from_car_with_solver_and_debris(
        cfg,
        body,
        Box::new(crash_sim_core::solver::SymplecticEuler::default()),
        Some(debris_factory),
    )
}

pub mod world {
    use super::*;
    pub use crash_sim_core::world::{Action, Observation};

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Backend {
        Legacy,
        /// Crushed beams keep their force; planes stop nodes with Coulomb friction.
        Plateau,
    }

    pub struct World {
        pub sim: Sim,
        seed: u64,
        last_reward: f64,
    }

    fn backend_solver(backend: Backend) -> Box<dyn Solver> {
        match backend {
            Backend::Legacy => Box::new(crash_sim_core::solver::SymplecticEuler::default()),
            Backend::Plateau => Box::new(PlateauSolver::default()),
        }
    }

    impl World {
        pub fn cube(cfg: Config, backend: Backend, seed: u64) -> Self {
            Self {
                sim: Sim::with_solver(cfg, backend_solver(backend)),
                seed,
                last_reward: 0.0,
            }
        }

        pub fn load(cfg: Config, body: &Body, backend: Backend, seed: u64) -> Result<Self, String> {
            let sim = Sim::from_body_with_solver_and_debris(
                cfg,
                body,
                backend_solver(backend),
                Some(debris_factory),
            )?;
            Ok(Self {
                sim,
                seed,
                last_reward: 0.0,
            })
        }

        pub fn load_car(
            cfg: Config,
            body: &Body,
            backend: Backend,
            seed: u64,
        ) -> Result<Self, String> {
            let sim = Sim::from_car_with_solver_and_debris(
                cfg,
                body,
                backend_solver(backend),
                Some(debris_factory),
            )?;
            Ok(Self {
                sim,
                seed,
                last_reward: 0.0,
            })
        }

        pub fn seed(&self) -> u64 {
            self.seed
        }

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
            Ok(self.observe_with_reward(reward))
        }

        pub fn observe(&self) -> Observation {
            self.observe_with_reward(self.last_reward)
        }

        fn observe_with_reward(&self, reward: f64) -> Observation {
            let sample = self.sim.sample();
            let mut m = 0.0;
            let mut p = Vec3::ZERO;
            let mut v = Vec3::ZERO;
            for i in 0..self.sim.pos.len() {
                let mi = self.sim.mass[i];
                m += mi;
                p += self.sim.pos[i] * mi;
                v += self.sim.vel[i] * mi;
            }
            let (c, vv) = if m > 0.0 {
                (p * (1.0 / m), v * (1.0 / m))
            } else {
                (Vec3::ZERO, Vec3::ZERO)
            };
            Observation {
                t: sample.t,
                speed_mps: vv.length(),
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
}
