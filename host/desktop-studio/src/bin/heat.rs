//! A lap race you drive against the AI.
//!
//! The player is grid slot 1. Each `--ai` car is one slot further back. Every 0.02 s
//! the player takes a script line or a `--live` line (`throttle brake steer`), and
//! each AI car takes one pure-pursuit step along the centreline. A lap counts when
//! the car crosses the start line forward after every checkpoint, and stayed on the
//! track. The first car to complete `--laps` valid laps wins, at that crossing. If
//! `--duration` arrives first, the car furthest past the start line wins. A tie goes
//! to the lower car number.

use crash_race::ai::{CarState, Driver};
use crash_race::ai_params;
use crash_sim::car_contact::ContactSettings;
use crash_sim::format::{self, Body};
use crash_sim::input::Script;
use crash_sim::multi_car::{CarControls, CarPlacement, MultiSim};
use desktop_studio::crash_race_host::{self as race, place_on_grid};
use crash_sim::settle::{self, CarSetup};
use crash_race::speed_profile;
use crash_race::track::{LapEvent, LapTimer, Track};
use crash_sim::vec3::Vec3;
use crash_sim::{Config, Sim};
use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::process::ExitCode;

const CONTROL_DT: f64 = 0.02;
const SKIN: f64 = 0.25;

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::from(2)
        }
    }
}

struct Args {
    body: String,
    track: String,
    ai: usize,
    laps: u32,
    input: Option<String>,
    live: bool,
    duration: f64,
    params: String,
    grid_gap: f64,
    dt: f64,
    substeps: u32,
}

struct Standing {
    valid: u32,
    finish_t: Option<f64>,
    progress: f64,
}

fn run() -> Result<ExitCode, String> {
    let args = parse_args(env::args().skip(1))?;
    let body = load_body(&args.body)?;
    let track =
        Track::parse(&fs::read_to_string(&args.track).map_err(|e| format!("{}: {e}", args.track))?)
            .map_err(|e| format!("{}: {e}", args.track))?;
    let params = ai_params::parse(
        &fs::read_to_string(&args.params).map_err(|e| format!("{}: {e}", args.params))?,
    )
    .map_err(|e| format!("{}: {e}", args.params))?;
    let script = match &args.input {
        Some(path) => Some(
            Script::parse(&fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?)
                .map_err(|e| format!("{path}: {e}"))?,
        ),
        None => None,
    };
    let mut live_in = if args.live {
        Some(BufReader::new(std::io::stdin()))
    } else {
        None
    };

    let h = args.dt / args.substeps as f64;
    let controls_per = (CONTROL_DT / h).round();
    if !h.is_finite()
        || h <= 0.0
        || controls_per < 1.0
        || (controls_per * h - CONTROL_DT).abs() > CONTROL_DT * 1e-9
    {
        return Err(format!(
            "h={h}: {CONTROL_DT} s must be a whole number of substeps"
        ));
    }
    let controls_per = controls_per as u32;
    let intervals = (args.duration / CONTROL_DT).round() as u32;
    if intervals == 0 || (intervals as f64 * CONTROL_DT - args.duration).abs() > 1e-9 {
        return Err("--duration must be a positive multiple of 0.02 s".into());
    }
    if params.profile.v_max * h > SKIN / 16.0 {
        return Err("ai v_max is above the contact motion headroom for this step".into());
    }

    let n = 1 + args.ai;
    let geometry = Geometry::of(&body)?;
    let mut placed = Vec::with_capacity(n);
    for slot in 1..=n {
        let distance = race::slot_distance(&track, slot, args.grid_gap);
        if !distance.is_finite() || distance < 0.0 || distance > track.centre_length() {
            return Err(format!("grid slot {slot} is outside the centreline"));
        }
        placed.push(place_on_grid(&body, &track, distance).map_err(|e| e.to_string())?);
    }
    let cfg = Config {
        duration: args.duration,
        dt: h,
        substeps: 1,
        gravity: 9.81,
        tilt: false,
        drop_height: 0.0,
        ..Config::default()
    };
    let mut sims = Vec::with_capacity(n);
    for body in &placed {
        sims.push(
            settle::car_sim(cfg.clone(), body, &CarSetup::default()).map_err(|e| e.to_string())?,
        );
    }
    if let Some(script) = &script {
        script
            .check_for(sims[0].car.as_ref().unwrap())
            .map_err(|e| e.to_string())?;
    }
    let settings =
        ContactSettings::new(SKIN, 0.0, h, SKIN / 8.0, SKIN / 2.0).map_err(|e| e.to_string())?;
    let mut world = MultiSim::new(
        sims,
        &vec![CarPlacement { offset: Vec3::ZERO }; n],
        settings,
        h,
    )
    .map_err(|e| e.to_string())?;

    let course = Course::new(&track);
    let path: Vec<(f64, f64)> = course.pts.iter().map(|p| (p[0], p[1])).collect();
    let speeds = speed_profile::profile(
        &path
            .iter()
            .map(|&(x, z)| Vec3::new(x, 0.0, z))
            .collect::<Vec<_>>(),
        params.profile.mu,
        params.profile.g,
        params.profile.a_accel,
        params.profile.a_brake,
        params.profile.v_max,
    )
    .map_err(|e| e.to_string())?;
    let mut drivers: Vec<Driver> = (0..args.ai).map(|_| Driver::new(params.driver)).collect();
    let mut timers: Vec<LapTimer> = (0..n).map(|_| LapTimer::new(&track)).collect();
    let mut prev: Vec<Vec3> = (0..n).map(|i| race::car_position(world.sim(i))).collect();
    let mut stand: Vec<Standing> = (0..n)
        .map(|i| Standing {
            valid: 0,
            finish_t: None,
            progress: course.along(course.station(prev[i].x, prev[i].z)),
        })
        .collect();
    let mut contacts = 0usize;
    let mut substep = 0u64;
    let mut finished = false;

    println!("heat cars={n} laps={}", args.laps);
    let _ = std::io::stdout().flush();
    'race: for interval in 0..intervals {
        let t = interval as f64 * CONTROL_DT;
        let states: Vec<CarState> = (0..n).map(|i| geometry.state(world.sim(i))).collect();
        if live_in.is_some() {
            print_obs(t, &states, &stand);
        }
        let player = if let Some(input) = live_in.as_mut() {
            read_live(input)?
        } else {
            let line = script.as_ref().unwrap().line_at(t, 0.0);
            (line.throttle, line.brake, line.steer)
        };
        let mut controls = Vec::with_capacity(n);
        controls.push(CarControls {
            throttle: player.0,
            brake: player.1,
            steer: player.2,
        });
        for i in 1..n {
            let c = drivers[i - 1].update(&states[i], &path, &speeds, CONTROL_DT);
            controls.push(CarControls {
                throttle: c.throttle,
                brake: c.brake,
                steer: c.steer,
            });
        }
        for _ in 0..controls_per {
            let t0 = substep as f64 * h;
            let t1 = (substep + 1) as f64 * h;
            match world.advance_on_sweep(&controls) {
                Ok(report) => contacts += report.contacts,
                Err(e) => {
                    println!("heat: FAIL at t={t1:.4} {e}");
                    return Ok(ExitCode::from(1));
                }
            }
            substep += 1;
            for i in 0..n {
                let pos = race::car_position(world.sim(i));
                let events = timers[i]
                    .update(prev[i], pos, t0, t1)
                    .map_err(|e| e.to_string())?;
                for event in events {
                    if let LapEvent::Lap(lap) = event {
                        if lap.valid() {
                            stand[i].valid += 1;
                            if stand[i].valid == args.laps && stand[i].finish_t.is_none() {
                                stand[i].finish_t = Some(lap.end_t);
                            }
                        }
                    }
                }
                stand[i].progress = course.along(course.station(pos.x, pos.z));
                prev[i] = pos;
                if stand[i].valid >= args.laps {
                    finished = true;
                }
            }
            if finished {
                break 'race;
            }
        }
    }

    let winner = if finished {
        stand
            .iter()
            .enumerate()
            .filter(|(_, s)| s.valid >= args.laps)
            .min_by(|a, b| {
                a.1.finish_t
                    .partial_cmp(&b.1.finish_t)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then(a.0.cmp(&b.0))
            })
            .map(|(i, _)| i)
            .unwrap_or(0)
    } else {
        let mut best = 0usize;
        for i in 1..n {
            if stand[i].progress > stand[best].progress {
                best = i;
            }
        }
        best
    };
    for (i, s) in stand.iter().enumerate() {
        let finish = s
            .finish_t
            .map(|t| format!("{t:.4}"))
            .unwrap_or_else(|| "none".into());
        println!(
            "car {i} valid={} finish_t={finish} progress_m={:.6}",
            s.valid, s.progress
        );
    }
    if finished {
        let t = stand[winner].finish_t.unwrap_or(0.0);
        println!("heat: ok winner={winner} reason=finish finish_t={t:.4} contacts={contacts}");
    } else {
        println!(
            "heat: ok winner={winner} reason=flag progress_m={:.6} contacts={contacts}",
            stand[winner].progress
        );
    }
    Ok(ExitCode::SUCCESS)
}

struct Geometry {
    front: Vec<usize>,
    rear: Vec<usize>,
    wheelbase: f64,
}

impl Geometry {
    fn of(body: &Body) -> Result<Self, String> {
        let group = |name: &str| -> Result<Vec<usize>, String> {
            let g = body
                .groups
                .iter()
                .find(|g| g.name == name)
                .filter(|g| !g.nodes.is_empty())
                .ok_or_else(|| format!("the car needs a {name} group"))?;
            g.nodes
                .iter()
                .map(|id| {
                    body.node_index(*id)
                        .ok_or_else(|| format!("{name} names a missing node"))
                })
                .collect()
        };
        let front = group("front")?;
        let rear = group("rear")?;
        let built = body.build();
        let mean = |ids: &[usize]| -> Vec3 {
            let mut c = Vec3::ZERO;
            for &i in ids {
                c += built.pos[i];
            }
            c * (1.0 / ids.len() as f64)
        };
        let mut steered = Vec::new();
        let mut fixed = Vec::new();
        for w in &body.wheels {
            let ids: Vec<usize> = w
                .mount
                .iter()
                .map(|id| body.node_index(*id))
                .collect::<Option<Vec<_>>>()
                .ok_or_else(|| "a wheel mount names a missing node".to_string())?;
            if w.steerable {
                steered.extend(ids);
            } else {
                fixed.extend(ids);
            }
        }
        if steered.is_empty() || fixed.is_empty() {
            return Err("the car needs a steerable and an unsteered wheel".into());
        }
        let d = mean(&steered) - mean(&fixed);
        let wheelbase = (d.x * d.x + d.z * d.z).sqrt();
        if !(wheelbase.is_finite() && wheelbase > 0.0) {
            return Err("wheelbase is not a positive length".into());
        }
        Ok(Self {
            front,
            rear,
            wheelbase,
        })
    }

    fn state(&self, sim: &Sim) -> CarState {
        let pos = race::car_position(sim);
        let mean = |ids: &[usize]| -> Vec3 {
            let mut c = Vec3::ZERO;
            for &i in ids {
                c += sim.pos[i];
            }
            c * (1.0 / ids.len() as f64)
        };
        let d = mean(&self.front) - mean(&self.rear);
        let heading = d.z.atan2(d.x);
        let mut v = Vec3::ZERO;
        let mass: f64 = sim.mass.iter().sum();
        for (vi, mi) in sim.vel.iter().zip(&sim.mass) {
            v += *vi * *mi;
        }
        let v = v * (1.0 / mass);
        CarState {
            x: pos.x,
            z: pos.z,
            heading,
            speed: v.dot(Vec3::new(heading.cos(), 0.0, heading.sin())),
            wheelbase: self.wheelbase,
            max_steer: sim.car.as_ref().unwrap().max_steer,
        }
    }
}

struct Course {
    pts: Vec<[f64; 2]>,
    seg_s: Vec<f64>,
    seg_len: Vec<f64>,
    length: f64,
}

impl Course {
    fn new(track: &Track) -> Self {
        let n = track.points.len();
        let mut pts = Vec::with_capacity(n);
        for i in 0..n {
            pts.push(track.points[(track.start + i) % n]);
        }
        let mut seg_s = Vec::with_capacity(n);
        let mut seg_len = Vec::with_capacity(n);
        let mut acc = 0.0;
        for i in 0..n {
            let a = pts[i];
            let b = pts[(i + 1) % n];
            let len = (b[0] - a[0]).hypot(b[1] - a[1]);
            seg_s.push(acc);
            seg_len.push(len);
            acc += len;
        }
        Self {
            pts,
            seg_s,
            seg_len,
            length: acc,
        }
    }

    fn station(&self, x: f64, z: f64) -> f64 {
        let n = self.pts.len();
        let mut best_d = f64::INFINITY;
        let mut best_s = 0.0;
        for i in 0..n {
            let a = self.pts[i];
            let b = self.pts[(i + 1) % n];
            let abx = b[0] - a[0];
            let abz = b[1] - a[1];
            let den = abx * abx + abz * abz;
            let f = if den == 0.0 {
                0.0
            } else {
                (((x - a[0]) * abx + (z - a[1]) * abz) / den).clamp(0.0, 1.0)
            };
            let qx = a[0] + abx * f;
            let qz = a[1] + abz * f;
            let d = (x - qx).hypot(z - qz);
            if d < best_d {
                best_d = d;
                best_s = self.seg_s[i] + self.seg_len[i] * f;
            }
        }
        best_s
    }

    fn along(&self, station: f64) -> f64 {
        if station > self.length / 2.0 {
            station - self.length
        } else {
            station
        }
    }
}

fn load_body(path: &str) -> Result<Body, String> {
    let text = fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
    format::parse(&text).map_err(|e| format!("{path}: {e}"))
}

fn parse_args(args: impl Iterator<Item = String>) -> Result<Args, String> {
    let mut body = None;
    let mut track = None;
    let mut ai = None;
    let mut laps = None;
    let mut input = None;
    let mut live = false;
    let mut duration = None;
    let mut params = None;
    let mut grid_gap = None;
    let mut dt = 0.001;
    let mut substeps = 1u32;
    let mut args = args;
    while let Some(flag) = args.next() {
        if flag == "--live" {
            if live {
                return Err("--live: repeated flag".into());
            }
            live = true;
            continue;
        }
        let value = args
            .next()
            .ok_or_else(|| format!("{flag}: missing value"))?;
        match flag.as_str() {
            "--body" => body = Some(value),
            "--track" => track = Some(value),
            "--ai" => {
                let n: usize = value
                    .parse()
                    .map_err(|_| format!("--ai {value} is not a count"))?;
                if !(1..=3).contains(&n) {
                    return Err("--ai must be 1, 2 or 3".into());
                }
                ai = Some(n);
            }
            "--laps" => {
                let n: u32 = value
                    .parse()
                    .map_err(|_| format!("--laps {value} is not a count"))?;
                if !(1..=3).contains(&n) {
                    return Err("--laps must be 1, 2 or 3".into());
                }
                laps = Some(n);
            }
            "--input" => input = Some(value),
            "--duration" => {
                let t: f64 = value
                    .parse()
                    .map_err(|_| format!("--duration {value} is not a number"))?;
                if !(t.is_finite() && t > 0.0) {
                    return Err("--duration must be a finite number greater than 0".into());
                }
                duration = Some(t);
            }
            "--ai-params" => params = Some(value),
            "--grid-gap" => {
                let g: f64 = value
                    .parse()
                    .map_err(|_| format!("--grid-gap {value} is not a number"))?;
                if !(g.is_finite() && g > 0.0) {
                    return Err("--grid-gap must be a finite number greater than 0".into());
                }
                grid_gap = Some(g);
            }
            "--dt" => {
                let v: f64 = value
                    .parse()
                    .map_err(|_| format!("--dt {value} is not a number"))?;
                if !(v.is_finite() && v > 0.0) {
                    return Err("--dt must be a finite number greater than 0".into());
                }
                dt = v;
            }
            "--substeps" => {
                let v: u32 = value
                    .parse()
                    .map_err(|_| format!("--substeps {value} is not a count"))?;
                if v == 0 {
                    return Err("--substeps must be at least 1".into());
                }
                substeps = v;
            }
            other => return Err(format!("{other}: unknown flag")),
        }
    }
    if live && input.is_some() {
        return Err("pass --live or --input, not both".into());
    }
    if !live && input.is_none() {
        return Err("--input or --live is required".into());
    }
    Ok(Args {
        body: body.ok_or("--body is required")?,
        track: track.ok_or("--track is required")?,
        ai: ai.ok_or("--ai is required")?,
        laps: laps.ok_or("--laps is required")?,
        input,
        live,
        duration: duration.ok_or("--duration is required")?,
        params: params.ok_or("--ai-params is required")?,
        grid_gap: grid_gap.ok_or("--grid-gap is required")?,
        dt,
        substeps,
    })
}

fn print_obs(t: f64, states: &[CarState], stand: &[Standing]) {
    let mut line = format!("obs t={t:.4}");
    for (i, s) in states.iter().enumerate() {
        line.push_str(&format!(
            " c{i} x={:.4} z={:.4} spd={:.4} prog={:.6} valid={}",
            s.x, s.z, s.speed, stand[i].progress, stand[i].valid
        ));
    }
    println!("{line}");
    let _ = std::io::stdout().flush();
}

fn read_live(input: &mut impl BufRead) -> Result<(f64, f64, f64), String> {
    let mut line = String::new();
    let n = input
        .read_line(&mut line)
        .map_err(|e| format!("reading a live control: {e}"))?;
    if n == 0 {
        return Err("live control ended before the race".into());
    }
    if line.contains('\r') {
        return Err("live control: a carriage return is not allowed".into());
    }
    let f: Vec<&str> = line.split_whitespace().collect();
    if f.len() != 3 {
        return Err(format!(
            "live control is `throttle brake steer`, found {} fields",
            f.len()
        ));
    }
    let mut v = [0.0; 3];
    for (k, tok) in f.iter().enumerate() {
        v[k] = tok
            .parse::<f64>()
            .ok()
            .filter(|n| n.is_finite())
            .ok_or_else(|| format!("live control: `{tok}` is not a finite number"))?;
    }
    if !(-1.0..=1.0).contains(&v[0])
        || !(0.0..=1.0).contains(&v[1])
        || !(-1.0..=1.0).contains(&v[2])
    {
        return Err(
            "live control is out of range (throttle -1..1, brake 0..1, steer -1..1)".into(),
        );
    }
    Ok((v[0], v[1], v[2]))
}
