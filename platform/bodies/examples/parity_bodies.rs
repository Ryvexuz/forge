//! Our own engine on the scenes that Rapier, Jolt and Box3D are measured with. The scenes and the
//! judge are those of `game-physics`, see its bench/README.md.
//!
//!   parity_bodies <scene> <threads> <substeps> <poses-file> [alone] [steps=<file>]
//!
//! With `alone` single bodies may rest in a heap that moves. The other file gets a line for each step,
//! with how long each part of it took.

#[path = "../tests/common/bench.rs"]
mod bench;

use std::io::Write;
use std::time::Instant;

use bench::scene::{self, Q4, Scene, V3};
use bench::{Any, v};
use bodies::body::{BodyId, Kind};
use bodies::world::{Config, World};
use threads::Pool;

struct Sim {
    world: World,
    ids: Vec<BodyId>,
}

impl Sim {
    fn poses(&self) -> Vec<(V3, Q4)> {
        let bodies = self.ids.iter().filter_map(|&id| self.world.body(id));
        let poses = bodies.map(|body| (body.pose.at.to_array(), body.pose.turn.to_xyzw()));
        poses.collect()
    }

    fn blow(&mut self, blow: &scene::Blow) -> Any<()> {
        for &id in &self.ids {
            let Some(body) = self.world.body(id) else {
                continue;
            };
            if let Some(gain) = blow.gain(body.pose.at.to_array())
                && body.kind == Kind::Dynamic
            {
                let (velocity, spin) = (body.velocity + v(gain), body.spin);
                self.world.set_velocity(id, velocity, spin)?;
            }
        }
        Ok(())
    }
}

fn write_poses(out: &mut impl Write, poses: &[(V3, Q4)]) -> Any<()> {
    for (p, q) in poses {
        for f in p.iter().chain(q) {
            out.write_all(&f.to_le_bytes())?;
        }
    }
    Ok(())
}

/// Megabytes from /proc/self/status, 0 where it does not exist.
fn memory(field: &str) -> f64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let line = status.lines().find(|l| l.starts_with(field));
    let kb = line.and_then(|l| l.split_whitespace().nth(1)?.parse::<f64>().ok());
    kb.unwrap_or(0.0) / 1024.0
}

fn main() -> Any<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (args, each) = match args.as_slice() {
        [args @ .., last] if last.starts_with("steps=") => (args, last.get(6..)),
        args => (args, None),
    };
    let (args, alone) = match args {
        [args @ .., last] if last == "alone" => (args, true),
        args => (args, false),
    };
    let [name, threads, substeps, poses_file] = args else {
        return Err(
            "usage: parity_bodies <scene> <threads> <substeps> <poses-file> [alone] [steps=<file>]"
                .into(),
        );
    };
    let threads: usize = threads.parse()?;
    let scene = if name.ends_with(".scene") {
        Scene::read(&std::fs::read_to_string(name)?).ok_or("not a scene")?
    } else {
        Scene::build(name).ok_or("no such scene")?
    };
    let before = memory("VmRSS:");
    let pool = if threads > 1 {
        Pool::new(threads)
    } else {
        Pool::one()
    };
    let config = Config {
        pool,
        substeps: substeps.parse()?,
        rest_alone: alone,
        times: true,
        ..Config::default()
    };
    let (world, ids) = bench::build(&scene, config)?;
    let mut sim = Sim { world, ids };
    let mut out = std::io::BufWriter::new(std::fs::File::create(poses_file)?);
    write_poses(&mut out, &sim.poses())?;

    let mut times = Vec::with_capacity(scene.steps as usize);
    let (mut parts, mut inside) = ([0.0f64; 8], [0.0f64; 10]);
    let mut each = each.map(std::fs::File::create).transpose()?;
    let mut awake_at_blow = 0;
    let budget = Instant::now();
    for step in 1..=scene.steps {
        for blow in scene.blows.iter().filter(|b| b.step == step) {
            awake_at_blow = sim.world.awake().count();
            sim.blow(blow)?;
        }
        let start = Instant::now();
        sim.world.step(scene.dt)?;
        times.push(start.elapsed().as_secs_f64() * 1000.0);
        for (sum, (_, ms)) in parts.iter_mut().zip(sim.world.times().all()) {
            *sum += f64::from(ms);
        }
        for (sum, (_, ms)) in inside.iter_mut().zip(sim.world.solver_times().all()) {
            *sum += f64::from(ms);
        }
        if let Some(each) = &mut each {
            let all = (sim.world.times().all().into_iter()).chain(sim.world.solver_times().all());
            let all: Vec<_> = all.map(|(name, ms)| format!(" {name}={ms:.3}")).collect();
            writeln!(
                each,
                "step={step} ms={:.3}{}",
                times[times.len() - 1],
                all.concat()
            )?;
        }
        if step % scene.sample_every == 0 {
            write_poses(&mut out, &sim.poses())?;
        }
        // A run that is cut short says so in its output.
        if budget.elapsed().as_secs() >= 50 {
            break;
        }
    }
    out.flush()?;
    let peak = memory("VmHWM:");

    if let Some(line) = scene::phases(&scene.blows, &times) {
        let awake = sim.world.awake().count();
        println!("{line} awake_at_blow={awake_at_blow} awake_at_end={awake}");
    }
    let done = times.len();
    let show = |names: &[&str], sums: &[f64]| {
        let parts = names.iter().zip(sums);
        let parts = parts.map(|(name, sum)| format!("{name}={:.3}", sum / done as f64));
        parts.collect::<Vec<_>>().join(" ")
    };
    let names = sim.world.times().all().map(|(name, _)| name);
    println!("parts of the mean step in ms: {}", show(&names, &parts));
    let names = sim.world.solver_times().all().map(|(name, _)| name);
    println!("parts of solve in ms: {}", show(&names, &inside));
    times.sort_by(f64::total_cmp);
    println!(
        "engine=ours scene={} threads={threads} substeps={substeps} steps={done}/{} median_ms={:.3} p99_ms={:.3} worst_ms={:.3} mean_ms={:.3} mem_mb={:.1}",
        scene.name,
        scene.steps,
        times[done / 2],
        times[(done * 99 / 100).min(done - 1)],
        times[done - 1],
        times.iter().sum::<f64>() / done as f64,
        (peak - before).max(0.0),
    );
    Ok(())
}
