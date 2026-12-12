//! Demolition derby: cars in a walled arena, no track and no laps.
//!
//! The player follows an input script, or `--live` lines (`throttle brake steer`) read after
//! each `obs` line. Each AI car uses the pure-pursuit driver aimed at the nearest other car.
//! A car is out at 0.5 m of front-to-rear shortening, or when it has stayed under 0.5 m/s for
//! 5 s after its first contact. An out car is no longer driven: throttle, brake and steer
//! are all zero. A full brake while the cars are still in contact is a sweep the contact
//! solver refuses. A refused sweep, motion bound or penetration rolls that substep
//! back and retries it at half the step, down to 1/65536, without changing the contact
//! predicate or the penetration limit. A node the impulse would push through an arena
//! plane is put back on that plane: it is already on the plane, so no smaller step
//! stays in front.

use crash_race::ai::{CarState, Driver};
use crash_race::ai_params;
use crash_sim::car_contact::ContactSettings;
use crash_sim::format::{self, Body};
use crash_sim::input::Script;
use crash_sim::multi_car::{CarControls, CarPlacement, MultiSim};
use crash_sim::vec3::Vec3;
use crash_sim::{Config, Sim};
use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::process::ExitCode;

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
    arena: String,
    body: String,
    ai: usize,
    input: Option<String>,
    live: bool,
    duration: f64,
    params: String,
    dt: f64,
    substeps: u32,
}

fn run() -> Result<ExitCode, String> {
    let args = parse_args(env::args().skip(1))?;
    let arena = load_body(&args.arena)?;
    let mut car = load_body(&args.body)?;
    if car.groups.iter().all(|g| g.name != "front") || car.groups.iter().all(|g| g.name != "rear") {
        return Err("the car needs front and rear groups".into());
    }
    car.planes.extend(arena.planes);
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
    let params = ai_params::parse(
        &fs::read_to_string(&args.params).map_err(|e| format!("{}: {e}", args.params))?,
    )
    .map_err(|e| format!("{}: {e}", args.params))?;

    let cfg = Config {
        duration: args.duration,
        dt: args.dt,
        substeps: args.substeps,
        gravity: 9.81,
        tilt: false,
        drop_height: 0.0,
        ..Config::default()
    };
    let h = cfg.dt / cfg.substeps as f64;
    let n = 1 + args.ai;
    let placements = placements(n);
    let mut sims = Vec::new();
    for _ in 0..n {
        sims.push(Sim::from_car(cfg.clone(), &car).map_err(|e| e.to_string())?);
    }
    let settings =
        ContactSettings::new(0.25, 0.0, h, 0.25 / 8.0, 0.25 / 2.0).map_err(|e| e.to_string())?;
    let mut world = MultiSim::new(
        sims,
        &placements
            .iter()
            .map(|offset| CarPlacement { offset: *offset })
            .collect::<Vec<_>>(),
        settings,
        h,
    )
    .map_err(|e| e.to_string())?;

    let starts: Vec<f64> = (0..n).map(|i| span(&car, world.sim(i))).collect();
    let mut drivers: Vec<Driver> = (0..args.ai).map(|_| Driver::new(params.driver)).collect();
    let mut crumple_max = vec![0.0; n];
    let mut contacts = 0usize;
    let mut impulse = 0.0;
    // Stage 7 knockout: 0.5 m of crush, or under 0.5 m/s for 5 s after first contact.
    const OUT_CRUMPLE: f64 = 0.5;
    const OUT_SPEED: f64 = 0.5;
    const OUT_STOP_S: f64 = 5.0;
    let mut out = vec![false; n];
    let mut out_at: Vec<Option<(f64, &'static str)>> = vec![None; n];
    let mut touched = vec![false; n];
    let mut slow_s = vec![0.0; n];
    let steps = (args.duration / cfg.dt).round() as u32;
    println!("derby cars={n}");
    let _ = std::io::stdout().flush();
    for step in 0..steps {
        let t = step as f64 * cfg.dt;
        let states: Vec<CarState> = (0..n).map(|i| car_state(&car, world.sim(i))).collect();
        if live_in.is_some() {
            print_obs(t, &states, &crumple_max, &out);
        }
        let mut controls = Vec::with_capacity(n);
        let player = if out[0] {
            if let Some(input) = live_in.as_mut() {
                let _ = read_live(input)?;
            }
            (0.0, 0.0, 0.0)
        } else if let Some(input) = live_in.as_mut() {
            read_live(input)?
        } else {
            script_at(script.as_ref().unwrap(), t)
        };
        controls.push(CarControls {
            throttle: player.0,
            brake: player.1,
            steer: player.2,
        });
        for i in 1..n {
            if out[i] {
                // Drop the drive. A full brake while the cars are still in the
                // contact band is the sweep the contact solver refuses.
                controls.push(CarControls {
                    throttle: 0.0,
                    brake: 0.0,
                    steer: 0.0,
                });
                continue;
            }
            let (ox, oz) = nearest_other(&states, i);
            let path = [(states[i].x, states[i].z), (ox, oz)];
            let speed = [8.0, 8.0];
            let c = drivers[i - 1].update(&states[i], &path, &speed, cfg.dt);
            controls.push(CarControls {
                throttle: c.throttle,
                brake: c.brake,
                steer: c.steer,
            });
        }
        let report = world.advance_on_sweep(&controls).map_err(|e| {
            let cr: Vec<String> = crumple_max
                .iter()
                .enumerate()
                .map(|(i, c)| format!("c{i}={c:.4}"))
                .collect();
            println!("derby: FAIL at t={t:.4} {} {e}", cr.join(" "));
            e.to_string()
        });
        let report = match report {
            Ok(r) => r,
            Err(_) => return Ok(ExitCode::from(1)),
        };
        contacts += report.contacts;
        impulse += report.normal_impulse;
        for key in world.step_impulse_keys() {
            if key.source_car < n {
                touched[key.source_car] = true;
            }
            if key.target_car < n {
                touched[key.target_car] = true;
            }
        }
        for i in 0..n {
            let now = span(&car, world.sim(i));
            let crumple = starts[i] - now;
            if crumple > crumple_max[i] {
                crumple_max[i] = crumple;
            }
            let speed = car_state(&car, world.sim(i)).speed.abs();
            if touched[i] && speed < OUT_SPEED {
                slow_s[i] += cfg.dt;
            } else {
                slow_s[i] = 0.0;
            }
            if !out[i] && (crumple_max[i] >= OUT_CRUMPLE || slow_s[i] >= OUT_STOP_S) {
                let rule = if crumple_max[i] >= OUT_CRUMPLE {
                    "crush"
                } else {
                    "stop"
                };
                out_at[i] = Some((t + cfg.dt, rule));
                out[i] = true;
            }
        }
    }
    let mut scores = Vec::with_capacity(n);
    for i in 0..n {
        let sim = world.sim(i);
        let yielded = sim
            .beams
            .iter()
            .zip(&sim.rest0)
            .zip(&sim.broken)
            .filter(|((b, r0), broken)| !**broken && (b.rest - **r0).abs() > 1.0e-9)
            .count();
        let broken = sim.broken.iter().filter(|b| **b).count();
        let score = crumple_max[i] + yielded as f64 * 1.0e-4 + broken as f64 * 0.01;
        if let Some((when, rule)) = out_at[i] {
            println!(
                "car {i} crumple_m={:.6} yielded={yielded} broken={broken} score={score:.6} out=yes out_t={when:.4} rule={rule}",
                crumple_max[i]
            );
        } else {
            println!(
                "car {i} crumple_m={:.6} yielded={yielded} broken={broken} score={score:.6} out=no",
                crumple_max[i]
            );
        }
        scores.push(score);
    }
    let mut pool: Vec<usize> = (0..n).filter(|&i| !out[i]).collect();
    if pool.is_empty() {
        pool = (0..n).collect();
    }
    let winner = pool
        .into_iter()
        .min_by(|&a, &b| {
            scores[a]
                .partial_cmp(&scores[b])
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(a.cmp(&b))
        })
        .unwrap_or(0);
    let player = car_state(&car, world.sim(0));
    println!(
        "derby: ok winner={winner} score={:.6} contacts={contacts} impulse_kgmps={impulse:.3} player_x={:.4} player_speed={:.4}",
        scores[winner], player.x, player.speed
    );
    Ok(ExitCode::SUCCESS)
}

fn placements(n: usize) -> Vec<Vec3> {
    let all = [
        Vec3::new(-10.0, 0.0, 0.0),
        Vec3::new(10.0, 0.0, 0.0),
        Vec3::new(0.0, 0.0, 10.0),
        Vec3::new(0.0, 0.0, -10.0),
    ];
    all.into_iter().take(n).collect()
}

fn load_body(path: &str) -> Result<Body, String> {
    let text = fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
    format::parse(&text).map_err(|e| format!("{path}: {e}"))
}

fn parse_args(args: impl Iterator<Item = String>) -> Result<Args, String> {
    let mut arena = None;
    let mut body = None;
    let mut ai = None;
    let mut input = None;
    let mut live = false;
    let mut duration = None;
    let mut params = None;
    let mut dt = 0.001;
    let mut substeps = 10u32;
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
            "--arena" => arena = Some(value),
            "--body" => body = Some(value),
            "--ai" => {
                let n: usize = value
                    .parse()
                    .map_err(|_| format!("--ai {value} is not a count"))?;
                if !(1..=3).contains(&n) {
                    return Err("--ai must be 1, 2 or 3".into());
                }
                ai = Some(n);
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
        arena: arena.ok_or("--arena is required")?,
        body: body.ok_or("--body is required")?,
        ai: ai.ok_or("--ai is required")?,
        input,
        live,
        duration: duration.ok_or("--duration is required")?,
        params: params.ok_or("--ai-params is required")?,
        dt,
        substeps,
    })
}

fn print_obs(t: f64, states: &[CarState], crumple: &[f64], out: &[bool]) {
    let mut line = format!("obs t={t:.4}");
    for (i, s) in states.iter().enumerate() {
        line.push_str(&format!(
            " c{i} x={:.4} z={:.4} spd={:.4} cr={:.6} out={}",
            s.x,
            s.z,
            s.speed,
            crumple[i],
            if out[i] { 1 } else { 0 }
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
        return Err("live control ended before the round".into());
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
        return Err("live control is outside throttle -1..1, brake 0..1, steer -1..1".into());
    }
    Ok((v[0], v[1], v[2]))
}

fn script_at(script: &Script, t: f64) -> (f64, f64, f64) {
    let mut cur = &script.lines()[0];
    for line in script.lines() {
        if line.t <= t {
            cur = line;
        } else {
            break;
        }
    }
    (cur.throttle, cur.brake, cur.steer)
}

fn indices(body: &Body, name: &str) -> Vec<usize> {
    body.groups
        .iter()
        .find(|g| g.name == name)
        .map(|g| {
            g.nodes
                .iter()
                .filter_map(|id| body.node_index(*id))
                .collect()
        })
        .unwrap_or_default()
}

fn centroid(sim: &Sim, ids: &[usize]) -> Vec3 {
    let mut s = Vec3::ZERO;
    for &i in ids {
        s += sim.pos[i];
    }
    s * (1.0 / ids.len() as f64)
}

fn span(body: &Body, sim: &Sim) -> f64 {
    let front = centroid(sim, &indices(body, "front"));
    let rear = centroid(sim, &indices(body, "rear"));
    (front - rear).length()
}

fn car_state(body: &Body, sim: &Sim) -> CarState {
    let front = indices(body, "front");
    let rear = indices(body, "rear");
    let d = centroid(sim, &front) - centroid(sim, &rear);
    let heading = d.z.atan2(d.x);
    let mut v = Vec3::ZERO;
    let mut m = 0.0;
    for (vi, mi) in sim.vel.iter().zip(&sim.mass) {
        v += *vi * *mi;
        m += *mi;
    }
    let v = v * (1.0 / m);
    let mut com = Vec3::ZERO;
    for (p, mi) in sim.pos.iter().zip(&sim.mass) {
        com += *p * *mi;
    }
    let com = com * (1.0 / m);
    let steered = body
        .wheels
        .iter()
        .find(|w| w.steerable)
        .and_then(|w| w.mount.first());
    let unsteered = body
        .wheels
        .iter()
        .find(|w| !w.steerable)
        .and_then(|w| w.mount.first());
    let wheelbase = match (steered, unsteered) {
        (Some(&a), Some(&b)) => {
            let ia = body.node_index(a).unwrap_or(0);
            let ib = body.node_index(b).unwrap_or(0);
            let d = sim.pos[ia] - sim.pos[ib];
            (d.x * d.x + d.z * d.z).sqrt()
        }
        _ => 2.5,
    };
    CarState {
        x: com.x,
        z: com.z,
        heading,
        speed: v.dot(Vec3::new(heading.cos(), 0.0, heading.sin())),
        wheelbase,
        max_steer: sim.car.as_ref().map(|c| c.max_steer).unwrap_or(0.5),
    }
}

fn nearest_other(states: &[CarState], i: usize) -> (f64, f64) {
    let mut best = (states[0].x, states[0].z);
    let mut best_d = f64::INFINITY;
    for (k, s) in states.iter().enumerate() {
        if k == i {
            continue;
        }
        let d = (s.x - states[i].x).powi(2) + (s.z - states[i].z).powi(2);
        if d < best_d {
            best_d = d;
            best = (s.x, s.z);
        }
    }
    best
}
