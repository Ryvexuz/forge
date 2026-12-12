//! A headless studio session: a project, a log, and a viewport.
//!
//! Need: one place that opens a crash-sim project and runs it, without a game menu and
//! without taking the place of the command-line tools. The project panel is the loaded
//! body, the log is one line per output step, and the viewport is a camera render of the
//! current nodes. A window can host these three later. The shell and the solvers still run
//! with no studio session open.
//!
//! Done when a `.bsn` project opens, a few steps run, the log records the drop, and the
//! viewport shows the body. Live agent status, a mesh editor panel and a phone view are
//! not in this change.

use crate::format::{self, Body};
use crate::replay::Camera;
use crash_sim_core::sim::{Config, Sim};
use std::fs;
use std::path::Path;

/// What the project panel shows.
#[derive(Clone, Debug, PartialEq)]
pub struct Project {
    pub path: String,
    pub nodes: usize,
    pub beams: usize,
}

/// One open project and the sim it is running.
pub struct Studio {
    project: Project,
    sim: Sim,
    log: Vec<String>,
}

impl Studio {
    /// Open a `.bsn` project and build its sim. The file is read once; the path is what the
    /// project panel shows.
    pub fn open(path: impl AsRef<Path>, cfg: Config) -> Result<Self, String> {
        let path = path.as_ref();
        let text = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let body = format::parse(&text).map_err(|e| format!("{}: {e}", path.display()))?;
        Self::open_body(path.display().to_string(), &body, cfg)
    }

    pub fn open_body(path: String, body: &Body, cfg: Config) -> Result<Self, String> {
        if body.nodes.is_empty() {
            return Err("the project has no nodes".into());
        }
        let sim = Sim::from_body(cfg, body)?;
        Ok(Self {
            project: Project {
                path,
                nodes: body.nodes.len(),
                beams: body.beams.len(),
            },
            sim,
            log: Vec::new(),
        })
    }

    pub fn project(&self) -> &Project {
        &self.project
    }

    pub fn log(&self) -> &[String] {
        &self.log
    }

    pub fn positions(&self) -> &[crash_sim_core::vec3::Vec3] {
        &self.sim.pos
    }

    /// Open a project that has wheels. A body without wheels is still accepted.
    pub fn open_car(path: impl AsRef<Path>, cfg: Config) -> Result<Self, String> {
        let path = path.as_ref();
        let text = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let body = format::parse(&text).map_err(|e| format!("{}: {e}", path.display()))?;
        Self::open_car_body(path.display().to_string(), &body, cfg)
    }

    pub fn open_car_body(path: String, body: &Body, cfg: Config) -> Result<Self, String> {
        if body.nodes.is_empty() {
            return Err("the project has no nodes".into());
        }
        let sim = Sim::from_car(cfg, body)?;
        Ok(Self {
            project: Project {
                path,
                nodes: body.nodes.len(),
                beams: body.beams.len(),
            },
            sim,
            log: Vec::new(),
        })
    }

    /// Run `steps` output steps. Each step appends one log line and refuses a non-finite state.
    pub fn run(&mut self, steps: u32) -> Result<(), String> {
        for _ in 0..steps {
            self.sim.advance();
            self.sim.check()?;
            let sample = self.sim.sample();
            let max_x = self
                .sim
                .pos
                .iter()
                .map(|p| p.x)
                .fold(f64::NEG_INFINITY, f64::max);
            self.log.push(format!(
                "t={:.4} min_y={:.6} max_x={:.6} broken={}",
                sample.t, sample.min_y, max_x, sample.broken_beams
            ));
        }
        Ok(())
    }

    /// The viewport: the current node positions through `camera`.
    pub fn viewport(&self, camera: &Camera) -> Result<Vec<u8>, String> {
        camera.render(&self.sim.pos)
    }
}
